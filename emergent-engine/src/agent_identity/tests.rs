use super::*;
use crate::config::{EmergentConfig, IssueCode, PathCheck};
use crate::ipc_identity::{ConnectionIdentity, unmanaged_from};
use acton_reactive::ipc::{IpcEnvelope, IpcOperation};
use agent_uri_attestation::{AttestationClaims, Issuer, SigningKey};
use std::time::Duration;

const URI: &str = "agent://agents.example/assistant/chat/llm_chat_01h455vb4pex5vsknk084sn02q";
const AUD: &str = "emergent:development";
const ISSUER: &str = "agents.example";

struct Fixture {
    issuer: Issuer,
    key: SigningKey,
    claims: AttestationClaims,
}

impl Fixture {
    fn new() -> anyhow::Result<Self> {
        let issuer = Issuer::generate(ISSUER, Duration::from_secs(300));
        let key = SigningKey::generate();
        let claims = AttestationClaims::builder()
            .issuer(ISSUER)
            .agent_uri(URI)
            .agent_key(&key.verifying_key())
            .add_capability("assistant/chat/propose")
            .audience(AUD)
            .build()?;
        Ok(Self {
            issuer,
            key,
            claims,
        })
    }

    fn config(&self, extra: &str) -> String {
        format!(
            r#"
[engine]
enforce_declarations = "strict"
[[sources]]
name = "worker"
path = "/bin/true"
publishes = ["action.proposed"]
[agent_identity]
audience = "{AUD}"
trusted_roots = {{ "{ISSUER}" = ["{}", "{}"] }}
{extra}
[agent_identity.primitives.worker]
uri = "{URI}"
capability = "assistant/chat/propose"
[agent_identity.external.session]
uri = "{URI}"
capability = "assistant/chat/propose"
publishes = ["action.proposed"]
subscribes = ["decision.ready"]
"#,
            self.issuer.verifying_key().to_base64(),
            hex::encode(SigningKey::generate().verifying_key().to_bytes())
        )
    }

    fn policy(&self, extra: &str) -> anyhow::Result<Arc<AgentPolicy>> {
        let config: EmergentConfig = toml::from_str(&self.config(extra))?;
        config
            .agent_policy()
            .map_err(|e| e.into_error())?
            .ok_or_else(|| anyhow::anyhow!("missing policy"))
    }

    fn proof(
        &self,
        challenge: &Challenge,
        claims: &AttestationClaims,
    ) -> anyhow::Result<AgentAuthenticate> {
        let token = self.issuer.issue_claims(claims)?;
        let transcript = format!(
            "emergent-agent-v1\n{}\n{AUD}\n{}\n{token}",
            challenge.binding.name, challenge.nonce
        );
        let signature = hex::encode(self.key.sign(transcript.as_bytes()).to_bytes());
        Ok(AgentAuthenticate { token, signature })
    }
}

#[test]
fn preflight_rejects_confused_or_ambiguous_bindings() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    let valid = f.config("");
    let parsed: EmergentConfig = toml::from_str(&valid)?;
    assert!(parsed.issues(PathCheck::Skip).is_empty());
    for (from, to, field) in [
        ("\"strict\"", "\"warn\"", "agent_identity"),
        (
            "primitives.worker",
            "primitives.missing",
            "agent_identity.primitives.missing",
        ),
        (
            "external.session",
            "external.worker",
            "agent_identity.external.worker",
        ),
        (
            "external.session",
            "external.Bad",
            "agent_identity.external.Bad",
        ),
        (
            "decision.ready",
            "decision.*",
            "agent_identity.external.session.subscribes[0]",
        ),
        (
            "action.proposed",
            "system.shutdown",
            "agent_identity.external.session.publishes[0]",
        ),
        (
            "assistant/chat/propose",
            "assistant",
            "agent_identity.primitives.worker.capability",
        ),
        (
            URI,
            "agent://invalid",
            "agent_identity.primitives.worker.uri",
        ),
        (AUD, "", "agent_identity.audience"),
    ] {
        let cfg: EmergentConfig = toml::from_str(&valid.replace(from, to))?;
        assert!(
            cfg.issues(PathCheck::Skip)
                .iter()
                .any(|issue| issue.code == IssueCode::InvalidAgentIdentity
                    && issue.path.as_deref() == Some(field)),
            "{field}"
        );
    }
    let invalid_key = valid.replace(&f.issuer.verifying_key().to_base64(), "wrong");
    let config: EmergentConfig = toml::from_str(&invalid_key)?;
    assert!(config.agent_policy().is_err());
    let weak_key = valid.replace(&f.issuer.verifying_key().to_base64(), &"00".repeat(32));
    assert!(
        toml::from_str::<EmergentConfig>(&weak_key)?
            .agent_policy()
            .is_err()
    );
    assert!(toml::from_str::<EmergentConfig>(&f.config("private_key = 'forbidden'")).is_err());
    Ok(())
}

fn connection(policy: &AgentPolicy) -> AgentConnection {
    AgentConnection::new(unmanaged_from(Some(10), 1000), policy)
}

#[test]
fn session_binds_the_os_peer_and_cannot_switch_to_a_new_principal() -> anyhow::Result<()> {
    let policy = Fixture::new()?.policy("")?;
    let managed = AgentConnection::new(
        ConnectionIdentity::Primitive {
            name: "worker".into(),
        },
        &policy,
    );
    let replay = IpcEnvelope::new_request(
        "message_broker",
        "EventReplay",
        json!({"topics":["action.proposed"]}),
    );
    assert!(managed.authorize(&IpcOperation::Request(&replay)).is_err());
    let local = policy.bindings["worker"].clone();
    let outside = policy.bindings["session"].clone();
    let publish = IpcEnvelope::new(
        "message_broker",
        "EmergentMessage",
        json!({"inner":{"source":"worker","message_type":"action.proposed"}}),
    );
    assert!(managed.authorize(&IpcOperation::Request(&publish)).is_err());
    assert!(
        managed
            .authorize(&IpcOperation::Subscribe(&["system.shutdown".into()]))
            .is_err()
    );
    assert!(managed.start(outside.clone()).is_none());
    assert!(managed.start(local.clone()).is_some());
    assert!(managed.take_challenge().is_some());
    assert!(managed.take_challenge().is_none());
    assert!(managed.start(local.clone()).is_none());
    assert!(managed.authorize(&IpcOperation::Request(&publish)).is_err());
    let peer = connection(&policy);
    assert!(peer.start(local).is_none());
    assert!(peer.authorize(&IpcOperation::Discover)?.is_none());
    assert!(
        peer.authorize(&IpcOperation::Subscribe(&["system.shutdown".into()]))?
            .is_some()
    );
    assert!(peer.start(outside).is_none());
    Ok(())
}

#[test]
fn an_agent_proof_can_only_unlock_replay_for_a_managed_peer() -> anyhow::Result<()> {
    let fixture = Fixture::new()?;
    let policy = fixture.policy("")?;
    let managed = AgentConnection::new(
        ConnectionIdentity::Primitive {
            name: "worker".into(),
        },
        &policy,
    );
    let replay = IpcEnvelope::new_request(
        "message_broker",
        "EventReplay",
        json!({"topics":["action.proposed"]}),
    );
    for (peer, name) in [(managed, "worker"), (connection(&policy), "session")] {
        let challenge = peer
            .start(policy.bindings[name].clone())
            .ok_or_else(|| anyhow::anyhow!("missing challenge"))?;
        let proof = fixture.proof(challenge, &fixture.claims)?;
        let verified = policy
            .verify(challenge, &proof, Utc::now())
            .ok_or_else(|| anyhow::anyhow!("expected a verified session"))?;
        assert!(peer.establish(verified));
        let identity = peer.authorize(&IpcOperation::Request(&replay));
        if name == "worker" {
            assert_eq!(
                identity?.and_then(ConnectionIdentity::primitive_name),
                Some("worker")
            );
        } else {
            assert!(identity.is_err());
        }
    }
    Ok(())
}

#[test]
fn credentials_require_a_private_request_and_a_fresh_unused_challenge() -> anyhow::Result<()> {
    let policy = Fixture::new()?.policy("")?;
    let peer = connection(&policy);
    let mut challenge = IpcEnvelope::new_request(
        "message_broker",
        "AgentChallenge",
        json!({"name":"session", "audience":AUD}),
    );
    let mut proof = IpcEnvelope::new_request(
        "message_broker",
        "AgentAuthenticate",
        json!({"token":"token","signature":"ab".repeat(64)}),
    );
    let allowed = |frame: &IpcEnvelope| peer.authorize(&IpcOperation::Request(frame)).is_ok();
    assert!(allowed(&challenge));
    assert!(!allowed(&proof));
    challenge.expects_reply = false;
    assert!(!allowed(&challenge));
    challenge.expects_reply = true;
    challenge.expects_stream = true;
    assert!(!allowed(&challenge));
    let binding = policy.bindings["session"].clone();
    assert!(peer.start(binding.clone()).is_some());
    assert!(allowed(&proof));
    proof.payload["token"] = json!("x".repeat(MAX_TOKEN_LENGTH + 1));
    assert!(!allowed(&proof));
    proof.payload["token"] = json!("token");
    assert!(peer.take_challenge().is_some());
    assert!(!allowed(&proof));
    let expired = connection(&policy);
    let issued = std::time::Instant::now() - Duration::from_secs(31);
    assert!(expired.start_at(binding, issued).is_some());
    assert!(expired.authorize(&IpcOperation::Request(&proof)).is_err());
    assert!(expired.take_challenge().is_none());
    Ok(())
}

#[test]
fn only_the_bound_holder_of_an_in_scope_unexpired_token_can_authenticate() -> anyhow::Result<()> {
    let f = Fixture::new()?;
    let policy = f.policy("")?;
    let peer = connection(&policy);
    let challenge = peer
        .start(policy.bindings["session"].clone())
        .ok_or_else(|| anyhow::anyhow!("missing challenge"))?;
    let now = Utc::now();
    let good = f.proof(challenge, &f.claims)?;
    assert!(
        policy.verify(challenge, &good, now).is_some(),
        "rotation must retain the first trusted key"
    );
    let bad = |claims: &AttestationClaims| -> anyhow::Result<bool> {
        Ok(policy
            .verify(challenge, &f.proof(challenge, claims)?, now)
            .is_none())
    };
    for aud in [None, Some("another-engine".into())] {
        assert!(bad(&AttestationClaims {
            aud,
            ..f.claims.clone()
        })?);
    }
    for id in ["", "  ", " token", "one\ntwo"] {
        assert!(bad(&AttestationClaims {
            jti: id.to_owned(),
            ..f.claims.clone()
        })?);
    }
    assert!(bad(&AttestationClaims {
        capabilities: vec!["assistant/chat/read".into()],
        ..f.claims.clone()
    })?);
    assert!(bad(&AttestationClaims {
        agent_uri: URI.replace("02q", "02r"),
        ..f.claims.clone()
    })?);
    assert!(bad(&AttestationClaims {
        agent_key: SigningKey::generate().verifying_key().to_base64(),
        ..f.claims.clone()
    })?);
    assert!(
        policy
            .verify(
                challenge,
                &good,
                f.claims.iat - chrono::Duration::seconds(1)
            )
            .is_none()
    );
    assert!(policy.verify(challenge, &good, f.claims.exp).is_none());
    assert!(
        Fixture::new()?
            .policy("")?
            .verify(challenge, &good, now)
            .is_none()
    );
    for revoked in [
        format!("revoked_tokens = [\"{}\"]", f.claims.jti),
        format!(
            "revoked_keys = [\"{}\"]",
            f.issuer.verifying_key().to_base64()
        ),
        format!("revoked_keys = [\"{}\"]", f.key.verifying_key().to_base64()),
    ] {
        assert!(f.policy(&revoked)?.verify(challenge, &good, now).is_none());
    }
    for malformed in ["", "bad", &"0".repeat(128), &"gg".repeat(64)] {
        let proof = AgentAuthenticate {
            token: good.token.clone(),
            signature: malformed.to_owned(),
        };
        assert!(policy.verify(challenge, &proof, now).is_none());
    }
    assert!(!format!("{good:?}").contains(&good.token));
    let another = connection(&policy);
    let other = another
        .start(policy.bindings["session"].clone())
        .ok_or_else(|| anyhow::anyhow!("missing second challenge"))?;
    assert_ne!(other.nonce, challenge.nonce);
    assert!(policy.verify(other, &good, now).is_none());
    Ok(())
}

#[test]
fn forwarded_metadata_cannot_inherit_a_verified_identity() {
    let fake = EmergentMessage::new("action.proposed").with_metadata(json!({
        "verified_agent":{"uri":URI},"stream_id":"original"
    }));
    let sanitized = attributed_message(&fake, None);
    assert_eq!(sanitized.metadata, Some(json!({"stream_id":"original"})));
    let plain = EmergentMessage::new("test.input").with_metadata("plain");
    assert!(matches!(attributed_message(&plain, None), Cow::Borrowed(_)));
}
