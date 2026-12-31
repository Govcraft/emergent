//! Small, one-way state machine owned by Acton's IPC context. Dropping the
//! connection drops the challenge, any proof and all permission to use it.

use super::{AgentPolicy, Binding};
use crate::ipc_identity::ConnectionIdentity;
use acton_reactive::ipc::{IpcAccessDenied, IpcConnectionContext, IpcEnvelope, IpcOperation};
use agent_uri_attestation::MAX_TOKEN_LENGTH;
use chrono::{DateTime, Utc};
use emergent_client::VerifiedAgent;
use emergent_client::types::PrimitiveName;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const CHALLENGE_TTL: Duration = Duration::from_secs(30);

pub(super) struct Challenge {
    pub binding: Arc<Binding>,
    pub nonce: String,
    issued: Instant,
    used: AtomicBool,
}

impl Challenge {
    pub fn fresh(&self) -> bool {
        self.issued.elapsed() < CHALLENGE_TTL
    }
}

pub(super) struct Verified {
    binding: Arc<Binding>,
    pub public: VerifiedAgent,
    expiration: DateTime<Utc>,
    deadline: Instant,
}

impl Verified {
    pub fn new(
        binding: Arc<Binding>,
        public: VerifiedAgent,
        expiration: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        let deadline = Instant::now().checked_add((expiration - now).to_std().ok()?)?;
        Some(Self {
            binding,
            public,
            expiration,
            deadline,
        })
    }

    pub fn active(&self) -> bool {
        Instant::now() < self.deadline && Utc::now() < self.expiration
    }
}

// Committing to an ordinary connection prevents changing identities under
// queued messages or subscriptions. Discovery alone is safe before login.
enum Mode {
    Ordinary,
    Challenge(Challenge),
}

/// What actually bound the source name of an accepted publish. The proof
/// concerns the publisher only, never the authorization of an action.
#[derive(Debug, Clone, Copy)]
pub(crate) enum VerifiedSource {
    Agent,
    Process,
}

impl VerifiedSource {
    pub(crate) fn at_ingress(
        context: Option<&IpcConnectionContext>,
        source: &PrimitiveName,
    ) -> Option<Self> {
        // Authorization already checked expiry. A subsequent disconnect
        // cannot erase proof of a message accepted on that socket.
        let ctx = context?;
        let identity = if let Some(connection) = ctx.identity::<AgentConnection>() {
            if let Some(principal) = connection.principal() {
                return (&principal.binding.name == source).then_some(Self::Agent);
            }
            &connection.peer
        } else {
            ctx.identity::<ConnectionIdentity>()?
        };
        (identity.primitive_name()? == source.as_str()).then_some(Self::Process)
    }
}

pub(crate) struct AgentConnection {
    peer: ConnectionIdentity,
    required: bool,
    mode: OnceLock<Mode>,
    verified: OnceLock<Verified>,
}

fn denied() -> IpcAccessDenied {
    IpcAccessDenied::new("agent authentication or permission required")
}

impl AgentConnection {
    pub(crate) fn new(peer: ConnectionIdentity, policy: &AgentPolicy) -> Self {
        let required = peer
            .primitive_name()
            .is_some_and(|name| policy.requires_proof(name));
        Self {
            peer,
            required,
            mode: OnceLock::new(),
            verified: OnceLock::new(),
        }
    }

    pub(super) fn start(&self, binding: Arc<Binding>) -> Option<&Challenge> {
        self.start_at(binding, Instant::now())
    }

    pub(super) fn start_at(&self, binding: Arc<Binding>, issued: Instant) -> Option<&Challenge> {
        match self.peer.primitive_name() {
            Some(name) if name == binding.name.as_str() && binding.external.is_none() => {}
            None if binding.external.is_some() => {}
            _ => return None,
        }
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).ok()?;
        self.mode
            .set(Mode::Challenge(Challenge {
                binding,
                nonce: hex::encode(bytes),
                issued,
                used: AtomicBool::new(false),
            }))
            .ok()?;
        self.challenge()
    }

    fn challenge(&self) -> Option<&Challenge> {
        match self.mode.get()? {
            Mode::Challenge(challenge) => Some(challenge),
            Mode::Ordinary => None,
        }
    }

    pub(super) fn take_challenge(&self) -> Option<&Challenge> {
        let challenge = self.challenge()?;
        (!challenge.used.swap(true, Ordering::AcqRel) && challenge.fresh()).then_some(challenge)
    }

    pub(super) fn establish(&self, verified: Verified) -> bool {
        self.verified.set(verified).is_ok()
    }

    pub(super) fn principal(&self) -> Option<&Verified> {
        self.verified.get()
    }

    /// Snapshot the public identity only after authorizing this operation.
    pub(crate) fn verified_agent(&self) -> Option<&VerifiedAgent> {
        self.principal().map(|verified| &verified.public)
    }

    fn access(&self) -> Result<Option<&Verified>, IpcAccessDenied> {
        if let Some(verified) = self.principal() {
            return verified
                .active()
                .then_some(Some(verified))
                .ok_or_else(denied);
        }
        if self.required || !matches!(self.mode.get_or_init(|| Mode::Ordinary), Mode::Ordinary) {
            return Err(denied());
        }
        Ok(None)
    }

    /// Only a live, managed connection can exercise a replay grant. This
    /// check also covers expiry between IPC admission and the broker read.
    pub(crate) fn replay_peer(&self) -> Option<&ConnectionIdentity> {
        self.access().ok()?;
        self.peer.is_managed().then_some(&self.peer)
    }

    // Check shape and size before the broker clones an authentication request
    // or schedules signature verification. Only the broker can consume a nonce.
    fn admit_login(&self, frame: &IpcEnvelope) -> bool {
        if frame.target != "message_broker" || !frame.expects_reply || frame.expects_stream {
            return false;
        }
        let Some(fields) = frame.payload.as_object().filter(|map| map.len() == 2) else {
            return false;
        };
        let bounded = |field: &str, limit| {
            fields
                .get(field)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| s.len() <= limit)
        };
        match frame.message_type.as_str() {
            "AgentChallenge" => {
                self.mode.get().is_none()
                    && bounded("name", PrimitiveName::MAX_LENGTH)
                    && bounded("audience", MAX_TOKEN_LENGTH)
            }
            "AgentAuthenticate" => {
                self.challenge()
                    .is_some_and(|c| c.fresh() && !c.used.load(Ordering::Acquire))
                    && bounded("token", MAX_TOKEN_LENGTH)
                    && bounded("signature", 128)
            }
            _ => false,
        }
    }

    /// Return the process identity for ordinary declaration checks. A verified
    /// external agent has its own exact grants and never borrows a local name.
    pub(crate) fn authorize(
        &self,
        op: &IpcOperation<'_>,
    ) -> Result<Option<&ConnectionIdentity>, IpcAccessDenied> {
        match op {
            IpcOperation::Request(frame)
                if matches!(
                    frame.message_type.as_str(),
                    "AgentChallenge" | "AgentAuthenticate"
                ) =>
            {
                return self.admit_login(frame).then_some(None).ok_or_else(denied);
            }
            IpcOperation::Discover
            | IpcOperation::Unsubscribe(_)
            | IpcOperation::UnsubscribePatterns(_) => return Ok(None),
            _ => {}
        }
        // Replay and durable deliveries are private requests, never a publish.
        // Preserve the connection's proof requirement before checking the
        // reader's grant or the subscription.
        if matches!(op, IpcOperation::Request(frame) if matches!(
            frame.message_type.as_str(),
            crate::replay::EventReplay::NAME | crate::durable::DeliveryRequest::NAME
        )) {
            return self.replay_peer().map(Some).ok_or_else(denied);
        }
        let verified = self.access()?;
        if let IpcOperation::Request(frame) = op {
            check_publish(frame, verified)?;
        }
        let Some(grants) = verified.and_then(|v| v.binding.external.as_ref()) else {
            return Ok(Some(&self.peer));
        };
        let can_read =
            |topic: &str| topic == "system.shutdown" || grants.subscribes.contains(topic);
        let permitted = match op {
            IpcOperation::Request(frame) => frame.payload["inner"]["message_type"]
                .as_str()
                .is_some_and(|topic| grants.publishes.contains(topic)),
            IpcOperation::Subscribe(topics) => topics.iter().all(|t| can_read(t)),
            IpcOperation::Deliver(push) => can_read(&push.message_type),
            _ => false,
        };
        permitted.then_some(None).ok_or_else(denied)
    }
}

fn check_publish(frame: &IpcEnvelope, verified: Option<&Verified>) -> Result<(), IpcAccessDenied> {
    // The declaration check inspects named fields. Only accept that shape,
    // even though serde also understands positional structs.
    if frame.target != "message_broker"
        || frame.message_type != "EmergentMessage"
        || frame.expects_stream
    {
        return Err(denied());
    }
    let inner = &frame.payload["inner"];
    if !inner["message_type"].is_string() || !inner["source"].is_string() {
        return Err(denied());
    }
    if let Some(agent) = verified {
        if inner["source"].as_str() != Some(agent.binding.name.as_str()) {
            return Err(denied());
        }
        if !inner["metadata"].is_null() && !inner["metadata"].is_object() {
            return Err(IpcAccessDenied::new(
                "verified publishes require object metadata or none",
            ));
        }
    }
    Ok(())
}
