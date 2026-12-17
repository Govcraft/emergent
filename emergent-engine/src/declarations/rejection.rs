//! Strict refusal evidence. Only the report crosses the subscription boundary.

use super::{EnforcementMode, Operation, Verdict, violation_reason};
use crate::messages::{CausationId, CorrelationId, EmergentMessage, MessageId, Timestamp};
use emergent_client::{VerifiedAgent, types::InvalidMessageType};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::str::FromStr;

pub(crate) const ATTEMPT_PREFIX: &str = "system.attempt.";

/// The existing topic for both primitive failures and declaration refusals.
#[must_use]
pub fn rejection_event_type(name: &str) -> String {
    format!("system.error.{name}")
}

/// The payload of a strict declaration refusal on `system.error.<name>`.
/// Submitted IDs are publisher claims. None of them is a storage key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename = "rejection")]
pub struct RejectionReport {
    /// The primitive held to its declarations.
    pub primitive: String,
    /// `publish` or `subscribe`.
    pub operation: String,
    /// The message type that was refused.
    pub message_type: String,
    /// The sentence explaining the refusal, as logged and as replied.
    pub reason: String,
    /// The mode in force, always `strict` for a rejection.
    pub mode: String,
    /// The submitted message ID, if present and valid.
    pub rejected_message_id: Option<MessageId>,
    /// The run claimed by the submitted message.
    pub rejected_correlation_id: Option<CorrelationId>,
    /// The parent claimed by the submitted message.
    pub rejected_causation_id: Option<CausationId>,
    // Connection proof belongs only in the local record. Keep it out of
    // both the public error feed and deserialized, potentially old reports.
    #[serde(skip)]
    context: PublishContext,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PublishContext {
    observed_at: Option<Timestamp>,
    source_verified: bool,
    agent: Option<Box<VerifiedAgent>>,
}

// Policy runs before the wire message has been deserialized. Parse each
// claim independently. All three SDK types have a three-letter prefix,
// underscore and a 26-character TypeID suffix.
fn claimed_id<T: FromStr>(inner: &Value, key: &str) -> Option<T> {
    inner
        .get(key)?
        .as_str()
        .filter(|text| text.len() == 30 && text.is_ascii())?
        .parse()
        .ok()
}

impl RejectionReport {
    /// Describe one rejected operation.
    #[must_use]
    pub fn new(
        verdict: Verdict,
        name: &str,
        operation: Operation,
        message_type: &str,
        mode: EnforcementMode,
    ) -> Self {
        Self {
            primitive: name.to_owned(),
            operation: operation.as_str().to_owned(),
            message_type: message_type.to_owned(),
            reason: violation_reason(verdict, name, operation, message_type),
            mode: mode.as_str().to_owned(),
            rejected_message_id: None,
            rejected_correlation_id: None,
            rejected_causation_id: None,
            context: PublishContext::default(),
        }
    }

    /// Capture only the three bounded IDs and the engine's view of the peer.
    /// The original payload, metadata and claimed source never enter the queue.
    pub(crate) fn record_publish(
        &mut self,
        inner: &Value,
        source_verified: bool,
        agent: Option<&VerifiedAgent>,
    ) {
        self.rejected_message_id = claimed_id(inner, "id");
        self.rejected_correlation_id = claimed_id(inner, "correlation_id");
        self.rejected_causation_id = claimed_id(inner, "causation_id");
        self.context = PublishContext {
            observed_at: Some(Timestamp::now()),
            source_verified,
            agent: agent.map(|proof| Box::new(proof.clone())),
        };
    }

    /// Mint independent engine IDs for a refused attempt and its report.
    /// A subscription has no attempted publish and gets only a report.
    ///
    /// # Errors
    /// An invalid primitive name may fail to form a system topic.
    pub fn events(&self) -> Result<RejectionEvents, InvalidMessageType> {
        // A slow writer can leave reports queued. Date an attempted publish
        // at the policy decision, independent of the sender's clock.
        let now = self.context.observed_at.unwrap_or_else(Timestamp::now);
        let make = |topic: &str| {
            EmergentMessage::try_new_with_id_and_timestamp(topic, MessageId::new(), now).map(
                |message| {
                    message
                        .with_source("emergent-engine")
                        .with_correlation_id_option(self.rejected_correlation_id.as_ref())
                },
            )
        };
        let attempt = if self.operation == Operation::Publish.as_str() {
            let mut event = make(&format!("{ATTEMPT_PREFIX}{}", self.primitive))?;
            event.causation_id = self.rejected_causation_id.clone();
            event.payload = json!({
                "status": "refused",
                "operation": "publish",
                "primitive": self.primitive,
                "message_type": self.message_type,
                "rejected_message_id": self.rejected_message_id,
                "source_verified": self.context.source_verified,
                "verified_agent": self.context.agent,
            });
            Some(event)
        } else {
            None
        };
        let mut report = make(&rejection_event_type(&self.primitive))?.with_payload(self);
        report.causation_id = attempt.as_ref().map(|event| (&event.id).into());
        Ok(RejectionEvents { attempt, report })
    }
}

/// A local audit unit. Storage sees both records in order. Only the
/// `system.error` report is available to the live notification path.
pub struct RejectionEvents {
    attempt: Option<EmergentMessage>,
    report: EmergentMessage,
}

impl RejectionEvents {
    /// Engine-generated rejection notification for existing subscribers.
    #[must_use]
    pub fn report(&self) -> &EmergentMessage {
        &self.report
    }

    /// Take only the notification after writing the local records.
    #[must_use]
    pub fn into_report(self) -> EmergentMessage {
        self.report
    }

    pub(crate) fn records(&self) -> impl Iterator<Item = &EmergentMessage> {
        self.attempt.iter().chain(std::iter::once(&self.report))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(operation: Operation) -> RejectionReport {
        RejectionReport::new(
            Verdict::Undeclared,
            "agent",
            operation,
            "action.observed",
            EnforcementMode::Strict,
        )
    }

    #[test]
    fn parse_each_claim_independently_and_never_echo_malformed_values() -> anyhow::Result<()> {
        let mut report = refusal(Operation::Publish);
        let run = CorrelationId::new();
        let id = MessageId::new();
        let cause = CausationId::new();
        for bad in [
            json!(null),
            json!(false),
            json!({"input":"secret"}),
            json!("x".repeat(100_000)),
            json!("msg_!!!!!!!!!!!!!!!!!!!!!!!!!!"),
        ] {
            report.record_publish(
                &json!({"id":bad, "correlation_id":run, "causation_id":cause}),
                false,
                None,
            );
            assert_eq!(report.rejected_message_id, None);
            assert_eq!(report.rejected_correlation_id.as_ref(), Some(&run));
            assert_eq!(report.rejected_causation_id.as_ref(), Some(&cause));
        }
        report.record_publish(
            &json!({"id":id, "correlation_id":id, "causation_id":run}),
            false,
            None,
        );
        let events = report.events()?;
        let error = events.report();
        assert_eq!(error.payload["rejected_message_id"], id.to_string());
        assert_eq!(
            error.payload.get("rejected_correlation_id"),
            Some(&Value::Null)
        );
        assert_eq!(
            error.payload.get("rejected_causation_id"),
            Some(&Value::Null)
        );
        assert_eq!(error.correlation_id, None);
        let attempt = events
            .attempt
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing attempt"))?;
        assert_eq!(attempt.correlation_id, None);
        assert_eq!(attempt.causation_id, None);
        assert_eq!(error.causation_id, Some((&attempt.id).into()));
        Ok(())
    }

    #[test]
    fn a_subscribe_refusal_has_no_publish_or_ids_and_legacy_reports_still_parse()
    -> anyhow::Result<()> {
        let report = refusal(Operation::Subscribe);
        let events = report.events()?;
        assert_eq!(events.records().count(), 1);
        let error = events.report();
        assert_eq!(error.correlation_id, None);
        assert_eq!(error.causation_id, None);
        assert_eq!(error.payload["kind"], "rejection");
        assert_eq!(error.payload["operation"], "subscribe");
        let mut old = error.payload.clone();
        let fields = old
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("missing payload"))?;
        fields.remove("kind");
        for key in [
            "rejected_message_id",
            "rejected_correlation_id",
            "rejected_causation_id",
        ] {
            assert_eq!(fields.remove(key), Some(Value::Null));
        }
        assert_eq!(serde_json::from_value::<RejectionReport>(old)?, report);
        Ok(())
    }
}
