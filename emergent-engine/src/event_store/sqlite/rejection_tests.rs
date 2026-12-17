use super::*;
use crate::declarations::{EnforcementMode, Operation, RejectionReport, Verdict};
use serde_json::json;

const PROPOSED: &str = "action.proposed";
const ATTEMPT: &str = "system.attempt.agent";
const ERROR: &str = "system.error.agent";

fn refusal(submitted: &EmergentMessage) -> RejectionReport {
    let mut report = RejectionReport::new(
        Verdict::Undeclared,
        "agent",
        Operation::Publish,
        "action.observed",
        EnforcementMode::Strict,
    );
    report.record_publish(&json!(submitted), true, None);
    report
}

#[test]
fn repeated_claims_cannot_overwrite_an_event_or_escape_into_replay() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = SqliteEventStore::new(dir.path().join("events.db"))?;
    let topics = [
        MessageType::new(PROPOSED)?,
        MessageType::new("action.observed")?,
    ];
    let reader = replay::Reader::open(&mut store, topics.iter())?;
    let run = CorrelationId::new();
    let proposal = EmergentMessage::new(PROPOSED)
        .with_source("agent")
        .with_correlation_id(run.clone());
    store.store(&proposal)?;

    // Reuse a real ID as both the attempted message's ID and its claimed parent.
    let mut submitted = EmergentMessage::new("action.observed")
        .with_correlation_id(run.clone())
        .with_causation_from_message(&proposal.id);
    submitted.id = proposal.id.clone();
    let report = refusal(&submitted);
    for _ in 0..2 {
        let pair = report.events()?;
        store.store_rejection(&pair)?;
        for event in pair.records() {
            let mut replacement = proposal.clone();
            replacement.id = event.id.clone();
            assert!(matches!(
                store.store(&replacement),
                Err(EventStoreError::ProtectedId)
            ));
            let query = serde_json::from_value(json!({"topics":topics, "id":event.id}))?;
            assert_eq!(reader.page(&query)?["events"], json!([]));
        }
    }

    let trace = store.query_by_correlation(&run.to_string())?;
    assert_eq!(trace.len(), 5);
    assert_eq!(trace[0].id, proposal.id);
    assert_eq!(trace[0].message_type.as_str(), PROPOSED);
    let (pairs, trailing) = trace[1..].as_chunks::<2>();
    assert!(trailing.is_empty());
    for [attempt, error] in pairs {
        assert_eq!(attempt.message_type.as_str(), ATTEMPT);
        assert_eq!(
            attempt.payload["rejected_message_id"],
            proposal.id.to_string()
        );
        assert_eq!(attempt.causation_id, Some((&proposal.id).into()));
        assert_eq!(error.message_type.as_str(), ERROR);
        assert_eq!(error.causation_id, Some((&attempt.id).into()));
        assert_eq!(attempt.timestamp_ms, error.timestamp_ms);
    }
    let query = serde_json::from_value(json!({"topics":topics, "correlation_id":run}))?;
    assert_eq!(
        reader.page(&query)?["events"],
        json!([
            {"sequence":1, "source_verified":false, "message":proposal}
        ])
    );
    Ok(())
}

#[test]
fn a_conflict_on_the_report_rolls_back_the_attempt_and_byte_counter() -> anyhow::Result<()> {
    let store = SqliteEventStore::in_memory()?;
    let pair = refusal(&EmergentMessage::new("action.observed")).events()?;
    let mut existing = EmergentMessage::new(PROPOSED).with_source("agent");
    existing.id = pair.report().id.clone();
    store.store(&existing)?;
    let bytes = || {
        store
            .prune_batch(None, Some(u64::MAX))
            .map(|b| b.retained_bytes)
    };
    let before = bytes()?;
    assert!(matches!(
        store.store_rejection(&pair),
        Err(EventStoreError::ProtectedId)
    ));
    assert_eq!(bytes()?, before);
    assert!(store.query_by_type(ATTEMPT)?.is_empty());
    assert!(store.query_by_type(ERROR)?.is_empty());
    assert_eq!(store.query_by_type(PROPOSED)?.len(), 1);
    Ok(())
}

#[test]
fn byte_retention_removes_the_whole_pair_for_a_one_byte_overrun() -> anyhow::Result<()> {
    let store = SqliteEventStore::in_memory()?;
    let pair = refusal(&EmergentMessage::new("action.observed")).events()?;
    store.store_rejection(&pair)?;
    store.store(&EmergentMessage::new(PROPOSED).with_source("agent"))?;
    let used = store
        .prune_batch(None, Some(u64::MAX))?
        .retained_bytes
        .ok_or_else(|| anyhow::anyhow!("byte counter disabled"))?;
    let batch = store.prune_batch(None, Some(used - 1))?;
    assert_eq!(batch.deleted, 2);
    assert!(!batch.more);
    assert_eq!(store.query_by_type(PROPOSED)?.len(), 1);
    Ok(())
}

#[test]
fn retention_defers_a_pair_that_would_straddle_a_batch_boundary() -> anyhow::Result<()> {
    let store = SqliteEventStore::in_memory()?;
    for _ in 0..255 {
        store.store(&EmergentMessage::new(PROPOSED).with_source("agent"))?;
    }
    let pair = refusal(&EmergentMessage::new("action.observed")).events()?;
    store.store_rejection(&pair)?;
    let first = store.prune_batch(Some(u64::MAX), None)?;
    assert_eq!(first.deleted, 255);
    assert!(first.more);
    assert_eq!(store.query_by_type(ATTEMPT)?.len(), 1);
    assert_eq!(store.query_by_type(ERROR)?.len(), 1);
    let second = store.prune_batch(Some(u64::MAX), None)?;
    assert_eq!(second.deleted, 2);
    assert!(!second.more);
    Ok(())
}
