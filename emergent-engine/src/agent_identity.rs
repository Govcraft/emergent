//! Agent identities belong to the admitted IPC connection. The issuer vouches
//! for a URI and key. Only the holder of that key can answer this connection's
//! challenge. The topology separately determines what that identity may do.

mod config;
mod session;
#[cfg(test)]
mod tests;
pub use config::{AgentIdentityConfig, AgentPolicy};
pub(crate) use session::{AgentConnection, VerifiedSource};

use acton_reactive::ipc::IpcConnectionContext;
use agent_uri_attestation::{MAX_TOKEN_LENGTH, RevocationCheck};
use chrono::{DateTime, Utc};
use config::Binding;
use ed25519_dalek::{Signature, VerifyingKey};
use emergent_client::{EmergentMessage, VerifiedAgent};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use session::{Challenge, Verified};
use std::{borrow::Cow, fmt, sync::Arc};

/// First, private request to the broker. Never a pub/sub message.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentChallenge {
    name: String,
    audience: String,
}

/// Proof submitted only to the broker. No signing key crosses the socket.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentAuthenticate {
    token: String,
    signature: String,
}

impl fmt::Debug for AgentAuthenticate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AgentAuthenticate([redacted])")
    }
}

/// Direct reply to an identity request. Never broadcast or persisted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentReply(Value);

impl AgentReply {
    /// A uniform failure keeps unverified claims out of diagnostics.
    #[must_use]
    pub fn denied() -> Self {
        Self(json!({"error":"agent authentication refused"}))
    }
}

impl AgentPolicy {
    pub(crate) fn requires_proof(&self, name: &str) -> bool {
        self.bindings.contains_key(name)
    }

    /// Issue one fresh challenge to an eligible connection.
    #[must_use]
    pub fn challenge(
        &self,
        ctx: Option<&IpcConnectionContext>,
        request: &AgentChallenge,
    ) -> AgentReply {
        let Some(connection) = live_connection(ctx) else {
            return AgentReply::denied();
        };
        let Some(binding) = self.bindings.get(&request.name) else {
            return AgentReply::denied();
        };
        if request.audience != self.audience {
            return AgentReply::denied();
        }
        let Some(challenge) = connection.start(Arc::clone(binding)) else {
            return AgentReply::denied();
        };
        AgentReply(json!({
            "name": request.name,
            "audience": self.audience,
            "challenge": challenge.nonce,
        }))
    }

    /// Consume the challenge even on failure. Signature checks run on a
    /// blocking worker, never in Acton's synchronous authorization hook.
    #[must_use]
    pub fn authenticate(
        &self,
        ctx: Option<&IpcConnectionContext>,
        proof: &AgentAuthenticate,
    ) -> AgentReply {
        let Some(connection) = live_connection(ctx) else {
            return AgentReply::denied();
        };
        let Some(challenge) = connection.take_challenge() else {
            return AgentReply::denied();
        };
        let Some(verified) = self.verify(challenge, proof, Utc::now()) else {
            return AgentReply::denied();
        };
        if live_connection(ctx).is_none() || !challenge.fresh() || !verified.active() {
            return AgentReply::denied();
        }
        let response = AgentReply(json!({"verified_agent": verified.public}));
        if connection.establish(verified) {
            response
        } else {
            AgentReply::denied()
        }
    }

    fn verify(
        &self,
        challenge: &Challenge,
        proof: &AgentAuthenticate,
        now: DateTime<Utc>,
    ) -> Option<Verified> {
        if proof.token.len() > MAX_TOKEN_LENGTH || proof.signature.len() != 128 {
            return None;
        }
        let mut bytes = [0; 64];
        hex::decode_to_slice(&proof.signature, &mut bytes).ok()?;
        let binding = &challenge.binding;
        let claims = self
            .verifier
            .verify_for_capability_and_audience_at(
                &proof.token,
                &binding.uri,
                &binding.capability,
                &self.audience,
                now,
            )
            .ok()?;
        // The library also supports audience-free tokens. A login to this
        // engine specifically requires the issuer to name its audience.
        if claims.aud.as_deref() != Some(&self.audience)
            || claims.exp <= now
            || !valid_identifier(&claims.jti)
        {
            return None;
        }
        let holder = claims.agent_verifying_key().ok()?;
        if self.revoked_keys.is_key_revoked(&holder) {
            return None;
        }
        let key = VerifyingKey::from_bytes(&holder.to_bytes()).ok()?;
        let transcript = format!(
            "emergent-agent-v1\n{}\n{}\n{}\n{}",
            binding.name, self.audience, challenge.nonce, proof.token
        );
        key.verify_strict(transcript.as_bytes(), &Signature::from_bytes(&bytes))
            .ok()?;
        let public = VerifiedAgent {
            uri: binding.uri.canonical(),
            issuer: claims.iss,
            capabilities: claims.capabilities,
            token_id: claims.jti,
            expires_at: claims.exp.to_rfc3339(),
        };
        Verified::new(Arc::clone(binding), public, claims.exp, now)
    }
}

// Each emitted token ID must also be usable in the configured revocation list.
fn valid_identifier(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.contains(char::is_control)
}

fn live_connection(ctx: Option<&IpcConnectionContext>) -> Option<&AgentConnection> {
    ctx.filter(|ctx| !ctx.is_revoked())?
        .identity::<AgentConnection>()
}

/// The sole write path for `metadata.verified_agent`. Preserve the original
/// payload and other metadata. A forwarding primitive cannot impersonate the
/// previous hop by copying its envelope. Skip the clone for ordinary messages.
#[must_use]
pub fn attributed_message<'a>(
    message: &'a EmergentMessage,
    ctx: Option<&IpcConnectionContext>,
) -> Cow<'a, EmergentMessage> {
    // The policy checked expiry when it accepted this publish. A subsequent
    // disconnect must not erase the attribution of already accepted work.
    let verified = ctx
        .and_then(IpcConnectionContext::identity::<AgentConnection>)
        .and_then(AgentConnection::principal);
    const FIELD: &str = "verified_agent";
    if verified.is_none()
        && message
            .metadata
            .as_ref()
            .and_then(|m| m.get(FIELD))
            .is_none()
    {
        return Cow::Borrowed(message);
    }
    let mut owned = message.clone();
    let mut fields = owned
        .metadata
        .take()
        .and_then(|v| match v {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default();
    fields.remove(FIELD);
    if let Some(agent) = verified {
        fields.insert(FIELD.to_owned(), json!(agent.public));
    }
    owned.metadata = (!fields.is_empty()).then_some(Value::Object(fields));
    Cow::Owned(owned)
}
