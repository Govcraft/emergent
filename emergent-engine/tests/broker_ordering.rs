//! Check the actual broker and subscriber path before relying on frame order.
//! Generate ordinary messages so a stream helper cannot hide a broker reorder.

use std::{fs, path::Path, time::Duration};

use emergent_client::{EmergentMessage, EmergentSink, EmergentSource, types::CorrelationId};
use mti::prelude::*;
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};

const TOPIC: &str = "document.streamed";
const MARKER: &str = "probe.complete";

fn frames(source: &str, end: usize) -> Vec<EmergentMessage> {
    let stream_id = "str".create_type_id::<V7>().to_string();
    let correlation = CorrelationId::new();
    (0..=end)
        .map(|index| {
            let kind = match index {
                0 => "start",
                i if i == end => "end",
                _ => "chunk",
            };
            EmergentMessage::new(TOPIC)
                .with_source(source)
                .with_correlation_id(correlation.clone())
                .with_metadata(json!({"stream_id": stream_id, "stream": kind, "index": index}))
                .with_payload(json!({"delta": format!("{source}-{index}")}))
        })
        .collect()
}

async fn publish(source: &EmergentSource, messages: &[EmergentMessage]) -> anyhow::Result<()> {
    let Some((last, queued)) = messages.split_last() else {
        anyhow::bail!("expected a non-empty batch");
    };
    for frame in queued {
        source.publish(frame.clone()).await?;
    }
    // The ack follows the queued publishes and proves the broker processed
    // this batch, even when an outgoing push was dropped.
    source.publish_ack(last.clone()).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn broker_delivers_every_frame_in_order_with_bounded_bursts() -> anyhow::Result<()> {
    check_delivery(501, Some(32)).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unpaced_pushes_are_an_ordered_subsequence_of_all_stored_frames() -> anyhow::Result<()> {
    // Keep the two runs together below Acton's default 512-slot broker inbox.
    check_delivery(251, None).await
}

async fn check_delivery(end: usize, burst: Option<usize>) -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("engine.sock");
    let database = dir.path().join("events.db");
    let config = dir.path().join("emergent.toml");
    fs::create_dir(dir.path().join("acton"))?;
    fs::write(
        dir.path().join("acton/ipc.toml"),
        "[rate_limit]\nrequests_per_second = 1\nburst_size = 2\n",
    )?;
    fs::write(
        &config,
        format!(
            r#"[engine]
socket_path = "{}"
api_port = 0
requests_per_second = 10000
burst_size = 1000

[event_store]
json_log_dir = "{}"
sqlite_path = "{}"
"#,
            socket.display(),
            dir.path().join("logs").display(),
            database.display()
        ),
    )?;
    let engine_log = dir.path().join("engine.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_emergent"))
        .arg("--log-stdout")
        .stdout(fs::File::create(&engine_log)?)
        .env("RUST_LOG", "emergent=info")
        .arg("--config")
        .arg(config)
        .env("XDG_DATA_HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("XDG_CONFIG_DIRS", dir.path())
        .kill_on_drop(true)
        .spawn()?;
    timeout(Duration::from_secs(10), async {
        // The socket starts accepting before the engine finishes startup.
        // Waiting for readiness lets the test shut down through SIGTERM.
        while !fs::read_to_string(&engine_log)?.contains("Engine ready") {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("engine exited during startup with {status}");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;

    let mut sink = EmergentSink::connect_to("reader", &socket).await?;
    let mut subscriber = sink.subscribe([TOPIC, MARKER]).await?;
    let a = EmergentSource::connect_to("first", &socket).await?;
    let b = EmergentSource::connect_to("second", &socket).await?;
    let first = frames(a.name(), end);
    let second = frames(b.name(), end);
    let mut received = Vec::new();
    timeout(Duration::from_secs(30), async {
        if let Some(size) = burst {
            // Drain each burst before allowing another. At most 64 pushes
            // are outstanding against the 100-slot server queue.
            for (left, right) in first.chunks(size).zip(second.chunks(size)) {
                tokio::try_join!(publish(&a, left), publish(&b, right))?;
                for _ in 0..left.len() + right.len() {
                    let Some(frame) = subscriber.next().await else {
                        anyhow::bail!("subscriber disconnected after {} frames", received.len());
                    };
                    received.push(frame);
                }
            }
        } else {
            tokio::try_join!(publish(&a, &first), publish(&b, &second))?;
            // The marker is behind both runs on the same subscription. It
            // can itself be dropped when the push queue fills, so retry it.
            let mut retry = tokio::time::interval(Duration::from_millis(50));
            loop {
                tokio::select! {
                    _ = retry.tick() => a.publish_ack(EmergentMessage::new(MARKER)).await?,
                    frame = subscriber.next() => match frame {
                        Some(frame) if frame.message_type.as_str() == MARKER => break,
                        Some(frame) => received.push(frame),
                        None => anyhow::bail!("subscriber disconnected before the marker"),
                    },
                }
            }
            assert!(!received.is_empty());
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    // A normal shutdown flushes the buffered JSON log.
    let pid = child
        .id()
        .ok_or_else(|| anyhow::anyhow!("engine exited early"))?;
    kill(Pid::from_raw(i32::try_from(pid)?), Signal::SIGTERM)?;
    let status = timeout(Duration::from_secs(10), child.wait()).await??;
    assert!(status.success(), "engine exited with {status}");
    check_store(
        Connection::open(database)?,
        &dir.path().join("logs"),
        &first,
        &second,
        &received,
    )
}

fn logged_frames(dir: &Path) -> anyhow::Result<Vec<Value>> {
    // A run can cross UTC midnight and span two daily logs.
    let mut files = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    files.sort_by_key(fs::DirEntry::file_name);
    let mut frames = Vec::new();
    for file in files {
        for line in fs::read_to_string(file.path())?.lines() {
            let mut entry: Value = serde_json::from_str(line)?;
            if entry["message"]["message_type"] == TOPIC {
                frames.push(entry["message"].take());
            }
        }
    }
    Ok(frames)
}

fn check_store(
    db: Connection,
    logs: &Path,
    first: &[EmergentMessage],
    second: &[EmergentMessage],
    received: &[EmergentMessage],
) -> anyhow::Result<()> {
    // Use insertion order. Sorting by the sender's timestamp could mask reordering.
    let mut query = db.prepare(
        "SELECT id, source, correlation_id, metadata_json, payload_json FROM events
         WHERE message_type = ? ORDER BY rowid",
    )?;
    let mut rows = query.query([TOPIC])?;
    let mut first = first.iter();
    let mut second = second.iter();
    let mut pushes = received.iter().peekable();
    let mut logged = logged_frames(logs)?.into_iter();
    while let Some(row) = rows.next()? {
        let frame = match row.get::<_, String>(1)?.as_str() {
            "first" => first.next(),
            "second" => second.next(),
            other => anyhow::bail!("unexpected source {other}"),
        }
        .ok_or_else(|| anyhow::anyhow!("unexpected extra row"))?;
        assert_eq!(logged.next(), Some(json!(frame)));
        assert_eq!(row.get::<_, String>(0)?, frame.id.to_string());
        assert_eq!(row.get::<_, String>(2)?, json!(frame.correlation_id));
        assert_eq!(
            serde_json::from_str::<Value>(&row.get::<_, String>(3)?)?,
            json!(frame.metadata)
        );
        assert_eq!(
            serde_json::from_str::<Value>(&row.get::<_, String>(4)?)?,
            frame.payload
        );
        if pushes.peek().is_some_and(|p| p.id == frame.id) {
            assert_eq!(json!(pushes.next()), json!(frame));
        }
    }
    assert_eq!(logged.len(), 0, "extra frames in JSON log");
    assert_eq!(first.len() + second.len(), 0, "missing stored frames");
    assert_eq!(pushes.len(), 0, "out-of-order or unexpected pushes");
    Ok(())
}
