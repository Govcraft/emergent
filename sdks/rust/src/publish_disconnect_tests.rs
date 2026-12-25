//! Real socket regressions for publish after transport failure.
use super::*;
use acton_reactive::ipc::protocol::read_frame;
use acton_reactive::ipc::transport::{UnixListener, UnixStream};
use tokio::time::{Duration, timeout};

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

async fn connected_pair(
    path: &std::path::Path,
) -> std::result::Result<(IpcConnection, UnixStream), Box<dyn std::error::Error>> {
    let listener = UnixListener::bind(path)?;
    let client = crate::ipc_runtime::connect(path, IpcClientConfig::default()).await?;
    let (server, _) = listener.accept().await?;
    Ok((client, server))
}

#[tokio::test]
async fn source_rejects_publishes_after_eof_and_accounts_for_queued_backlog() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (client, mut server) = connected_pair(&dir.path().join("source.sock")).await?;
    let source = EmergentSource::with_client("test-source", client);
    for _ in 0..5 {
        source.publish(EmergentMessage::new("test.event")).await?;
    }
    // The first request is in flight when the peer disappears without replying.
    timeout(Duration::from_secs(5), read_frame(&mut server, 1_048_576)).await??;
    drop(server);
    timeout(Duration::from_secs(5), source.watcher.flush()).await?;
    assert_eq!(
        source.publish_stats(),
        PublishStats {
            accepted: 0,
            rejected: 0,
            unanswered: 5
        }
    );
    for _ in 0..3 {
        assert!(matches!(
            source.publish(EmergentMessage::new("test.event")).await,
            Err(ClientError::ConnectionFailed(_))
        ));
    }
    assert_eq!(source.publish_stats().unanswered, 5);
    source.disconnect().await?;
    Ok(())
}

#[tokio::test]
async fn handler_clones_reject_publishes_after_eof() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (client, mut server) = connected_pair(&dir.path().join("handler.sock")).await?;
    let handler = EmergentHandler::with_client("test-handler", client);
    let clone = handler.clone();
    handler.publish(EmergentMessage::new("test.event")).await?;
    timeout(Duration::from_secs(5), read_frame(&mut server, 1_048_576)).await??;
    drop(server);
    timeout(Duration::from_secs(5), handler.watcher.flush()).await?;
    assert_eq!(handler.publish_stats().unanswered, 1);
    for publisher in [&handler, &clone] {
        assert!(matches!(
            publisher.publish(EmergentMessage::new("test.event")).await,
            Err(ClientError::ConnectionFailed(_))
        ));
    }
    assert_eq!(clone.publish_stats().unanswered, 1);
    handler.disconnect().await?;
    Ok(())
}

/// The outer watchdog makes a missing SDK deadline fail promptly.
async fn assert_ack_times_out(watcher: &PublishWatcher) -> TestResult {
    let result = timeout(
        Duration::from_secs(2),
        watcher.request_after_flush(
            build_publish_request_envelope(EmergentMessage::new("test.ack"))?,
            Duration::from_millis(50),
        ),
    )
    .await?;
    assert!(matches!(
        result,
        Err(acton_reactive::ipc::IpcError::Timeout)
    ));
    Ok(())
}

#[tokio::test]
async fn ack_deadline_includes_waiting_for_earlier_publishes() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (client, mut server) = connected_pair(&dir.path().join("flush.sock")).await?;
    let source = EmergentSource::with_client("test-source", client);
    source.publish(EmergentMessage::new("test.first")).await?;
    timeout(Duration::from_secs(2), read_frame(&mut server, 1_048_576)).await??;
    // The earlier frame has arrived but the watcher is still awaiting its reply.
    assert_ack_times_out(&source.watcher).await?;
    // Timing out must not let the second frame overtake the first.
    assert!(matches!(
        std::io::Read::read(&mut server.get_ref(), &mut [0u8]),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));
    drop(server);
    source.disconnect().await?;
    assert_eq!(source.publish_stats().unanswered, 1);
    Ok(())
}

#[tokio::test]
async fn ack_deadline_includes_admission_to_a_full_writer_queue() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("writer.sock");
    let listener = UnixListener::bind(&path)?;
    let config = IpcClientConfig {
        writer_channel_capacity: 1,
        ..IpcClientConfig::default()
    };
    let client = crate::ipc_runtime::connect(&path, config).await?;
    let (server, _) = listener.accept().await?;
    // A large frame stalls the writer while the unread peer remains alive.
    // The next send fills the only queue slot.
    client
        .send(IpcEnvelope::new(
            "test",
            "large",
            "x".repeat(4_000_000).into(),
        ))
        .await?;
    timeout(
        Duration::from_secs(2),
        client.send(IpcEnvelope::new("test", "queued", json!({}))),
    )
    .await??;
    let handler = EmergentHandler::with_client("test-handler", client);
    assert_ack_times_out(&handler.watcher).await?;
    drop(server);
    handler.disconnect().await?;
    Ok(())
}

#[tokio::test]
async fn close_reports_an_end_refusal_without_counting_it_as_a_chunk() -> TestResult {
    use acton_reactive::ipc::{
        IpcError, IpcResponse,
        protocol::{MSG_TYPE_RESPONSE, write_frame},
    };
    let dir = tempfile::tempdir()?;
    let (client, mut server) = connected_pair(&dir.path().join("end.sock")).await?;
    let source = EmergentSource::with_client("test-source", client);
    let stream = source.open_stream("test.stream", None).await?;
    let respond = async {
        for expects_reply in [false, true] {
            let (_, format, bytes) = read_frame(&mut server, 1_048_576).await?;
            let envelope: IpcEnvelope = format.deserialize(&bytes)?;
            assert_eq!(envelope.expects_reply, expects_reply);
            let response = if expects_reply {
                IpcResponse::error(envelope.correlation_id, &IpcError::TargetBusy)
            } else {
                IpcResponse::success(envelope.correlation_id, None)
            };
            let bytes = format.serialize(&response)?;
            write_frame(&mut server, MSG_TYPE_RESPONSE, format, &bytes).await?;
        }
        TestResult::Ok(())
    };
    let (closed, served) = timeout(Duration::from_secs(2), async {
        tokio::join!(stream.close(), respond)
    })
    .await?;
    served?;
    assert!(
        matches!(closed, Err(ClientError::PublishFailed(reason)) if reason.contains("TARGET_BUSY"))
    );
    assert_eq!(
        source.publish_stats(),
        PublishStats {
            accepted: 1,
            ..PublishStats::default()
        }
    );
    drop(server);
    source.disconnect().await?;
    Ok(())
}
