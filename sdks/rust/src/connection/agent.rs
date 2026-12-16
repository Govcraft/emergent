//! A connection-bound proof uses two direct broker requests. Neither request
//! is a publish, so neither the attestation nor its proof enters the fabric.

use crate::{ClientError, EmergentMessage, Result, types::PrimitiveName};
use acton_reactive::ipc::{IpcClient, IpcClientConfig, IpcEnvelope, IpcError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Identity the engine verified for the publishing connection.
///
/// This is a record of the engine's decision at publication time. Only trust
/// it on messages received from a trusted, identity-aware engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedAgent {
    /// Canonical `agent://` URI of the agent that proved possession of its key.
    pub uri: String,
    /// Trust root that issued the attestation.
    pub issuer: String,
    /// Attested capabilities. The topology determines IPC permissions.
    pub capabilities: Vec<String>,
    /// Attestation identifier (`jti`), safe to reference without the token.
    pub token_id: String,
    /// Attestation expiry as an RFC 3339 timestamp.
    pub expires_at: String,
}

fn valid_text(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains(char::is_control)
}

impl VerifiedAgent {
    fn from_metadata(metadata: &Value) -> Option<Self> {
        let value = metadata.get("verified_agent")?;
        value.as_object()?;
        let agent = Self::deserialize(value).ok()?;
        let (authority, subject) = agent.uri.strip_prefix("agent://")?.split_once('/')?;
        let fields = [
            authority,
            subject,
            agent.token_id.as_str(),
            agent.expires_at.as_str(),
        ];
        (authority == agent.issuer
            && fields.into_iter().all(valid_text)
            && !agent.capabilities.is_empty()
            && agent.capabilities.iter().all(|cap| valid_text(cap)))
        .then_some(agent)
    }
}

impl EmergentMessage {
    /// Read the publisher's identity from the engine's reserved metadata.
    ///
    /// Returns `None` if missing or malformed. This accessor does no
    /// cryptographic verification of locally constructed or imported data.
    #[must_use]
    pub fn verified_agent(&self) -> Option<VerifiedAgent> {
        VerifiedAgent::from_metadata(self.metadata.as_ref()?)
    }
}

fn malformed() -> ClientError {
    ClientError::ProtocolError("invalid agent authentication response".into())
}

async fn request(client: &IpcClient, kind: &str, fields: Value) -> Result<Value> {
    let envelope = IpcEnvelope::new_request("message_broker", kind, fields);
    let reply = client.request(envelope).await.map_err(|e| match e {
        IpcError::Timeout => ClientError::Timeout,
        _ => ClientError::IpcError("agent authentication request failed".into()),
    })?;
    // The peer could echo credentials in its error or in a malformed result.
    if !reply.success
        || reply.error.is_some()
        || reply.error_code.is_some()
        || reply
            .payload
            .as_ref()
            .is_some_and(|p| p.get("error").is_some())
    {
        return Err(ClientError::EngineError(
            "agent authentication refused".into(),
        ));
    }
    reply.payload.ok_or_else(malformed)
}

fn transcript(name: &str, audience: &str, token: &str, reply: &Value) -> Result<String> {
    let challenge = reply["challenge"].as_str().ok_or_else(malformed)?;
    if reply["name"] != name
        || reply["audience"] != audience
        || challenge.len() != 64
        || !challenge
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(malformed());
    }
    Ok(format!(
        "emergent-agent-v1\n{name}\n{audience}\n{challenge}\n{token}"
    ))
}

fn encode_signature(bytes: [u8; 64]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    bytes
        .into_iter()
        .flat_map(|byte| [HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 15)]])
        .map(char::from)
        .collect()
}

pub(super) async fn authenticate(
    client: &IpcClient,
    name: &str,
    audience: &str,
    token: &str,
    sign: impl FnOnce(&[u8]) -> [u8; 64],
) -> Result<VerifiedAgent> {
    if PrimitiveName::new(name).is_err() || !valid_text(audience) || !valid_text(token) {
        return Err(ClientError::ProtocolError(
            "invalid agent authentication inputs".into(),
        ));
    }

    // Include both writer admissions and replies in a single request budget.
    tokio::time::timeout(IpcClientConfig::default().default_timeout, async {
        let reply = request(
            client,
            "AgentChallenge",
            json!({"name": name, "audience": audience}),
        )
        .await?;
        let text = transcript(name, audience, token, &reply)?;
        let signature = encode_signature(sign(text.as_bytes()));
        let result = request(
            client,
            "AgentAuthenticate",
            json!({"token": token, "signature": signature}),
        )
        .await?;
        VerifiedAgent::from_metadata(&result).ok_or_else(malformed)
    })
    .await
    .map_err(|_| ClientError::Timeout)?
}
