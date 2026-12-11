use super::*;
use serde::Deserialize;
use serde_json::json;
use tokio::{sync::mpsc, time::timeout};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Case {
    name: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    at: u64,
    stream: String,
    id: String,
    index: u64,
    expect: Vec<String>,
    expected: Option<u64>,
    error: Option<String>,
    #[serde(default)]
    foreign: bool,
}

impl Step {
    fn message(&self, correlation: &CorrelationId) -> EmergentMessage {
        let mut metadata =
            json!({"stream_id": self.id, "stream": self.stream, "index": self.index});
        if let Some(error) = &self.error {
            metadata["error"] = json!(error);
        }
        EmergentMessage::new("answer.text")
            .with_source(if self.foreign { "other" } else { "worker" })
            .with_correlation_id(correlation.clone())
            .with_metadata(metadata)
    }

    fn check(&self, event: StreamEvent) -> &'static str {
        assert_eq!(event.stream_id().as_str(), self.id);
        if self.stream != "tick" {
            assert_eq!(event.index(), self.index);
        }
        match event {
            StreamEvent::Start { .. } => "start",
            StreamEvent::Chunk { index, .. } => {
                assert_eq!(index, self.index);
                "chunk"
            }
            StreamEvent::Gap {
                expected, received, ..
            } => {
                assert_eq!(Some(expected), self.expected);
                assert_eq!(received, self.index);
                "gap"
            }
            StreamEvent::End { index, error, .. } => {
                assert_eq!(index, self.index);
                assert_eq!(error, self.error);
                "end"
            }
            StreamEvent::Timeout { .. } => "timeout",
        }
    }
}

#[test]
fn shared_stream_cases() -> TestResult {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixtures = manifest_dir.join("../stream_cases.json");
    // Cargo adds Cargo.toml.orig to packaged crates. The shared table lives
    // outside that archive and remains mandatory in the source workspace.
    if !fixtures.try_exists()? && manifest_dir.join("Cargo.toml.orig").try_exists()? {
        return Ok(());
    }
    let cases: Vec<Case> = serde_json::from_slice(&std::fs::read(fixtures)?)?;
    let start = Instant::now();
    let idle = Duration::from_millis(100);
    for case in cases {
        let correlation = CorrelationId::new();
        let mut tracker = Tracker::default();
        for step in case.steps {
            let at = start + Duration::from_millis(step.at);
            let mut events = Vec::new();
            while let Some(event) = tracker.expire(at, idle) {
                events.push(step.check(event));
            }
            if step.stream != "tick" {
                events.extend(
                    tracker
                        .observe(step.message(&correlation), at)
                        .map(|e| step.check(e)),
                );
                events.extend(tracker.pending.take().map(|e| step.check(e)));
            }
            assert_eq!(events, step.expect, "{} at {}ms", case.name, step.at);
        }
    }
    Ok(())
}

fn start(id: &str) -> EmergentMessage {
    EmergentMessage::new("answer.text")
        .with_source("worker")
        .with_correlation_id(CorrelationId::new())
        .with_metadata(json!({"stream_id":id, "stream":"start", "index":0}))
}

#[test]
fn malformed_frames_and_identity_changes_cannot_refresh_a_deadline() -> TestResult {
    let mut tracker = Tracker::default();
    let at = Instant::now();
    let idle = Duration::from_secs(10);
    let original = start("str_a");
    let mut no_trace = original.clone();
    no_trace.correlation_id = None;
    for invalid in [
        no_trace,
        start("str_"),
        start("other"),
        EmergentMessage::new("other.message"),
    ] {
        assert!(tracker.observe(invalid, at).is_none());
    }
    assert!(tracker.oldest().is_none());
    assert!(matches!(
        tracker.observe(original.clone(), at),
        Some(StreamEvent::Start { .. })
    ));
    let mut other_topic = original.clone();
    other_topic.message_type = MessageType::new("other.topic")?;
    let chunk = json!({"stream_id":"str_a","stream":"chunk","index":1});
    for invalid in [
        other_topic.with_metadata(&chunk),
        start("str_a").with_metadata(&chunk),
        original
            .clone()
            .with_metadata(json!({"stream_id":"str_a","stream":"chunk","index":1.5})),
        original
            .clone()
            .with_metadata(json!({"stream_id":"str_a","stream":"end","index":1,"error":""})),
        original
            .clone()
            .with_metadata(json!({"stream_id":"str_a","stream":"chunk","index":1,"error":false})),
        original
            .clone()
            .with_metadata(json!({"stream_id":"str_a","stream":"end","index": MAX_INDEX + 1})),
    ] {
        assert!(tracker.observe(invalid, at + idle / 2).is_none());
    }
    assert!(matches!(
        tracker.expire(at + idle, idle),
        Some(StreamEvent::Timeout { expected: 1, .. })
    ));
    assert!(
        tracker
            .observe(original.with_metadata(chunk), at + idle)
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn idle_expiry_wakes_without_a_new_message() -> TestResult {
    let (tx, rx) = mpsc::channel(1);
    tx.send(start("str_a")).await?;
    let mut events = StreamSubscriber::new(MessageStream::new(rx), Duration::from_millis(10));
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::Start { .. })
    ));
    assert!(matches!(
        timeout(Duration::from_secs(1), events.next()).await?,
        Some(StreamEvent::Timeout { expected: 1, .. })
    ));
    drop(tx);
    assert!(events.next().await.is_none());
    Ok(())
}

#[tokio::test]
async fn eof_interrupts_every_live_run_after_pending_frames() -> TestResult {
    let (tx, rx) = mpsc::channel(3);
    tx.send(start("str_a")).await?;
    tx.send(start("str_b").with_metadata(json!({"stream_id":"str_b","stream":"chunk","index":3})))
        .await?;
    drop(tx);
    let mut events = StreamSubscriber::new(MessageStream::new(rx), Duration::from_secs(1));
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::Start { .. })
    ));
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::Gap {
            expected: 0,
            received: 3,
            ..
        })
    ));
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::Chunk { index: 3, .. })
    ));
    for (id, expected) in [("str_a", 1), ("str_b", 4)] {
        assert!(matches!(events.next().await, Some(StreamEvent::End {
            stream_id, index, error: Some(reason), message: None
        }) if stream_id.as_str() == id && index == expected && reason == "interrupted"));
    }
    assert!(events.next().await.is_none());
    assert!(events.next().await.is_none());
    Ok(())
}
