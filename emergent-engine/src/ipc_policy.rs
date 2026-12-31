//! Hold every IPC connection to what its primitive declared.
//!
//! acton-reactive 9.4.0 admits a connection through an application policy and
//! then hands that policy every operation the connection attempts, together
//! with the identity admission established. This module is that policy.
//!
//! # The two halves, and who owns them
//!
//! `admit` asks an [`IdentityResolver`] who the peer is and binds the answer to
//! the connection for its lifetime. Resolving a peer to a spawned primitive is
//! issue #24 and lives in [`crate::ipc_identity`]; this file only asks.
//!
//! `authorize` is issue #23: it holds each operation to the `publishes` and
//! `subscribes` lists in `emergent.toml`. It is synchronous and is called on
//! acton's connection task, so every decision here is a lookup against a table
//! built once at startup, and anything with a side effect is handed off.
//!
//! # Trusted and untrusted names
//!
//! Enforcement needs a name. A [`ConnectionIdentity::Primitive`] name came from
//! the engine and the kernel, so a message on that connection claiming a
//! different `source` is a violation in its own right, and a subscribe frame,
//! which carries no `source` at all, can still be judged.
//!
//! A [`ConnectionIdentity::Unmanaged`] connection has no such name. Where the
//! engine can resolve process ancestry it has no need of one either: a
//! primitive it spawned is never unmanaged, so a name an unmanaged connection
//! writes for itself is not evidence and is ignored. What is left to such a
//! connection is the protocol topics every client may use, which is what keeps
//! the CLI and a topology query working under strict. Where ancestry cannot be
//! resolved, a primitive behind a launcher arrives unmanaged through no fault
//! of its own, so the `source` it writes is taken as its name and enforcement
//! falls back to catching mistakes rather than lies. [`UnmanagedNames`] is that
//! choice and [`effective_name`] is where it is applied.

use std::collections::HashSet;
use std::sync::Arc;

use acton_reactive::ipc::{
    IpcAccessDenied, IpcAdmission, IpcConnectionContext, IpcConnectionInfo, IpcEnvelope,
    IpcIdentity, IpcOperation, IpcSecurityPolicy,
};
use emergent_client::{MAX_PATTERN_LEN, VerifiedAgent, types::PrimitiveName};
use tracing::{debug, warn};

use crate::agent_identity::{AgentConnection, AgentPolicy};
use crate::declarations::{
    ATTEMPT_PREFIX, Checked, DeclarationTable, Enforcement, EnforcementMode, Operation,
    RejectionReport, is_protocol_topic,
};
use crate::durable::{DeliveryRequest, doorbell};
use crate::ipc_identity::{ConnectionIdentity, IdentityResolver};

/// What the policy saw.
///
/// Every method has a default no-op body, so a new hook never breaks an
/// implementor. Called from `admit` and `authorize`: an implementation MUST NOT
/// block or await, and should hand work off (a channel send, an atomic, a
/// `Notify`) rather than do it inline.
pub trait PolicyObserver: Send + Sync + std::panic::RefUnwindSafe + 'static {
    /// A connection was admitted and bound to this identity.
    fn on_admitted(&self, _identity: &ConnectionIdentity, _connection_id: usize) {}

    /// A `Subscribe` or `SubscribePatterns` was allowed, with these topics.
    ///
    /// Allowed is not the same as registered, and the difference is not the
    /// same on both paths. acton applies a plain subscribe immediately after
    /// authorizing it (`listener.rs:1570` then `:1592`, nothing in between),
    /// so there the hook means the subscription exists. A pattern subscribe is
    /// authorized at `:1497` and registered at `:1505` behind
    /// `rate_limiter.try_acquire()` at `:1502`, so a pattern batch refused by
    /// the rate limiter fires this hook and never registers. Treat the hook as
    /// "the engine permitted this", and do not let anything that must be
    /// correct wait on it without a deadline of its own.
    fn on_subscribed(&self, _identity: &ConnectionIdentity, _topics: &[String]) {}

    /// An operation fell outside the declarations, in warn or strict mode.
    fn on_violation(&self, _identity: &ConnectionIdentity, _reason: &str) {}
}

/// An observer that does nothing, used when nobody registered one.
struct NoObserver;
impl PolicyObserver for NoObserver {}

/// Whether the engine needs to install a policy at all (pure function).
///
/// Enforcement needs one. So does an observer, which is how another part of
/// the engine can watch admissions and subscriptions with enforcement off.
/// When neither applies the engine starts its listener the way it always did,
/// so the default configuration pays nothing, including on acton's per
/// notification [`IpcOperation::Deliver`] path.
#[must_use]
pub const fn policy_is_needed(mode: EnforcementMode, has_observer: bool) -> bool {
    mode.is_enforcing() || has_observer
}

/// Whether the name an unmanaged connection writes for itself counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UnmanagedNames {
    /// The engine can name the primitives it spawned, so a primitive is never
    /// unmanaged and a name an unmanaged connection claims proves nothing.
    #[default]
    Ignored,
    /// The engine cannot resolve process ancestry on this platform, so a
    /// primitive launched through a wrapper arrives unmanaged. Its `source` is
    /// then the only name there is: enough to catch a mistake, not a lie.
    Claimed,
}

/// The name to hold a connection to, and whether the engine vouches for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveName<'a> {
    /// The primitive name to check declarations against, if there is one.
    pub name: Option<&'a str>,
    /// Whether that name came from the engine rather than from the client.
    pub trusted: bool,
}

/// Decide which name enforcement applies to (pure function).
///
/// A managed connection is checked against the name the engine gave it, and the
/// `source` the client wrote is then a claim that has to match. An unmanaged
/// connection has no engine-given name: under [`UnmanagedNames::Ignored`] it
/// has no name at all, which leaves it the protocol topics and nothing else;
/// under [`UnmanagedNames::Claimed`] the claim is used, and it is still not
/// trusted. An empty `source` is not a claim either way.
#[must_use]
pub fn effective_name<'a>(
    identity: &'a ConnectionIdentity,
    claimed_source: Option<&'a str>,
    unmanaged: UnmanagedNames,
) -> EffectiveName<'a> {
    match identity {
        ConnectionIdentity::Primitive { name } => EffectiveName {
            name: Some(name),
            trusted: true,
        },
        ConnectionIdentity::Unmanaged { .. } => EffectiveName {
            name: match unmanaged {
                UnmanagedNames::Ignored => None,
                UnmanagedNames::Claimed => claimed_source,
            },
            trusted: false,
        },
    }
}

/// Hands every observation to each of several observers in turn.
///
/// The engine has two: startup readiness watches subscribes, and the
/// connection registry watches admissions so a dead primitive's connections
/// can be closed. Both inherit the trait's contract: no blocking, no awaiting.
pub struct Observers(Vec<Arc<dyn PolicyObserver>>);

impl Observers {
    /// Fan out to these observers, in order.
    #[must_use]
    pub fn new(observers: Vec<Arc<dyn PolicyObserver>>) -> Self {
        Self(observers)
    }
}

impl PolicyObserver for Observers {
    fn on_admitted(&self, identity: &ConnectionIdentity, connection_id: usize) {
        for observer in &self.0 {
            observer.on_admitted(identity, connection_id);
        }
    }

    fn on_subscribed(&self, identity: &ConnectionIdentity, topics: &[String]) {
        for observer in &self.0 {
            observer.on_subscribed(identity, topics);
        }
    }

    fn on_violation(&self, identity: &ConnectionIdentity, reason: &str) {
        for observer in &self.0 {
            observer.on_violation(identity, reason);
        }
    }
}

/// Borrowed only during the synchronous policy check. The outer transport
/// correlation identifies an IPC request and must never become a run ID.
#[derive(Clone, Copy)]
enum Request<'a> {
    Publish(&'a serde_json::Value, Option<&'a VerifiedAgent>),
    Subscribe,
}

/// Holds every connection to what its primitive declared.
pub struct EnginePolicy {
    agents: Option<Arc<AgentPolicy>>,
    declarations: Arc<DeclarationTable>,
    resolver: Arc<dyn IdentityResolver>,
    observer: Arc<dyn PolicyObserver>,
    /// Where a refusal goes to be turned into `system.error.<name>`.
    ///
    /// `authorize` runs on acton's connection task and must not block, and the
    /// subscription manager it would need does not exist until the listener has
    /// started, so the policy hands the report over and returns.
    rejections: Option<acton_reactive::runtime::mpsc::UnboundedSender<RejectionReport>>,
    /// Whether an unmanaged connection may be held to the name it claims.
    unmanaged_names: UnmanagedNames,
    /// Primitives whose events are delivered durably.
    durable: HashSet<String>,
}

// A policy's own state is fixed once it is built: the declaration table, the
// resolver, the observer and the channel are never mutated, and `authorize`
// takes `&self`. Nothing the policy owns can be left half written by a panic,
// so observing it after one is sound.
impl std::panic::RefUnwindSafe for EnginePolicy {}

impl EnginePolicy {
    /// Build a policy over the declarations and an identity resolver.
    #[must_use]
    pub fn new(
        declarations: Arc<DeclarationTable>,
        resolver: Arc<dyn IdentityResolver>,
        observer: Option<Arc<dyn PolicyObserver>>,
    ) -> Self {
        Self {
            agents: None,
            declarations,
            resolver,
            observer: observer.unwrap_or_else(|| Arc::new(NoObserver)),
            rejections: None,
            unmanaged_names: UnmanagedNames::default(),
            durable: HashSet::new(),
        }
    }

    /// Serve these primitives through durable deliveries, and nobody else.
    #[must_use]
    pub fn with_durable(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.durable = names.into_iter().collect();
        self
    }

    /// Require a fresh proof for each configured agent. A self-reported
    /// primitive name must never bypass the connection's proof requirement.
    #[must_use]
    pub fn with_agents(mut self, agents: Option<Arc<AgentPolicy>>) -> Self {
        self.agents = agents;
        self
    }

    /// Say what an unmanaged connection's own `source` is worth here.
    ///
    /// Startup passes [`UnmanagedNames::Claimed`] only on a platform where the
    /// engine cannot resolve process ancestry, because there a primitive
    /// behind a launcher arrives unmanaged through no fault of its own.
    #[must_use]
    pub const fn naming_unmanaged(mut self, unmanaged: UnmanagedNames) -> Self {
        self.unmanaged_names = unmanaged;
        self
    }

    /// Send every refusal to this channel, to be reported as an event.
    #[must_use]
    pub fn reporting_to(
        mut self,
        rejections: acton_reactive::runtime::mpsc::UnboundedSender<RejectionReport>,
    ) -> Self {
        self.rejections = Some(rejections);
        self
    }

    /// The Emergent message type a publish request carries, if it carries one.
    ///
    /// The envelope's own `message_type` is the registered wire name, always
    /// `"EmergentMessage"` here; the Emergent type is one level inside the
    /// payload. `payload` is already a `serde_json::Value`, so this is two
    /// borrows and no parsing.
    fn published_type(envelope: &IpcEnvelope) -> Option<&str> {
        envelope.payload.get("inner")?.get("message_type")?.as_str()
    }

    /// The `source` a publish request claims, if it claims one.
    fn claimed_source(envelope: &IpcEnvelope) -> Option<&str> {
        let source = envelope.payload.get("inner")?.get("source")?.as_str()?;
        (!source.is_empty()).then_some(source)
    }

    /// Log a violation, tell the observer, and report it if it was refused.
    fn record(
        &self,
        identity: &ConnectionIdentity,
        checked: Checked,
        name: Option<&str>,
        request: Request<'_>,
        message_type: &str,
    ) -> Result<(), IpcAccessDenied> {
        let operation = match request {
            Request::Publish(..) => Operation::Publish,
            Request::Subscribe => Operation::Subscribe,
        };
        // Authorization precedes deserialization. Check untrusted fallback
        // names and keep control characters out of the diagnostic. The SDK
        // limits wildcard patterns by length, not exact topic names.
        let name =
            name.filter(|n| n.len() <= PrimitiveName::MAX_LENGTH && PrimitiveName::new(*n).is_ok());
        let message_type = if (message_type.len() > MAX_PATTERN_LEN && message_type.contains('*'))
            || message_type.contains(char::is_control)
        {
            "<invalid or oversized topic>"
        } else {
            message_type
        };
        let mut report = RejectionReport::new(
            checked.verdict,
            name.unwrap_or(&identity.to_string()),
            operation,
            message_type,
            self.declarations.mode(),
        );
        warn!(
            primitive = %report.primitive,
            identity = %identity,
            identity.trusted = identity.is_managed(),
            operation = operation.as_str(),
            message.type = %message_type,
            mode = %self.declarations.mode(),
            "Declaration violation: {}",
            report.reason
        );
        self.observer.on_violation(identity, &report.reason);

        match checked.enforcement {
            Enforcement::Accept | Enforcement::Warn => Ok(()),
            Enforcement::Reject => {
                // `system.error.<name>` is attributed to a primitive. A
                // refusal that could not be tied to one has no name to
                // attribute the event to, so it stays in the log above.
                let denied = IpcAccessDenied::new(report.reason.clone());
                if let (Some(rejections), Some(_)) = (&self.rejections, name) {
                    if let Request::Publish(inner, agent) = request {
                        report.record_publish(inner, identity.is_managed(), agent);
                    }
                    if rejections.send(report).is_err() {
                        debug!("Rejection report dropped: the reporting task has stopped");
                    }
                }
                Err(denied)
            }
        }
    }

    /// Check one publish request.
    fn authorize_request(
        &self,
        identity: &ConnectionIdentity,
        envelope: &IpcEnvelope,
        agent: Option<&VerifiedAgent>,
    ) -> Result<(), IpcAccessDenied> {
        if envelope.message_type == crate::replay::EventReplay::NAME {
            // No broadcasts, fire-and-forget or stream replies. The broker
            // validates the exact grant on the admitted IPC context. Bound
            // the echoed request ID to stay within the reply frame reserve.
            if identity.is_managed()
                && envelope.target == "message_broker"
                && envelope.correlation_id.len() <= 256
                && envelope.expects_reply
                && !envelope.expects_stream
                && envelope.payload["topics"]
                    .as_array()
                    .is_some_and(|topics| (1..=crate::replay::MAX_TOPICS).contains(&topics.len()))
            {
                return Ok(());
            }
            return Err(IpcAccessDenied::new("replay refused"));
        }
        if envelope.message_type == DeliveryRequest::NAME {
            return self.authorize_deliveries(identity, envelope);
        }
        // Anything that is not an Emergent publish is not a declaration
        // question: acton's own traffic passes straight through.
        let Some(message_type) = Self::published_type(envelope) else {
            // Serde can also decode positional structs. Such a frame has no
            // named topic to authorize, including for the reserved audit feed.
            if matches!(
                envelope.message_type.as_str(),
                "EmergentMessage" | "SystemEvent"
            ) && (envelope.payload.is_array() || envelope.payload["inner"].is_array())
            {
                return Err(IpcAccessDenied::new("missing publish topic"));
            }
            return Ok(());
        };
        let claimed = Self::claimed_source(envelope);
        let names = if let Some(agents) = &self.agents {
            // Even an ordinary protocol query is stored with its source. Keep
            // an unauthenticated client from borrowing a protected name there.
            if !identity.is_managed() && claimed.is_some_and(|name| agents.requires_proof(name)) {
                return Err(IpcAccessDenied::new("agent authentication required"));
            }
            UnmanagedNames::Ignored
        } else {
            self.unmanaged_names
        };
        let effective = effective_name(identity, claimed, names);
        let request = Request::Publish(&envelope.payload["inner"], agent);

        // A name the engine established is one the message may not contradict.
        // On an unmanaged connection the claim IS the name, so there is
        // nothing to contradict and nothing this could catch.
        if effective.trusted {
            let source_check = self.declarations.check_source(effective.name, claimed);
            if source_check.verdict.is_violation() {
                self.record(
                    identity,
                    source_check,
                    effective.name,
                    request,
                    message_type,
                )?;
            }
        }

        let checked = self
            .declarations
            .check(effective.name, Operation::Publish, message_type);
        if checked.verdict.is_violation() {
            self.record(identity, checked, effective.name, request, message_type)?;
        }
        // An audit-only topic cannot become an application event, including
        // on a connection with a wildcard grant or enforcement turned off.
        if message_type.starts_with(ATTEMPT_PREFIX) {
            return Err(IpcAccessDenied::new("reserved audit topic"));
        }
        Ok(())
    }

    /// Check a request for durable deliveries. The refusals say what to do,
    /// because whoever wrote the primitive is the one who reads them.
    fn authorize_deliveries(
        &self,
        identity: &ConnectionIdentity,
        envelope: &IpcEnvelope,
    ) -> Result<(), IpcAccessDenied> {
        let Some(name) = identity.primitive_name() else {
            return Err(IpcAccessDenied::new(
                "durable deliveries go only to a primitive this engine started",
            ));
        };
        if !self.durable.contains(name) {
            return Err(IpcAccessDenied::new(format!(
                "primitive '{name}' is not durable: set durable = true on it in the engine config"
            )));
        }
        if envelope.target != "message_broker"
            || envelope.correlation_id.len() > 256
            || !envelope.expects_reply
            || envelope.expects_stream
        {
            return Err(IpcAccessDenied::new("malformed delivery request"));
        }
        Ok(())
    }

    /// Keep a durable primitive off the live feed for the topics it holds.
    ///
    /// A program that subscribes live would never acknowledge anything, so its
    /// events would pile up unseen while it looked healthy. That is what one
    /// built with an SDK that predates durable subscriptions does.
    fn authorize_durable_subscribe(name: &str, topics: &[String]) -> Result<(), IpcAccessDenied> {
        let bell = doorbell(name);
        match topics
            .iter()
            .find(|t| **t != bell && !is_protocol_topic(Operation::Subscribe, t))
        {
            None => Ok(()),
            Some(topic) => {
                let reason = format!(
                    "primitive '{name}' is durable, so it cannot subscribe to '{topic}' live: \
                     receive it through run_handler, run_sink or subscribe_durable, from an SDK \
                     that supports durable subscriptions"
                );
                warn!(primitive = %name, "Subscribe refused: {reason}");
                Err(IpcAccessDenied::new(reason))
            }
        }
    }

    /// Check one batch of subscription topics.
    ///
    /// acton applies a batch atomically, so the batch is judged as a whole: the
    /// first topic outside the declarations denies all of them and nothing is
    /// applied. The denial names that topic so the operator knows which.
    fn authorize_subscribe(
        &self,
        identity: &ConnectionIdentity,
        topics: &[String],
    ) -> Result<(), IpcAccessDenied> {
        // A subscribe frame carries no `source`, so a connection the engine
        // could not name has nothing to be checked against. That is not a hole
        // to wave through: the declaration table answers `None` with the
        // protocol topics and nothing else, which is exactly what a CLI query
        // needs and all an impostor gets.
        let effective = effective_name(identity, None, self.unmanaged_names);
        if let Some(name) = identity
            .primitive_name()
            .filter(|name| self.durable.contains(*name))
        {
            Self::authorize_durable_subscribe(name, topics)?;
            self.observer.on_subscribed(identity, topics);
            return Ok(());
        }
        for topic in topics {
            let checked = self
                .declarations
                .check(effective.name, Operation::Subscribe, topic);
            if checked.verdict.is_violation() {
                self.record(identity, checked, effective.name, Request::Subscribe, topic)?;
            }
        }
        self.observer.on_subscribed(identity, topics);
        Ok(())
    }
}

impl IpcSecurityPolicy for EnginePolicy {
    fn admit(&self, connection: IpcConnectionInfo) -> IpcAdmission<'_> {
        Box::pin(async move {
            let identity = self.resolver.resolve(connection.peer_credentials()).await?;
            debug!(
                identity = %identity,
                identity.trusted = identity.is_managed(),
                peer.pid = ?connection.peer_credentials().and_then(|p| p.pid()),
                connection = connection.connection_id(),
                "Admitted an IPC connection"
            );
            self.observer
                .on_admitted(&identity, connection.connection_id());
            Ok(match &self.agents {
                Some(agents) => IpcIdentity::new(AgentConnection::new(identity, agents)),
                None => IpcIdentity::new(identity),
            })
        })
    }

    fn authorize(
        &self,
        context: &IpcConnectionContext,
        operation: IpcOperation<'_>,
    ) -> Result<(), IpcAccessDenied> {
        // A connection with no identity of ours cannot have been admitted by
        // this policy. Treating it as unmanaged is the same answer admission
        // would have given it.
        let unidentified = ConnectionIdentity::Unmanaged { pid: None, uid: 0 };
        let (identity, agent) = if self.agents.is_some() {
            let connection = context
                .identity::<AgentConnection>()
                .ok_or_else(|| IpcAccessDenied::new("missing agent session"))?;
            let Some(peer) = connection.authorize(&operation)? else {
                return Ok(());
            };
            (peer, connection.verified_agent())
        } else {
            (
                context
                    .identity::<ConnectionIdentity>()
                    .unwrap_or(&unidentified),
                None,
            )
        };

        match operation {
            IpcOperation::Request(envelope) => self.authorize_request(identity, envelope, agent),
            IpcOperation::Subscribe(topics) | IpcOperation::SubscribePatterns(topics) => {
                self.authorize_subscribe(identity, topics)
            }
            // Dropping a subscription, asking what exists, and receiving a
            // notification are not declaration questions. Delivery in
            // particular is evaluated per notification per subscriber on the
            // broker's own task, and is redundant once subscribing is bound,
            // so it stays a single match arm and no work.
            IpcOperation::Unsubscribe(_)
            | IpcOperation::UnsubscribePatterns(_)
            | IpcOperation::Discover
            | IpcOperation::Deliver(_) => Ok(()),
            // acton marks IpcOperation non-exhaustive, so a version that adds
            // an operation must not silently start denying it.
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declarations::Declarations;
    use crate::ipc_identity::unmanaged_from;
    use crate::primitives::PrimitiveKind;
    use acton_reactive::ipc::PeerCredentials;
    use std::sync::Mutex;

    /// Stands in for a resolver in the tests that only need the policy built.
    ///
    /// `admit` is exercised by the live proof, not here: `PeerCredentials` has
    /// no public constructor, so there is nothing to hand it.
    struct NoResolver;

    #[async_trait::async_trait]
    impl crate::ipc_identity::IdentityResolver for NoResolver {
        async fn resolve(
            &self,
            _peer: Option<PeerCredentials>,
        ) -> Result<ConnectionIdentity, IpcAccessDenied> {
            Ok(unmanaged_from(None, 0))
        }
    }

    fn managed(name: &str) -> ConnectionIdentity {
        ConnectionIdentity::Primitive {
            name: name.to_string(),
        }
    }

    fn unmanaged() -> ConnectionIdentity {
        unmanaged_from(Some(4242), 1000)
    }

    /// Records every violation the policy reported.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    impl Recorder {
        fn seen(&self) -> Vec<String> {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    impl PolicyObserver for Recorder {
        fn on_violation(&self, _identity: &ConnectionIdentity, reason: &str) {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(reason.to_string());
        }
    }

    /// The text of a denial, failing the test when the operation was allowed.
    fn denial(result: Result<(), IpcAccessDenied>, expectation: &str) -> String {
        match result {
            Ok(()) => panic!("{expectation}"),
            Err(denied) => denied.to_string(),
        }
    }

    fn declarations(mode: EnforcementMode) -> Arc<DeclarationTable> {
        Arc::new(DeclarationTable::new(
            mode,
            [
                (
                    "timer".to_owned(),
                    Declarations::new(PrimitiveKind::Source, &["timer.tick".to_owned()], &[]),
                ),
                (
                    "console".to_owned(),
                    Declarations::new(PrimitiveKind::Sink, &[], &["timer.*".to_owned()]),
                ),
            ],
        ))
    }

    fn policy(mode: EnforcementMode) -> (EnginePolicy, Arc<Recorder>) {
        let recorder = Arc::new(Recorder::default());
        let policy = EnginePolicy::new(
            declarations(mode),
            Arc::new(NoResolver),
            Some(recorder.clone()),
        );
        (policy, recorder)
    }

    fn publish(source: &str, message_type: &str) -> IpcEnvelope {
        IpcEnvelope::new(
            "message_broker",
            "EmergentMessage",
            serde_json::json!({
                "inner": { "source": source, "message_type": message_type }
            }),
        )
    }

    // ========================================================================
    // Which name enforcement applies to
    // ========================================================================

    #[test]
    fn a_managed_connection_is_held_to_the_name_the_engine_gave_it() {
        let identity = managed("timer");
        for unmanaged in [UnmanagedNames::Ignored, UnmanagedNames::Claimed] {
            assert_eq!(
                effective_name(&identity, Some("console"), unmanaged),
                EffectiveName {
                    name: Some("timer"),
                    trusted: true
                },
                "a claim does not override the engine's own answer"
            );
            assert_eq!(
                effective_name(&identity, None, unmanaged),
                EffectiveName {
                    name: Some("timer"),
                    trusted: true
                }
            );
        }
    }

    #[test]
    fn an_unmanaged_connection_is_nobody_while_the_engine_can_name_its_own() {
        // A primitive the engine spawned is never unmanaged, so a name on an
        // unmanaged connection is not evidence of anything.
        let identity = unmanaged();
        assert_eq!(
            effective_name(&identity, Some("timer"), UnmanagedNames::Ignored),
            EffectiveName {
                name: None,
                trusted: false
            }
        );
        assert_eq!(
            effective_name(&identity, None, UnmanagedNames::Ignored),
            EffectiveName {
                name: None,
                trusted: false
            }
        );
    }

    #[test]
    fn an_unmanaged_connection_falls_back_to_its_claim_where_ancestry_is_unreadable() {
        let identity = unmanaged();
        assert_eq!(
            effective_name(&identity, Some("timer"), UnmanagedNames::Claimed),
            EffectiveName {
                name: Some("timer"),
                trusted: false
            },
            "the claim is used, and it is not trusted"
        );
        assert_eq!(
            effective_name(&identity, None, UnmanagedNames::Claimed),
            EffectiveName {
                name: None,
                trusted: false
            },
            "claiming nothing leaves nothing to check against"
        );
    }

    // ========================================================================
    // Publishing
    // ========================================================================

    #[test]
    fn a_policy_is_installed_only_when_it_has_something_to_do() {
        let cases = [
            (EnforcementMode::Off, false, false),
            (EnforcementMode::Off, true, true),
            (EnforcementMode::Warn, false, true),
            (EnforcementMode::Strict, false, true),
        ];
        for (mode, has_observer, expected) in cases {
            assert_eq!(
                policy_is_needed(mode, has_observer),
                expected,
                "mode {mode} with observer {has_observer}"
            );
        }
    }

    #[test]
    fn a_declared_publish_is_authorized_in_every_mode() {
        for mode in [
            EnforcementMode::Off,
            EnforcementMode::Warn,
            EnforcementMode::Strict,
        ] {
            let (policy, recorder) = policy(mode);
            assert!(
                policy
                    .authorize_request(&managed("timer"), &publish("timer", "timer.tick"), None)
                    .is_ok(),
                "mode {mode}"
            );
            assert!(recorder.seen().is_empty(), "mode {mode}");
        }
    }

    #[test]
    fn an_undeclared_publish_is_reported_in_warn_and_refused_in_strict() {
        let cases = [
            (EnforcementMode::Off, true, 0),
            (EnforcementMode::Warn, true, 1),
            (EnforcementMode::Strict, false, 1),
        ];
        for (mode, allowed, reports) in cases {
            let (policy, recorder) = policy(mode);
            let decision = policy.authorize_request(
                &managed("timer"),
                &publish("timer", "timer.undeclared"),
                None,
            );
            assert_eq!(decision.is_ok(), allowed, "mode {mode}");
            assert_eq!(recorder.seen().len(), reports, "mode {mode}");
        }
    }

    #[test]
    fn an_undeclared_publish_is_caught_on_a_connection_named_by_its_claim() {
        // Where ancestry cannot be read, a primitive naming itself honestly
        // still cannot publish what it never declared.
        let (policy, _) = policy(EnforcementMode::Strict);
        let policy = policy.naming_unmanaged(UnmanagedNames::Claimed);
        let denied = denial(
            policy.authorize_request(&unmanaged(), &publish("timer", "timer.undeclared"), None),
            "an undeclared publish is refused whatever the connection",
        );
        assert_eq!(
            denied,
            "'timer' tried to publish 'timer.undeclared', which is not in its declared publishes list"
        );
    }

    #[test]
    fn a_managed_publish_may_not_name_a_source_other_than_its_own_connection() {
        let (policy, _) = policy(EnforcementMode::Strict);
        let denied = denial(
            policy.authorize_request(&managed("timer"), &publish("console", "timer.tick"), None),
            "a spoofed source is refused on a managed connection",
        );
        assert!(denied.contains("named a different source"), "{denied}");
    }

    #[test]
    fn an_unmanaged_publish_may_not_borrow_a_configured_primitives_name() {
        // The gap #24 closes. A process the engine did not spawn publishing
        // exactly what `timer` declared, as `timer`, is refused: the engine
        // spawned timer itself and would have named the connection.
        let (policy, _) = policy(EnforcementMode::Strict);
        let denied = denial(
            policy.authorize_request(&unmanaged(), &publish("timer", "timer.tick"), None),
            "an outside process may not publish as 'timer'",
        );
        assert!(denied.contains("could not tie"), "{denied}");
    }

    #[test]
    fn a_publish_claiming_a_primitive_that_is_not_configured_is_refused() {
        let (policy, _) = policy(EnforcementMode::Strict);
        let policy = policy.naming_unmanaged(UnmanagedNames::Claimed);
        let denied = denial(
            policy.authorize_request(&unmanaged(), &publish("intruder", "anything.at.all"), None),
            "an unconfigured name is refused",
        );
        assert!(
            denied.contains("no primitive of that name is configured"),
            "{denied}"
        );
    }

    #[test]
    fn a_publish_claiming_nothing_at_all_is_refused_in_strict() {
        let (policy, _) = policy(EnforcementMode::Strict);
        let denied = denial(
            policy.authorize_request(&unmanaged(), &publish("", "anything.at.all"), None),
            "a connection offering no name is refused",
        );
        assert!(denied.contains("could not tie"), "{denied}");
    }

    #[test]
    fn a_request_that_is_not_an_emergent_publish_is_not_a_declaration_question() {
        let (policy, recorder) = policy(EnforcementMode::Strict);
        let envelope = IpcEnvelope::new(
            "message_broker",
            "SystemEvent",
            serde_json::json!({ "event": "started" }),
        );
        assert!(
            policy
                .authorize_request(&managed("timer"), &envelope, None)
                .is_ok()
        );
        assert!(recorder.seen().is_empty());
    }

    #[test]
    fn an_unidentified_connection_may_still_ask_the_engine_a_protocol_question() {
        let (policy, recorder) = policy(EnforcementMode::Strict);
        assert!(
            policy
                .authorize_request(&unmanaged(), &publish("", "system.request.topology"), None)
                .is_ok(),
            "a CLI or topology viewer keeps working under strict"
        );
        assert!(recorder.seen().is_empty());
    }

    // ========================================================================
    // Subscribing
    // ========================================================================

    #[test]
    fn a_subscribe_batch_is_refused_whole_when_one_topic_is_undeclared() {
        let (policy, recorder) = policy(EnforcementMode::Strict);
        let identity = managed("console");
        assert!(
            policy
                .authorize_subscribe(&identity, &["timer.tick".to_owned()])
                .is_ok()
        );
        let denied = denial(
            policy.authorize_subscribe(
                &identity,
                &["timer.tick".to_owned(), "secrets.all".to_owned()],
            ),
            "a batch containing an undeclared topic is refused",
        );
        assert!(denied.contains("'secrets.all'"), "{denied}");
        assert_eq!(recorder.seen().len(), 1);
    }

    #[test]
    fn a_source_may_not_subscribe_at_all() {
        let (policy, _) = policy(EnforcementMode::Strict);
        let denied = denial(
            policy.authorize_subscribe(&managed("timer"), &["timer.tick".to_owned()]),
            "a source has nothing it may subscribe to",
        );
        assert!(denied.contains("its kind cannot subscribe"), "{denied}");
    }

    #[test]
    fn an_unmanaged_connection_may_subscribe_to_protocol_topics_and_nothing_else() {
        // A subscribe frame carries no name, so before #24 this could not be
        // judged at all. Now an unmanaged connection is one the engine did not
        // spawn, and it gets what a CLI needs and no more.
        let (policy, recorder) = policy(EnforcementMode::Strict);
        assert!(
            policy
                .authorize_subscribe(&unmanaged(), &["system.response.topology".to_owned()])
                .is_ok(),
            "a topology query still works under strict"
        );
        let denied = denial(
            policy.authorize_subscribe(&unmanaged(), &["timer.tick".to_owned()]),
            "an outside process may not subscribe to a topology topic",
        );
        assert!(denied.contains("could not tie"), "{denied}");
        assert_eq!(recorder.seen().len(), 1);
    }

    #[test]
    fn a_primitive_may_not_subscribe_to_a_topic_it_did_not_declare() {
        let (policy, _) = policy(EnforcementMode::Strict);
        let denied = denial(
            policy.authorize_subscribe(&managed("console"), &["secrets.all".to_owned()]),
            "an undeclared topic is refused to a primitive the engine named",
        );
        assert!(
            denied.contains("not in its declared subscribes list"),
            "{denied}"
        );
    }

    #[test]
    fn an_authorized_subscription_reaches_the_observer() {
        // Issue #66 uses on_subscribed as its readiness signal.
        #[derive(Default)]
        struct Ready(Mutex<Vec<String>>);
        impl PolicyObserver for Ready {
            fn on_subscribed(&self, _identity: &ConnectionIdentity, topics: &[String]) {
                self.0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend_from_slice(topics);
            }
        }
        let ready = Arc::new(Ready::default());
        let policy = EnginePolicy::new(
            declarations(EnforcementMode::Strict),
            Arc::new(NoResolver),
            Some(ready.clone()),
        );
        assert!(
            policy
                .authorize_subscribe(&managed("console"), &["timer.tick".to_owned()])
                .is_ok()
        );
        assert_eq!(
            ready.0.lock().unwrap_or_else(|e| e.into_inner()).as_slice(),
            ["timer.tick"]
        );
    }

    // ========================================================================
    // Everything else acton can ask
    // ========================================================================

    #[test]
    fn replay_requires_a_private_bounded_request_from_a_managed_socket() {
        let (policy, _) = policy(EnforcementMode::Off);
        let mut frame = IpcEnvelope::new_request(
            "message_broker",
            "EventReplay",
            serde_json::json!({"topics":["timer.tick"]}),
        );
        let refused = |frame: &IpcEnvelope| {
            policy
                .authorize_request(&managed("console"), frame, None)
                .is_err()
        };
        assert!(
            policy
                .authorize_request(&unmanaged(), &frame, None)
                .is_err()
        );
        frame.expects_stream = true;
        assert!(refused(&frame));
        frame.expects_stream = false;
        frame.expects_reply = false;
        assert!(refused(&frame));
        frame.expects_reply = true;
        frame.target = "other".into();
        assert!(refused(&frame));
        frame.target = "message_broker".into();
        frame.payload = serde_json::json!({"topics":[]});
        assert!(refused(&frame));
        frame.payload = serde_json::json!({"topics":vec!["x";65]});
        assert!(refused(&frame));
        frame.payload = serde_json::json!({"topics":["timer.tick"]});
        frame.correlation_id = "x".repeat(257);
        assert!(refused(&frame));
    }

    #[test]
    fn only_strict_publishes_capture_inner_ids_and_trust_the_connection() -> anyhow::Result<()> {
        use crate::messages::{CorrelationId, MessageId};
        use serde_json::json;
        let id = MessageId::new();
        let run = CorrelationId::new();
        let parent = MessageId::new();
        let mut frame = publish("spoofed", "timer.tick");
        frame.correlation_id = CorrelationId::new().to_string();
        frame.payload["inner"] = json!({
            "source": "spoofed", "message_type": "timer.tick", "id": id,
            "correlation_id": run, "causation_id": parent, "payload": "secret",
            "metadata": {"verified_agent":{"uri":"spoofed"},"source_verified":false}
        });
        for mode in [
            EnforcementMode::Off,
            EnforcementMode::Warn,
            EnforcementMode::Strict,
        ] {
            let (tx, mut rx) = acton_reactive::runtime::mpsc::unbounded_channel();
            let policy = policy(mode).0.reporting_to(tx);
            let result = policy.authorize_request(&managed("timer"), &frame, None);
            if mode == EnforcementMode::Strict {
                assert!(result.is_err());
                let events = rx.try_recv()?.events()?;
                let records: Vec<_> = events.records().collect();
                let [attempt, error] = records.as_slice() else {
                    anyhow::bail!("expected a pair")
                };
                assert_eq!(attempt.message_type.as_str(), "system.attempt.timer");
                assert_eq!(attempt.payload["source_verified"], true);
                assert_eq!(attempt.payload["verified_agent"], json!(null));
                assert_eq!(attempt.causation_id, Some((&parent).into()));
                assert_eq!(error.payload["rejected_message_id"], id.to_string());
                assert_eq!(error.payload["rejected_correlation_id"], run.to_string());
                assert_eq!(error.payload["rejected_causation_id"], parent.to_string());
                assert_eq!(error.causation_id, Some((&attempt.id).into()));
                assert_eq!(error.correlation_id.as_ref(), Some(&run));
                assert_eq!(attempt.correlation_id, error.correlation_id);
                let text = serde_json::to_string(&records)?;
                assert!(!text.contains("secret") && !text.contains("spoofed"));
            } else {
                assert!(result.is_ok());
            }
            assert!(rx.try_recv().is_err());
        }
        Ok(())
    }

    #[test]
    fn an_unmanaged_name_is_a_claim_even_when_declarations_use_it() -> anyhow::Result<()> {
        let (tx, mut rx) = acton_reactive::runtime::mpsc::unbounded_channel();
        let policy = policy(EnforcementMode::Strict)
            .0
            .naming_unmanaged(UnmanagedNames::Claimed)
            .reporting_to(tx);
        let frame = publish("timer", "timer.undeclared");
        assert!(
            policy
                .authorize_request(&unmanaged(), &frame, None)
                .is_err()
        );
        let events = rx.try_recv()?.events()?;
        let attempt = events
            .records()
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing attempt"))?;
        assert_eq!(attempt.payload["source_verified"], false);
        assert_eq!(
            events.report().payload.get("rejected_message_id"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(events.report().correlation_id, None);
        Ok(())
    }

    #[test]
    fn a_valid_exact_topic_keeps_its_name_beyond_the_wildcard_limit() -> anyhow::Result<()> {
        let (tx, mut rx) = acton_reactive::runtime::mpsc::unbounded_channel();
        let policy = policy(EnforcementMode::Strict).0.reporting_to(tx);
        let topic = format!("timer.{}", "x".repeat(MAX_PATTERN_LEN));
        let request = publish("timer", &topic);
        assert!(
            policy
                .authorize_request(&managed("timer"), &request, None)
                .is_err()
        );
        assert_eq!(rx.try_recv()?.message_type, topic);
        Ok(())
    }

    #[test]
    fn audit_topics_are_reserved_even_without_declaration_enforcement() {
        let (policy, _) = policy(EnforcementMode::Off);
        for wire in ["EmergentMessage", "SystemEvent"] {
            let mut frame = publish("timer", "system.attempt.timer");
            frame.message_type = wire.into();
            assert!(
                policy
                    .authorize_request(&managed("timer"), &frame, None)
                    .is_err()
            );
            frame.payload = serde_json::json!([frame.payload["inner"]]);
            assert!(
                policy
                    .authorize_request(&managed("timer"), &frame, None)
                    .is_err()
            );
        }
    }

    #[test]
    fn a_rejection_that_names_nobody_is_logged_and_not_reported_as_an_event() {
        let (tx, mut rx) = acton_reactive::runtime::mpsc::unbounded_channel();
        let policy = EnginePolicy::new(
            declarations(EnforcementMode::Strict),
            Arc::new(NoResolver),
            None,
        )
        .reporting_to(tx);

        // Named: reported, so a sink on system.error.* sees it.
        assert!(
            policy
                .authorize_request(
                    &managed("timer"),
                    &publish("timer", "timer.undeclared"),
                    None
                )
                .is_err()
        );
        match rx.try_recv() {
            Ok(reported) => assert_eq!(reported.primitive, "timer"),
            Err(e) => panic!("a named refusal is reported, not dropped: {e}"),
        }

        // Unnamed: there is no primitive to attribute an event to.
        assert!(
            policy
                .authorize_request(&unmanaged(), &publish("", "anything.at.all"), None)
                .is_err()
        );
        assert!(
            rx.try_recv().is_err(),
            "a refusal that names nobody stays in the log"
        );
    }

    // ========================================================================
    // Durable deliveries
    // ========================================================================

    #[test]
    fn only_a_durable_primitive_may_ask_for_deliveries() {
        let (policy, _) = policy(EnforcementMode::Off);
        let policy = policy.with_durable(["console".to_owned()]);
        let ask = |envelope: &IpcEnvelope, who: &ConnectionIdentity| {
            policy.authorize_request(who, envelope, None)
        };
        let request =
            IpcEnvelope::new_request("message_broker", "DeliveryRequest", serde_json::json!({}));
        assert!(ask(&request, &managed("console")).is_ok());
        assert!(
            denial(ask(&request, &managed("timer")), "not durable").contains("set durable = true")
        );
        assert!(denial(ask(&request, &unmanaged()), "nobody").contains("this engine started"));

        let mut unanswerable = request.clone();
        unanswerable.expects_reply = false;
        assert!(ask(&unanswerable, &managed("console")).is_err());
        let elsewhere = IpcEnvelope::new_request("other", "DeliveryRequest", serde_json::json!({}));
        assert!(ask(&elsewhere, &managed("console")).is_err());
    }

    #[test]
    fn a_durable_primitive_cannot_take_its_topics_live_in_any_mode() {
        for mode in [
            EnforcementMode::Off,
            EnforcementMode::Warn,
            EnforcementMode::Strict,
        ] {
            let (policy, _) = policy(mode);
            let policy = policy.with_durable(["console".to_owned()]);
            let subscribe = |topics: &[&str]| {
                let topics: Vec<String> = topics.iter().map(|t| (*t).to_owned()).collect();
                policy.authorize_subscribe(&managed("console"), &topics)
            };
            assert!(subscribe(&["system.shutdown", "DeliveriesReady.console"]).is_ok());
            assert!(
                denial(subscribe(&["system.shutdown", "timer.*"]), "live").contains("'timer.*'")
            );
            assert!(subscribe(&["DeliveriesReady.other"]).is_err());
        }
    }
}
