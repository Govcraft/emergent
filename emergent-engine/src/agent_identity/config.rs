//! Compile trust material and exact topology bindings before opening the listener.

use crate::config::{ConfigIssue, EmergentConfig, IssueCode};
use crate::declarations::EnforcementMode;
use agent_uri::{AgentUri, CapabilityPath, TrustRoot};
use agent_uri_attestation::{Denylist, Verifier, VerifyingKey};
use emergent_client::types::{MessageType, PrimitiveName};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// Optional `[agent_identity]` section. Public verification material only.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentIdentityConfig {
    audience: String,
    trusted_roots: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    revoked_tokens: Vec<String>,
    #[serde(default)]
    revoked_keys: Vec<String>,
    #[serde(default)]
    primitives: BTreeMap<String, Subject>,
    #[serde(default)]
    external: BTreeMap<String, External>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Subject {
    uri: String,
    capability: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct External {
    uri: String,
    capability: String,
    #[serde(default)]
    publishes: Vec<String>,
    #[serde(default)]
    subscribes: Vec<String>,
}

/// Verified agents never acquire permission from the URI alone. A managed
/// process is still checked against its existing primitive declarations.
pub(super) struct Grants {
    pub publishes: HashSet<String>,
    pub subscribes: HashSet<String>,
}

pub(super) struct Binding {
    pub name: PrimitiveName,
    pub uri: AgentUri,
    pub capability: CapabilityPath,
    pub external: Option<Grants>,
}

/// Immutable trust configuration shared by the IPC policy and broker.
pub struct AgentPolicy {
    pub(super) audience: String,
    pub(super) verifier: Verifier,
    pub(super) revoked_keys: Denylist,
    pub(super) bindings: HashMap<String, Arc<Binding>>,
}

fn issue(path: &str, message: &str) -> ConfigIssue {
    let key = format!("agent_identity{path}");
    ConfigIssue::new(IssueCode::InvalidAgentIdentity, format!("{key} {message}")).at(key)
}

fn public_key(value: &str, path: &str) -> Result<VerifyingKey, ConfigIssue> {
    // The CLI prints hex. The attestation wire format uses standard base64.
    let invalid = || issue(path, "must be an Ed25519 public key in hex or base64");
    let key = if value.len() == 64 {
        let mut bytes = [0_u8; 32];
        hex::decode_to_slice(value, &mut bytes).map_err(|_| invalid())?;
        VerifyingKey::from_bytes(&bytes)
    } else {
        VerifyingKey::from_base64(value)
    }
    .map_err(|_| invalid())?;
    // Do not trust a low-order root even if it has the right number of bytes.
    if !ed25519_dalek::VerifyingKey::from_bytes(&key.to_bytes()).is_ok_and(|k| !k.is_weak()) {
        return Err(issue(path, "must be a strong Ed25519 public key"));
    }
    Ok(key)
}

fn exact_topics(topics: &[String], path: &str) -> Result<HashSet<String>, ConfigIssue> {
    let mut allowed = HashSet::new();
    for (index, topic) in topics.iter().enumerate() {
        if topic.starts_with("system.") || MessageType::new(topic).is_err() {
            return Err(issue(
                &format!("{path}[{index}]"),
                "must be an exact application topic",
            ));
        }
        allowed.insert(topic.clone());
    }
    Ok(allowed)
}

impl AgentIdentityConfig {
    fn verifier(&self) -> Result<(Verifier, Denylist), ConfigIssue> {
        let mut revoked = Denylist::new();
        for (i, key) in self.revoked_keys.iter().enumerate() {
            revoked.insert_key(&public_key(key, &format!(".revoked_keys[{i}]"))?);
        }
        // The verifier consults revoked signing roots. Retain the key list
        // separately so the agent proving possession can also be revoked.
        let revoked_keys = revoked.clone();
        for (i, id) in self.revoked_tokens.iter().enumerate() {
            if !super::valid_identifier(id) {
                return Err(issue(
                    &format!(".revoked_tokens[{i}]"),
                    "must be a token ID",
                ));
            }
            revoked.insert_token(id.clone());
        }
        let mut verifier = Verifier::with_leeway(Duration::ZERO).with_revocation(revoked);
        for (domain, keys) in &self.trusted_roots {
            let path = format!(".trusted_roots.{domain}");
            if !TrustRoot::parse(domain).is_ok_and(|root| root.as_str() == domain)
                || keys.is_empty()
            {
                return Err(issue(
                    &path,
                    "requires a canonical trust root and at least one key",
                ));
            }
            for (i, key) in keys.iter().enumerate() {
                verifier.add_trusted_key(domain, public_key(key, &format!("{path}[{i}]"))?);
            }
        }
        Ok((verifier, revoked_keys))
    }

    fn binding(
        &self,
        path: &str,
        name: &str,
        uri: &str,
        capability: &str,
    ) -> Result<Binding, ConfigIssue> {
        let name =
            PrimitiveName::new(name).map_err(|_| issue(path, "requires a valid primitive name"))?;
        if name.is_default() || name.as_str() == "emergent-engine" {
            return Err(issue(path, "uses a reserved name"));
        }
        let parsed = AgentUri::parse(uri)
            .map_err(|_| issue(&format!("{path}.uri"), "is an invalid Agent URI"))?;
        if parsed.canonical() != uri {
            return Err(issue(
                &format!("{path}.uri"),
                "must be canonical, without query or fragment",
            ));
        }
        if !self
            .trusted_roots
            .contains_key(parsed.trust_root().as_str())
        {
            return Err(issue(
                &format!("{path}.uri"),
                "has no configured trust root",
            ));
        }
        let required = CapabilityPath::parse(capability)
            .map_err(|_| issue(&format!("{path}.capability"), "is an invalid capability"))?;
        if !required.starts_with(parsed.capability_path()) {
            return Err(issue(
                &format!("{path}.capability"),
                "must be within the URI's capability path",
            ));
        }
        Ok(Binding {
            name,
            uri: parsed,
            capability: required,
            external: None,
        })
    }

    fn compile(&self, config: &EmergentConfig) -> Result<AgentPolicy, ConfigIssue> {
        if config.engine.enforce_declarations != EnforcementMode::Strict {
            return Err(issue(
                "",
                "requires engine.enforce_declarations = \"strict\" so an unauthenticated peer cannot bypass topic restrictions",
            ));
        }
        if !super::valid_identifier(&self.audience)
            || self.audience.len() > agent_uri_attestation::MAX_TOKEN_LENGTH
        {
            return Err(issue(
                ".audience",
                "requires a nonempty audience that fits in a token, without surrounding whitespace or control characters",
            ));
        }
        let (verifier, revoked_keys) = self.verifier()?;
        let managed: HashSet<_> = config
            .sources
            .iter()
            .map(|p| &p.name)
            .chain(config.handlers.iter().map(|p| &p.name))
            .chain(config.sinks.iter().map(|p| &p.name))
            .collect();
        let mut bindings = HashMap::new();
        for (name, subject) in &self.primitives {
            let path = format!(".primitives.{name}");
            if !managed.contains(name) {
                return Err(issue(&path, "must name a configured primitive"));
            }
            let binding = self.binding(&path, name, &subject.uri, &subject.capability)?;
            bindings.insert(name.clone(), Arc::new(binding));
        }
        for (name, subject) in &self.external {
            let path = format!(".external.{name}");
            if managed.contains(name) {
                return Err(issue(&path, "collides with a configured primitive"));
            }
            let mut binding = self.binding(&path, name, &subject.uri, &subject.capability)?;
            binding.external = Some(Grants {
                publishes: exact_topics(&subject.publishes, &format!("{path}.publishes"))?,
                subscribes: exact_topics(&subject.subscribes, &format!("{path}.subscribes"))?,
            });
            bindings.insert(name.clone(), Arc::new(binding));
        }
        if bindings.is_empty() {
            return Err(issue(
                "",
                "must bind at least one primitive or external agent",
            ));
        }
        Ok(AgentPolicy {
            audience: self.audience.clone(),
            verifier,
            revoked_keys,
            bindings,
        })
    }
}

impl EmergentConfig {
    /// Prepare the optional verifier from the same inputs used by preflight.
    ///
    /// # Errors
    ///
    /// Returns the first invalid trust, identity or topic setting.
    pub fn agent_policy(&self) -> Result<Option<Arc<AgentPolicy>>, ConfigIssue> {
        self.agent_identity
            .as_ref()
            .map(|cfg| cfg.compile(self).map(Arc::new))
            .transpose()
    }
}
