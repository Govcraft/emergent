//! Private, opt-in event history. An IPC peer never supplies its own name.
//! Authorize the whole query before reading even the store's high water mark.

use crate::{
    agent_identity::AgentConnection,
    config::{ConfigIssue, EmergentConfig, IssueCode},
    event_store::{EventStoreError, SqliteEventStore, sqlite::replay::Reader},
    ipc_identity::ConnectionIdentity,
    messages::{CorrelationId, MessageId, MessageType},
};
use acton_reactive::ipc::IpcConnectionContext;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fmt,
};

pub(crate) const MAX_TOPICS: usize = 64;
const MAX_EVENTS: usize = 64;

/// An addressed request carrying one exact set of authorized subscriptions.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventReplay(Value);

impl fmt::Debug for EventReplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EventReplay([redacted])")
    }
}

impl EventReplay {
    /// The type registered with Acton on a replay-enabled engine.
    pub const NAME: &str = "EventReplay";
}

/// A non-streaming private response. Errors never include input or data.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReplayReply(Value);

impl fmt::Debug for ReplayReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReplayReply([redacted])")
    }
}

impl ReplayReply {
    /// Generic failure without the topic, payload, database path or policy.
    #[must_use]
    pub fn failed() -> Self {
        Self(json!({"error":"replay unavailable"}))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub topics: Vec<MessageType>,
    pub after: Option<u64>,
    pub id: Option<MessageId>,
    pub correlation_id: Option<CorrelationId>,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

const fn default_limit() -> usize {
    MAX_EVENTS
}

/// Exact subscription sets compiled from trusted topology declarations.
pub struct ReplayPolicy {
    readers: HashMap<String, HashSet<MessageType>>,
}

impl EmergentConfig {
    /// Validate grants before startup. A wildcard must never silently expand
    /// to grant access to history when another topic is added.
    ///
    /// # Errors
    /// Reports an invalid grant at its position in the engine configuration.
    pub fn replay_policy(&self) -> Result<Option<ReplayPolicy>, ConfigIssue> {
        if self.engine.replay_readers.is_empty() {
            return Ok(None);
        }
        let mut readers = HashMap::new();
        for (i, name) in self.engine.replay_readers.iter().enumerate() {
            let issue = |reason: &str| {
                let path = format!("engine.replay_readers[{i}]");
                ConfigIssue::new(IssueCode::InvalidReplayReader, format!("{path} {reason}"))
                    .at(path)
            };
            let subscriptions = self
                .enabled_handlers()
                .map(|h| (&h.name, &h.subscribes))
                .chain(self.enabled_sinks().map(|s| (&s.name, &s.subscribes)))
                .find_map(|(candidate, topics)| (candidate == name).then_some(topics))
                .ok_or_else(|| issue("must name an enabled handler or sink"))?;
            let mut topics = HashSet::new();
            for topic in subscriptions {
                let Some(topic) = MessageType::new(topic)
                    .ok()
                    .filter(|t| !t.as_str().starts_with("system."))
                else {
                    return Err(issue("requires only exact application subscriptions"));
                };
                topics.insert(topic);
            }
            if topics.is_empty() {
                return Err(issue(
                    "requires at least one exact application subscription",
                ));
            }
            if readers.insert(name.clone(), topics).is_some() {
                return Err(issue("duplicates an earlier replay reader"));
            }
        }
        Ok(Some(ReplayPolicy { readers }))
    }
}

impl ReplayPolicy {
    fn query(&self, identity: &ConnectionIdentity, request: &EventReplay) -> Option<Query> {
        let grant = self.readers.get(identity.primitive_name()?)?;
        // serde structs also accept positional arrays. Only named request
        // fields are part of this protocol.
        request.0.as_object()?;
        let query = Query::deserialize(&request.0).ok()?;
        let mut seen = HashSet::new();
        if !(1..=MAX_TOPICS).contains(&query.topics.len())
            || !(1..=MAX_EVENTS).contains(&query.limit)
            || query.after.is_some_and(|seq| i64::try_from(seq).is_err())
            || (query.id.is_some() && (query.after.is_some() || query.correlation_id.is_some()))
            || !query
                .topics
                .iter()
                .all(|topic| grant.contains(topic) && seen.insert(topic))
        {
            return None;
        }
        Some(query)
    }

    /// Build the durable index once and attach a separate read-only connection.
    ///
    /// # Errors
    /// Fails startup when the event store cannot provide durable snapshots.
    pub fn open(self, store: &mut SqliteEventStore) -> Result<ReplayService, EventStoreError> {
        let reader = Reader::open(store, self.readers.values().flatten())?;
        Ok(ReplayService {
            policy: self,
            reader,
        })
    }
}

/// Shared immutable grants plus a private SQLite reader. This is only
/// installed on a broker whose configuration names one or more readers.
pub struct ReplayService {
    policy: ReplayPolicy,
    reader: Reader,
}

/// The managed primitive behind a live connection, once it has given any
/// identity proof the topology requires of it.
pub(crate) fn peer(context: &IpcConnectionContext) -> Option<&ConnectionIdentity> {
    if context.is_revoked() {
        return None;
    }
    context
        .identity::<ConnectionIdentity>()
        .or_else(|| context.identity::<AgentConnection>()?.replay_peer())
}

impl ReplayService {
    /// Run on a blocking worker. Recheck the peer before releasing data in
    /// case the engine revoked it while the read was in flight.
    #[must_use]
    pub fn reply(&self, ctx: Option<&IpcConnectionContext>, request: &EventReplay) -> ReplayReply {
        let Some(ctx) = ctx else {
            return ReplayReply::failed();
        };
        let Some(query) = peer(ctx).and_then(|p| self.policy.query(p, request)) else {
            return ReplayReply::failed();
        };
        match self.reader.page(&query) {
            Ok(page) if peer(ctx).is_some() => ReplayReply(page),
            _ => ReplayReply::failed(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PathCheck;
    use crate::event_store::EventStore;
    use crate::ipc_identity::unmanaged_from;
    use crate::messages::EmergentMessage;

    const CONFIG: &str = r#"
        [engine]
        replay_readers = ["agent"]

        [[handlers]]
        name = "agent"
        path = "bridge"
        subscribes = ["triage.confident", "authorization.granted"]
        publishes = ["action.proposed"]

        [[sinks]]
        name = "audit"
        path = "logger"
        subscribes = ["*"]

        [[sources]]
        name = "input"
        path = "source"
        publishes = ["mail.received"]
    "#;

    #[test]
    fn grants_are_explicit_and_require_enabled_exact_readers() -> anyhow::Result<()> {
        assert!(
            EmergentConfig::default()
                .replay_policy()
                .is_ok_and(|policy| policy.is_none())
        );
        let config = toml::from_str::<EmergentConfig>(CONFIG)?;
        assert!(config.issues(PathCheck::Skip).is_empty());
        for bad in [
            CONFIG.replace(
                "replay_readers = [\"agent\"]",
                "replay_readers = [\"audit\"]",
            ),
            CONFIG.replace(
                "replay_readers = [\"agent\"]",
                "replay_readers = [\"input\"]",
            ),
            CONFIG.replace(
                "replay_readers = [\"agent\"]",
                "replay_readers = [\"missing\"]",
            ),
            CONFIG.replace(
                "replay_readers = [\"agent\"]",
                "replay_readers = [\"agent\",\"agent\"]",
            ),
            CONFIG.replace("triage.confident", "system.shutdown"),
            CONFIG.replace("triage.confident", "system.attempt.agent"),
            CONFIG.replace("triage.confident", "system.error.agent"),
            CONFIG.replace("triage.confident", "triage.*"),
            CONFIG.replace("path = \"bridge\"", "path = \"bridge\"\nenabled = false"),
            CONFIG.replace("\"triage.confident\", \"authorization.granted\"", ""),
        ] {
            let config = toml::from_str::<EmergentConfig>(&bad)?;
            let issues = config.issues(PathCheck::Skip);
            assert!(
                issues
                    .iter()
                    .any(|issue| issue.code == IssueCode::InvalidReplayReader
                        && issue
                            .path
                            .as_deref()
                            .is_some_and(|path| path.starts_with("engine.replay_readers["))),
                "{issues:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn invalid_arguments_and_ungranted_peers_fail_before_a_read() -> anyhow::Result<()> {
        let config = toml::from_str::<EmergentConfig>(CONFIG)?;
        let policy = config
            .replay_policy()
            .map_err(ConfigIssue::into_error)?
            .ok_or_else(|| anyhow::anyhow!("missing policy"))?;
        let granted = ConnectionIdentity::Primitive {
            name: "agent".into(),
        };
        let denied = ConnectionIdentity::Primitive {
            name: "audit".into(),
        };
        let valid = EventReplay(json!({"topics":["triage.confident"],"after":1,"limit":64}));
        assert!(policy.query(&granted, &valid).is_some());
        assert!(policy.query(&denied, &valid).is_none());
        assert!(
            policy
                .query(&unmanaged_from(Some(42), 1000), &valid)
                .is_none()
        );
        for payload in [
            json!({"topics":[]}),
            json!({"topics":["triage.confident","mail.received"]}),
            json!({"topics":["triage.confident","triage.confident"]}),
            json!({"topics":["triage.*"]}),
            json!({"topics":["system.request.topology"]}),
            json!({"topics":["action.proposed"]}),
            json!({"topics":["triage.confident"], "source":"agent"}),
            json!({"topics":["triage.confident"], "id":"fake"}),
            json!({"topics":["triage.confident"], "id":MessageId::new(),"after":0}),
            json!({"topics":["triage.confident"], "correlation_id":"fake"}),
            json!({"topics":["triage.confident"], "after":u64::MAX}),
            json!({"topics":["triage.confident"], "limit":0}),
            json!({"topics":["triage.confident"], "limit":65}),
            json!([["triage.confident"], 0, null, null, 1]),
        ] {
            assert!(
                policy
                    .query(&granted, &EventReplay(payload.clone()))
                    .is_none(),
                "{payload}"
            );
        }
        Ok(())
    }

    #[test]
    fn private_request_never_falls_back_to_a_claimed_identity() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = SqliteEventStore::new(dir.path().join("events.db"))?;
        store.store(&EmergentMessage::new("triage.confident"))?;
        let config = toml::from_str::<EmergentConfig>(CONFIG)?;
        let policy = config
            .replay_policy()
            .map_err(ConfigIssue::into_error)?
            .ok_or_else(|| anyhow::anyhow!("missing policy"))?;
        let service = policy.open(&mut store)?;
        let request =
            EventReplay(json!({"topics":["triage.confident"],"after":0,"source":"agent"}));
        assert_eq!(
            service.reply(None, &request).0,
            json!({"error":"replay unavailable"})
        );
        Ok(())
    }
}
