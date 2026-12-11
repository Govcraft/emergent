//! Exercise the public stream API over the same Unix socket as ordinary messages.
use emergent_client::{prelude::*, types::CorrelationId};
use serde_json::json;
use std::{collections::HashSet, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    net::UnixStream,
    process::{Child, Command},
    time::{sleep, timeout},
};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const WAIT: Duration = Duration::from_secs(5);

async fn engine() -> TestResult<(tempfile::TempDir, Child, PathBuf)> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("engine.sock");
    let config = dir.path().join("test.toml");
    std::fs::write(
        &config,
        format!(
            r#"
[engine]
name = "chunk-test"
socket_path = "{}"
api_port = 0
[event_store]
json_log_dir = "{}/logs"
sqlite_path = "{}/events.db"
retention_days = 1
"#,
            socket.display(),
            dir.path().display(),
            dir.path().display()
        ),
    )?;
    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let debug = target.join("debug/emergent");
    let binary = if debug.exists() {
        debug
    } else {
        target.join("release/emergent")
    };
    let mut child = Command::new(binary)
        .arg("--config")
        .arg(config)
        .env("XDG_DATA_HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    timeout(WAIT, async {
        while UnixStream::connect(&socket).await.is_err() {
            if let Some(status) = child.try_wait()? {
                return Err(format!("test engine exited with {status}").into());
            }
            sleep(Duration::from_millis(10)).await;
        }
        TestResult::Ok(())
    })
    .await??;
    Ok((dir, child, socket))
}

#[tokio::test]
async fn source_frames_are_ordinary_messages_in_publish_order() -> TestResult {
    let (_dir, _engine, socket) = engine().await?;
    let mut sink = EmergentSink::connect_to("reader", &socket).await?;
    let mut messages = sink.subscribe("answer.text").await?;
    let source = EmergentSource::connect_to("producer", &socket).await?;
    assert!(source.open_stream("invalid topic", None).await.is_err());
    let mut stream = source.open_stream("answer.text", None).await?;
    let id = stream.stream_id().clone();
    let correlation = stream.correlation_id().clone();
    let typed: mti::prelude::MagicTypeId = id.as_str().parse()?;
    assert_eq!(typed.prefix().as_str(), "str");
    assert_eq!(typed.suffix().to_uuid().get_version_num(), 7);
    // A non-string map key cannot be encoded in JSON. No index is spent.
    let invalid = std::collections::BTreeMap::from([((1, 2), "invalid")]);
    assert!(stream.chunk(invalid).await.is_err());
    stream.chunk("first").await?;
    source
        .publish(EmergentMessage::new("answer.text").with_payload("ordinary"))
        .await?;
    stream.chunk(json!({"delta": 42})).await?;
    stream.close().await?;
    source.disconnect().await?;

    assert_eq!(source.publish_stats().accepted, 4);
    let mut ids = HashSet::new();
    for (phase, index, payload) in [
        ("start", 0, json!({})),
        ("chunk", 1, json!("first")),
        ("ordinary", 0, json!("ordinary")),
        ("chunk", 2, json!({"delta":42})),
        ("end", 3, json!({})),
    ] {
        let message = timeout(WAIT, messages.next()).await?.ok_or("early EOF")?;
        assert!(ids.insert(message.id));
        assert_eq!(message.source.as_str(), "producer");
        assert_eq!(message.payload, payload);
        if phase == "ordinary" {
            assert!(message.metadata.is_none());
            continue;
        }
        assert_eq!(message.correlation_id.as_ref(), Some(&correlation));
        assert!(message.causation_id.is_none());
        assert_eq!(
            message.metadata,
            Some(json!({
                "stream_id": id.as_str(), "index": index, "stream": phase
            }))
        );
    }
    Ok(())
}

async fn event(subscriber: &mut StreamSubscriber) -> TestResult<StreamEvent> {
    timeout(WAIT, subscriber.next())
        .await?
        .ok_or_else(|| "unexpected EOF".into())
}

#[tokio::test]
async fn handler_chunks_arrive_before_close_and_keep_the_initiating_trace() -> TestResult {
    let (_dir, _engine, socket) = engine().await?;
    let mut sink = EmergentSink::connect_to("reader", &socket).await?;
    let mut events = StreamSubscriber::new(sink.subscribe("answer.*").await?, WAIT);
    let handler = EmergentHandler::connect_to("worker", &socket).await?;
    let cause = EmergentMessage::new("question.asked").with_correlation_id(CorrelationId::new());
    let mut first = handler.open_stream("answer.text", Some(&cause)).await?;
    let second = handler.open_stream("answer.text", Some(&cause)).await?;
    assert_ne!(first.stream_id(), second.stream_id());
    for expected in [first.stream_id(), second.stream_id()] {
        let StreamEvent::Start { stream_id, message } = event(&mut events).await? else {
            return Err("expected start".into());
        };
        assert_eq!(&stream_id, expected);
        assert_eq!(message.causation_id, Some(cause.id().into()));
        assert_eq!(message.correlation_id, cause.correlation_id);
    }
    first.chunk("visible now").await?;
    let StreamEvent::Chunk {
        stream_id,
        index: 1,
        message,
    } = event(&mut events).await?
    else {
        return Err("expected first chunk".into());
    };
    assert_eq!(&stream_id, first.stream_id());
    assert_eq!(message.payload, "visible now");
    assert_eq!(message.causation_id, Some(cause.id().into()));
    assert_eq!(message.correlation_id, cause.correlation_id);
    second.interrupt("cancelled").await?;
    first.close().await?;
    for (expected, reason) in [(1, Some("cancelled")), (2, None)] {
        let StreamEvent::End {
            index,
            error,
            message: Some(message),
            ..
        } = event(&mut events).await?
        else {
            return Err("expected end".into());
        };
        assert_eq!(index, expected);
        assert_eq!(error.as_deref(), reason);
        assert_eq!(message.correlation_id, cause.correlation_id);
        assert_eq!(message.causation_id, Some(cause.id().into()));
    }
    handler.disconnect().await?;
    assert_eq!(handler.publish_stats().accepted, 3);
    Ok(())
}

#[tokio::test]
async fn drop_and_disconnect_each_send_one_interrupted_end() -> TestResult {
    let (_dir, _engine, socket) = engine().await?;
    let mut sink = EmergentSink::connect_to("reader", &socket).await?;
    let mut events = StreamSubscriber::new(sink.subscribe("answer.text").await?, WAIT);
    let source = EmergentSource::connect_to("producer", &socket).await?;
    let dropped = source.open_stream("answer.text", None).await?;
    let first = dropped.stream_id().clone();
    drop(dropped);
    assert_eq!(event(&mut events).await?.stream_id(), &first);
    assert!(matches!(event(&mut events).await?, StreamEvent::End {
        stream_id, index: 1, error: Some(reason), message: Some(_)
    } if stream_id == first && reason == "interrupted"));
    let mut live = source.open_stream("answer.text", None).await?;
    live.chunk(7).await?;
    source.disconnect().await?;
    assert!(live.chunk(8).await.is_err());
    assert!(matches!(
        event(&mut events).await?,
        StreamEvent::Start { .. }
    ));
    assert!(matches!(
        event(&mut events).await?,
        StreamEvent::Chunk { index: 1, .. }
    ));
    assert!(matches!(event(&mut events).await?, StreamEvent::End {
        stream_id, index: 2, error: Some(reason), message: Some(_)
    } if &stream_id == live.stream_id() && reason == "interrupted"));
    drop(live);
    assert_eq!(source.publish_stats().accepted, 3);
    Ok(())
}
