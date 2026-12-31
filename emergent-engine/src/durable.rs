//! Durable subscriptions: hold an event until its subscriber acknowledges it.
//!
//! Live delivery is best effort. A push goes to whoever is connected, into a
//! bounded queue, and nobody finds out whether it was processed. A handler or
//! sink with `durable = true` gets the other contract: each event it
//! subscribes to is written to the event store in the same transaction as the
//! event itself, handed out as a delivery with an attempt number, and kept
//! until that delivery is acknowledged.
//!
//! # Pulled, not pushed
//!
//! The subscriber asks for as many deliveries as it can work on, so there is
//! no queue between it and the store to overflow. The engine only pushes a
//! doorbell ([`doorbell`]), which says "ask again" and carries no data. Losing
//! one costs latency, never an event. A request never waits for an event to
//! arrive: acton serves one request at a time on a connection, so a long poll
//! would hold up the publishes behind it.
//!
//! # What ends a delivery
//!
//! | What happens | Counts as an attempt | Next |
//! |---|---|---|
//! | `ack` | | the event is forgotten |
//! | `nack` | yes | redelivered after a backoff |
//! | the connection closes | yes | redelivered after a backoff |
//! | the ack timeout passes | yes | redelivered after a backoff |
//! | `release`, or the engine stops | no | redelivered at once |
//!
//! A delivery that fails on its last permitted attempt becomes a
//! `system.dead.<name>` event carrying the original message.
//!
//! # Who owns what
//!
//! The rows live in SQLite (`event_store/sqlite/durable.rs`), and the broker
//! is their only writer. That is what orders an acknowledgement after the
//! publishes sent before it on the same connection. [`Deliveries`] is the
//! broker's own state: which connection holds which delivery, who is waiting
//! for a doorbell, and when to look at the clock next.

use crate::event_store::{EventStoreError, SqliteEventStore};
use crate::messages::EmergentMessage;
use crate::replay::peer;
use acton_reactive::ipc::{IpcConnectionContext, IpcPushNotification};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

/// Prefix of the event published when a delivery runs out of attempts.
pub const DEAD_PREFIX: &str = "system.dead.";

/// Most deliveries one request may ask for.
const MAX_BATCH: usize = 64;
/// Most settlements one request may carry.
const MAX_SETTLEMENTS: usize = 256;
/// Longest wait between two attempts, unless the configured first one is longer.
const MAX_BACKOFF_MS: u64 = 60_000;
/// Longest failure reason kept with an event, in bytes.
const MAX_REASON: usize = 1024;

/// The limits on one durable subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryLimits {
    /// How long a delivery may go unsettled.
    pub ack_timeout_ms: u64,
    /// Deliveries of one event before it is given up on.
    pub max_deliveries: u32,
    /// Wait before the first redelivery.
    pub retry_backoff_ms: u64,
}

impl DeliveryLimits {
    /// The wait after failed attempt number `attempt` (pure function).
    #[must_use]
    pub fn backoff_ms(&self, attempt: u32) -> u64 {
        let doublings = attempt.saturating_sub(1).min(62);
        self.retry_backoff_ms
            .saturating_mul(1 << doublings)
            .min(MAX_BACKOFF_MS.max(self.retry_backoff_ms))
    }
}

/// One durable subscriber, as configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    /// The primitive's name, which is also the key its events are held under.
    pub name: String,
    /// Its configured `subscribes` list.
    pub topics: Vec<String>,
    /// Its delivery limits.
    pub limits: DeliveryLimits,
}

impl Subscription {
    /// Whether an event of this type is held for this subscriber (pure function).
    ///
    /// The engine's own events are live only, apart from dead letters. A
    /// subscriber never holds its own dead letters: under `system.dead.*` one
    /// it could not process would come back to it forever.
    #[must_use]
    pub fn covers(&self, message_type: &str) -> bool {
        if message_type.starts_with("system.") {
            match message_type.strip_prefix(DEAD_PREFIX) {
                Some(name) if name != self.name => {}
                _ => return false,
            }
        }
        self.topics
            .iter()
            .any(|topic| emergent_client::topic_matches(topic, message_type))
    }
}

/// Whether a durable primitive may list this topic (pure function).
#[must_use]
pub fn can_be_durable(topic: &str) -> bool {
    !topic.starts_with("system.") || topic.starts_with(DEAD_PREFIX)
}

/// The notification that tells a subscriber to ask for deliveries.
///
/// Not a valid Emergent message type, on purpose. A `*` subscription sees
/// every push, and every SDK skips one whose name is not a message type.
#[must_use]
pub fn doorbell(name: &str) -> String {
    format!("DeliveriesReady.{name}")
}

/// Ask for deliveries, settle earlier ones, or both.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeliveryRequest(Value);

impl DeliveryRequest {
    /// The type registered with Acton when a subscription is durable.
    pub const NAME: &str = "DeliveryRequest";
}

impl fmt::Debug for DeliveryRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeliveryRequest([redacted])")
    }
}

/// The private answer to a [`DeliveryRequest`].
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeliveryReply(Value);

impl fmt::Debug for DeliveryReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeliveryReply([redacted])")
    }
}

impl DeliveryReply {
    /// A refusal the SDK shows to the primitive's author.
    #[must_use]
    pub fn refused(reason: impl Into<String>) -> Self {
        Self(json!({ "error": reason.into() }))
    }

    /// Nothing was changed and the same request may work later.
    fn store_failed() -> Self {
        Self(json!({
            "error": "the event store could not complete the request",
            "retry": true,
        }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    /// What the program asked to subscribe to. Checked against the config.
    topics: Option<Vec<String>>,
    #[serde(default)]
    settle: Vec<Settlement>,
    #[serde(default)]
    max: usize,
}

/// What a subscriber says about one delivery it holds.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settlement {
    pub delivery: DeliveryId,
    pub outcome: Outcome,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    /// Processed. Forget the event.
    Ack,
    /// Failed. Try again later, or give up if this was the last attempt.
    Nack,
    /// Never started. Hand it out again without counting an attempt.
    Release,
    /// Still working. Restart the ack timeout.
    Extend,
}

/// Names one attempt at one event, written `<sequence>.<attempt>`.
///
/// The attempt is what fences a slow worker: once its event has been handed
/// out again, its own ID no longer names a delivery and settling it does
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct DeliveryId {
    pub sequence: i64,
    pub attempt: u32,
}

impl TryFrom<String> for DeliveryId {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        value
            .split_once('.')
            .and_then(|(sequence, attempt)| {
                Some(Self {
                    sequence: sequence.parse().ok()?,
                    attempt: attempt.parse().ok()?,
                })
            })
            .ok_or("invalid delivery ID")
    }
}

impl fmt::Display for DeliveryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.sequence, self.attempt)
    }
}

/// One event handed to a subscriber.
#[derive(Debug)]
pub(crate) struct Leased {
    pub id: DeliveryId,
    pub message: Value,
}

/// What one transaction over the held events did.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    /// Handed out by this transaction.
    pub leased: Vec<Leased>,
    /// Settlements that named a delivery the subscriber no longer holds.
    pub stale: Vec<DeliveryId>,
    /// Dead letters, already stored and still to be forwarded live.
    pub dead: Vec<EmergentMessage>,
    /// The earliest deadline this transaction set, in Unix milliseconds.
    pub wake_at: Option<u64>,
}

impl Changes {
    pub(crate) fn wake_by(&mut self, at: u64) {
        self.wake_at = Some(self.wake_at.map_or(at, |now| now.min(at)));
    }
}

/// Build the event that reports a delivery nobody could process.
///
/// It carries the original message, because a dead letter without the letter
/// cannot be repaired or replayed. `message` is `None` when that would not fit
/// in a frame.
pub(crate) fn dead_letter(
    subscription: &str,
    original: &EmergentMessage,
    include_message: bool,
    deliveries: u32,
    reason: &str,
) -> Result<EmergentMessage, EventStoreError> {
    let message = include_message
        .then(|| serde_json::to_value(original))
        .transpose()?;
    Ok(
        EmergentMessage::new(&format!("{DEAD_PREFIX}{subscription}"))
            .with_source("emergent-engine")
            .with_correlation_id_option(original.correlation_id.as_ref())
            .with_causation_id(&original.id)
            .with_payload(json!({
                "primitive": subscription,
                "message_id": original.id,
                "message_type": original.message_type,
                "deliveries": deliveries,
                "reason": reason,
                "message": message,
            })),
    )
}

/// Cut a reason to what is kept with the event, on a character boundary.
pub(crate) fn clip_reason(reason: &str) -> &str {
    let mut end = reason.len().min(MAX_REASON);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    &reason[..end]
}

/// What the broker still has to do after a call into [`Deliveries`].
#[derive(Debug, Default)]
pub struct FollowUp {
    /// Dead letters to mirror to the JSON log and forward to live subscribers.
    pub dead: Vec<EmergentMessage>,
    /// Subscribers to ring.
    pub ring: Vec<String>,
    /// When to call [`Deliveries::sweep`], in Unix milliseconds.
    pub wake_at: Option<u64>,
}

/// The broker's in-memory half of durable delivery.
#[derive(Debug, Default)]
pub struct Deliveries {
    subscriptions: HashMap<String, Subscription>,
    /// The connection each outstanding delivery went to, by sequence.
    holders: HashMap<i64, Holder>,
    /// Subscribers whose last request got less than it asked for. Only these
    /// need a doorbell: a busy one asks again by itself.
    idle: HashSet<String>,
}

#[derive(Debug)]
struct Holder {
    subscription: String,
    connection: IpcConnectionContext,
}

impl Deliveries {
    /// Track these subscriptions, none of which holds a delivery yet.
    #[must_use]
    pub fn new(subscriptions: Vec<Subscription>) -> Self {
        Self {
            subscriptions: subscriptions
                .into_iter()
                .map(|s| (s.name.clone(), s))
                .collect(),
            ..Self::default()
        }
    }

    /// Whether an event of this type is held for anybody.
    #[must_use]
    pub fn covers(&self, message_type: &str) -> bool {
        self.subscriptions.values().any(|s| s.covers(message_type))
    }

    /// The idle subscribers an event of this type should wake.
    #[must_use]
    pub fn stored(&mut self, message_type: &str) -> Vec<String> {
        let subscriptions = &self.subscriptions;
        self.idle
            .extract_if(|name| {
                subscriptions
                    .get(name)
                    .is_some_and(|s| s.covers(message_type))
            })
            .collect()
    }

    /// Settle and hand out deliveries for the primitive behind `context`.
    #[must_use]
    pub fn exchange(
        &mut self,
        store: &SqliteEventStore,
        context: Option<&IpcConnectionContext>,
        request: &DeliveryRequest,
        now_ms: u64,
    ) -> (DeliveryReply, FollowUp) {
        let refuse = |reason: &str| (DeliveryReply::refused(reason), FollowUp::default());
        let Some((context, subscription)) = context.and_then(|context| {
            let name = peer(context)?.primitive_name()?;
            Some((context, self.subscriptions.get(name)?))
        }) else {
            return refuse("this connection does not belong to a durable primitive");
        };
        // serde also reads a struct from a positional array.
        let Some(exchange) = request
            .0
            .is_object()
            .then(|| Exchange::deserialize(&request.0).ok())
            .flatten()
            .filter(|e| e.max <= MAX_BATCH && e.settle.len() <= MAX_SETTLEMENTS)
        else {
            return refuse("malformed delivery request");
        };
        if let Some(reason) = exchange
            .topics
            .and_then(|topics| topic_mismatch(subscription, &topics))
        {
            return refuse(&reason);
        }

        let name = subscription.name.clone();
        let limits = subscription.limits;
        // A connection that has gone cannot settle what it held. Looking here
        // is enough: until somebody asks, there is nobody to redeliver to.
        let abandoned: Vec<i64> = self
            .holders
            .iter()
            .filter(|(_, h)| h.subscription == name && h.connection.is_revoked())
            .map(|(sequence, _)| *sequence)
            .collect();
        let changes = match store.exchange_deliveries(
            &name,
            &abandoned,
            &exchange.settle,
            exchange.max,
            now_ms,
        ) {
            Ok(changes) => changes,
            Err(error) => {
                tracing::error!(primitive = %name, "Durable delivery failed: {error}");
                return (DeliveryReply::store_failed(), FollowUp::default());
            }
        };

        for sequence in &abandoned {
            self.holders.remove(sequence);
        }
        for settlement in &exchange.settle {
            if settlement.outcome != Outcome::Extend
                && !changes.stale.contains(&settlement.delivery)
            {
                self.holders.remove(&settlement.delivery.sequence);
            }
        }
        for leased in &changes.leased {
            self.holders.insert(
                leased.id.sequence,
                Holder {
                    subscription: name.clone(),
                    connection: context.clone(),
                },
            );
        }
        if exchange.max > 0 {
            if changes.leased.len() < exchange.max {
                self.idle.insert(name);
            } else {
                self.idle.remove(&name);
            }
        }

        let deliveries: Vec<Value> = changes
            .leased
            .into_iter()
            .map(|leased| {
                json!({
                    "delivery": leased.id.to_string(),
                    "attempt": leased.id.attempt,
                    "message": leased.message,
                })
            })
            .collect();
        let stale: Vec<String> = changes.stale.iter().map(ToString::to_string).collect();
        let reply = DeliveryReply(json!({
            "deliveries": deliveries,
            "stale": stale,
            "max_deliveries": limits.max_deliveries,
            "ack_timeout_ms": limits.ack_timeout_ms,
        }));
        let ring = self.ring_for(&changes.dead);
        (
            reply,
            FollowUp {
                dead: changes.dead,
                ring,
                wake_at: changes.wake_at,
            },
        )
    }

    /// Take back deliveries whose ack timeout has passed, and ring whoever has
    /// a retry that is now due.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read or written. Nothing has
    /// changed then, and the caller should try again.
    pub fn sweep(
        &mut self,
        store: &SqliteEventStore,
        now_ms: u64,
    ) -> Result<FollowUp, EventStoreError> {
        let swept = store.sweep_deliveries(now_ms)?;
        for sequence in &swept.expired {
            self.holders.remove(sequence);
        }
        let mut ring = self.ring_for(&swept.changes.dead);
        ring.extend(swept.ready.iter().filter_map(|name| self.idle.take(name)));
        Ok(FollowUp {
            dead: swept.changes.dead,
            ring,
            wake_at: swept.changes.wake_at,
        })
    }

    fn ring_for(&mut self, dead: &[EmergentMessage]) -> Vec<String> {
        dead.iter()
            .flat_map(|message| self.stored(message.message_type.as_str()))
            .collect()
    }
}

/// The push that rings one subscriber.
#[must_use]
pub fn ring(name: &str) -> IpcPushNotification {
    IpcPushNotification::new(doorbell(name), None, Value::Null)
}

/// Explain a program that asks for other topics than its config (pure function).
///
/// The engine holds events by the configured list, from before the program
/// connects. Handing over a topic the program did not ask for, or silently
/// never delivering one it did, would both be worse than refusing.
fn topic_mismatch(subscription: &Subscription, requested: &[String]) -> Option<String> {
    let configured: BTreeSet<&String> = subscription.topics.iter().collect();
    let asked: BTreeSet<&String> = requested.iter().collect();
    (!asked.is_empty() && asked != configured).then(|| {
        format!(
            "durable primitive '{}' asked for {asked:?} but its subscribes list is {configured:?}: \
             make them the same, or pass no topics to use the configured list",
            subscription.name
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subscription(topics: &[&str]) -> Subscription {
        Subscription {
            name: "worker".into(),
            topics: topics.iter().map(ToString::to_string).collect(),
            limits: DeliveryLimits {
                ack_timeout_ms: 1000,
                max_deliveries: 3,
                retry_backoff_ms: 100,
            },
        }
    }

    #[test]
    fn a_subscription_holds_application_events_and_other_dead_letters() {
        for (topics, message_type, expected) in [
            (&["task.requested"][..], "task.requested", true),
            (&["task.requested"], "task.finished", false),
            (&["task.*"], "task.finished", true),
            (&["*"], "task.finished", true),
            (&["*"], "system.started.worker", false),
            (&["*"], "system.shutdown", false),
            (&["*"], "system.dead.other", true),
            (&["system.dead.*"], "system.dead.other", true),
            (&["system.dead.*"], "system.dead.worker", false),
            (&["system.dead.worker"], "system.dead.worker", false),
        ] {
            assert_eq!(
                subscription(topics).covers(message_type),
                expected,
                "{topics:?} {message_type}"
            );
        }
    }

    #[test]
    fn backoff_doubles_to_a_ceiling_and_never_overflows() {
        let mut limits = subscription(&[]).limits;
        let waits = [0, 1, 2, 3, 10, 11, u32::MAX].map(|n| limits.backoff_ms(n));
        assert_eq!(waits, [100, 100, 200, 400, 51_200, 60_000, 60_000]);
        // An operator who asks for a longer first wait gets it every time.
        limits.retry_backoff_ms = 120_000;
        assert_eq!(limits.backoff_ms(1), 120_000);
        assert_eq!(limits.backoff_ms(9), 120_000);
        limits.retry_backoff_ms = 0;
        assert_eq!(limits.backoff_ms(9), 0);
    }

    #[test]
    fn a_program_must_agree_with_its_configured_topics() {
        let subscription = subscription(&["a", "b"]);
        for agreed in [&["a", "b"][..], &["b", "a", "a"], &[]] {
            let topics: Vec<String> = agreed.iter().map(ToString::to_string).collect();
            assert_eq!(topic_mismatch(&subscription, &topics), None, "{agreed:?}");
        }
        for wrong in [&["a"][..], &["a", "b", "c"], &["*"]] {
            let topics: Vec<String> = wrong.iter().map(ToString::to_string).collect();
            assert!(
                topic_mismatch(&subscription, &topics).is_some_and(|m| m.contains("worker")),
                "{wrong:?}"
            );
        }
    }

    #[test]
    fn a_delivery_id_round_trips_and_rejects_anything_else() {
        let id = DeliveryId {
            sequence: 42,
            attempt: 3,
        };
        assert_eq!(DeliveryId::try_from(id.to_string()), Ok(id));
        for bad in ["", "42", "42.", ".3", "42.3.1", "a.1", "1.-1"] {
            assert!(DeliveryId::try_from(bad.to_string()).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_doorbell_is_not_an_emergent_message_type() {
        assert!(crate::messages::MessageType::new(doorbell("worker")).is_err());
    }

    #[test]
    fn a_long_reason_is_cut_between_characters() {
        let reason = "é".repeat(MAX_REASON);
        assert_eq!(clip_reason(&reason).len(), MAX_REASON);
        assert_eq!(clip_reason(&format!("a{reason}")).len(), MAX_REASON - 1);
        assert_eq!(clip_reason("short"), "short");
    }

    #[test]
    fn only_a_managed_connection_can_exchange_deliveries() -> anyhow::Result<()> {
        let store = SqliteEventStore::in_memory()?;
        let mut deliveries = Deliveries::new(vec![subscription(&["a"])]);
        let (reply, _) = deliveries.exchange(&store, None, &DeliveryRequest(json!({"max": 1})), 0);
        assert!(reply.0["error"].is_string());
        Ok(())
    }
}
