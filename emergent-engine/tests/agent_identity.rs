//! Full IPC boundary tests with real PASETO tokens and a private engine.
use agent_uri_attestation::{AttestationClaims, Issuer, SigningKey};
use emergent_client::{EmergentHandler, EmergentMessage, EmergentSink, EmergentSource};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};
use tempfile::TempDir;
use tokio::{
    process::{Child, Command},
    time::{sleep, timeout},
};

const URI: &str = "agent://agents.example/assistant/chat/llm_chat_01h455vb4pex5vsknk084sn02q";
const AUDIENCE: &str = "emergent:tests";
const TOPIC: &str = "action.proposed";
const ROOT: &str = "agents.example";

struct Peer {
    key: SigningKey,
    token: String,
}

impl Peer {
    fn issue(issuer: &Issuer, ttl: Duration) -> anyhow::Result<Self> {
        Self::issue_for(issuer, URI, ttl)
    }

    fn issue_for(issuer: &Issuer, uri: &str, ttl: Duration) -> anyhow::Result<Self> {
        let key = SigningKey::generate();
        let claims = AttestationClaims::builder()
            .agent_uri(uri)
            .agent_key(&key.verifying_key())
            .add_capability("assistant/chat")
            .issuer(ROOT)
            .audience(AUDIENCE)
            .ttl(ttl)
            .build()?;
        Ok(Self {
            key,
            token: issuer.issue_claims(&claims)?,
        })
    }

    fn sign(&self, bytes: &[u8]) -> [u8; 64] {
        self.key.sign(bytes).to_bytes()
    }
}

struct Engine {
    child: Child,
    socket: PathBuf,
    dir: TempDir,
}

impl Engine {
    async fn start(issuer: &Issuer, extra: &str) -> anyhow::Result<Self> {
        let policy = format!(
            r#"
[agent_identity]
audience = "{AUDIENCE}"
trusted_roots = {{ "{ROOT}" = ["{}"] }}

[agent_identity.external.assistant]
uri = "{URI}"
capability = "assistant/chat/propose"
publishes = ["{TOPIC}"]
subscribes = ["{TOPIC}"]
{extra}
"#,
            issuer.verifying_key().to_base64(),
        );
        Self::launch("strict", &policy).await
    }

    async fn launch(mode: &str, policy: &str) -> anyhow::Result<Self> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("engine.sock");
        let config = dir.path().join("emergent.toml");
        let log = dir.path().join("engine.log");
        fs::write(
            &config,
            format!(
                r#"
[engine]
socket_path = "{}"
api_port = 0
enforce_declarations = "{mode}"
authenticate_connections = "strict"

[event_store]
json_log_dir = "{}"
sqlite_path = "{}"

{policy}
"#,
                socket.display(),
                dir.path().join("logs").display(),
                dir.path().join("events.db").display(),
            ),
        )?;
        let mut child = Command::new(env!("CARGO_BIN_EXE_emergent"))
            .args(["--log-stdout", "--config"])
            .arg(config)
            .stdout(fs::File::create(&log)?)
            .env("RUST_LOG", "emergent=info")
            .env("XDG_DATA_HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("XDG_CONFIG_DIRS", dir.path())
            .kill_on_drop(true)
            .spawn()?;
        timeout(Duration::from_secs(10), async {
            while !fs::read_to_string(&log)?.contains("Engine ready") {
                if let Some(status) = child.try_wait()? {
                    anyhow::bail!("engine exited during startup with {status}");
                }
                sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(Self { child, socket, dir })
    }

    async fn stop(mut self) -> anyhow::Result<TempDir> {
        let pid = self
            .child
            .id()
            .ok_or_else(|| anyhow::anyhow!("engine already stopped"))?;
        kill(Pid::from_raw(i32::try_from(pid)?), Signal::SIGTERM)?;
        let status = timeout(Duration::from_secs(8), self.child.wait()).await??;
        anyhow::ensure!(status.success(), "engine failed with {status}");
        Ok(self.dir)
    }
}

#[tokio::test]
async fn authenticated_agent_can_propose_but_cannot_certify_or_forge_provenance()
-> anyhow::Result<()> {
    let issuer = Issuer::generate(ROOT, Duration::from_secs(60));
    let peer = Peer::issue(&issuer, Duration::from_secs(60))?;
    let engine = Engine::start(&issuer, "").await?;
    let mut client = EmergentHandler::connect_to("assistant", &engine.socket).await?;
    let mut signature = [0; 64];
    let identity = client
        .authenticate_agent(AUDIENCE, &peer.token, |bytes| {
            signature = peer.sign(bytes);
            signature
        })
        .await?;
    assert_eq!(identity.uri, URI);
    assert_eq!(identity.issuer, ROOT);
    assert_eq!(identity.capabilities, ["assistant/chat"]);

    let mut input = client.subscribe([TOPIC]).await?;
    let proposal = EmergentMessage::new(TOPIC)
        .with_metadata(json!({"trace":3, "verified_agent":{"uri":"forged"}}))
        .with_payload(json!({"action":"draft", "verified_agent":"untrusted"}));
    client.publish_ack(proposal.clone()).await?;
    let received = timeout(Duration::from_secs(4), input.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("subscriber disconnected"))?;
    assert_eq!(received.id, proposal.id);
    assert_eq!(received.source.as_str(), "assistant");
    assert_eq!(received.payload, proposal.payload);
    assert_eq!(received.verified_agent().as_ref(), Some(&identity));
    assert_eq!(
        received.metadata.as_ref().and_then(|m| m.get("trace")),
        Some(&json!(3))
    );

    for msg in [
        EmergentMessage::new("authorization.granted"),
        EmergentMessage::new("system.request.topology"),
        EmergentMessage::new(TOPIC).with_source("another"),
        EmergentMessage::new(TOPIC).with_metadata("non-object"),
    ] {
        assert!(client.publish_ack(msg).await.is_err());
    }
    // A fresh socket gets a different challenge even for the same subject and token.
    let attacker = EmergentSource::connect_to("assistant", &engine.socket).await?;
    assert!(
        attacker
            .authenticate_agent(AUDIENCE, &peer.token, |_| signature)
            .await
            .is_err()
    );
    assert!(attacker.publish_ack(proposal.clone()).await.is_err());
    assert!(
        attacker
            .authenticate_agent(AUDIENCE, &peer.token, |b| peer.sign(b))
            .await
            .is_err()
    );
    let anonymous = EmergentSource::connect_to("assistant", &engine.socket).await?;
    assert!(anonymous.publish_ack(proposal.clone()).await.is_err());
    assert!(
        anonymous
            .publish_ack(EmergentMessage::new("system.request.topology"))
            .await
            .is_err()
    );
    let cli = EmergentSource::connect_to("inspector", &engine.socket).await?;
    cli.publish_ack(
        EmergentMessage::new("system.request.topology").with_metadata(json!({
            "verified_agent":identity, "trace":"keep"
        })),
    )
    .await?;
    for forbidden in ["*", "action.*", "mail.received"] {
        let mut sink = EmergentSink::connect_to("assistant", &engine.socket).await?;
        sink.authenticate_agent(AUDIENCE, &peer.token, |b| peer.sign(b))
            .await?;
        assert!(sink.subscribe([forbidden]).await.is_err());
    }

    let dir = engine.stop().await?;
    let db = Connection::open(dir.path().join("events.db"))?;
    let (topic, metadata): (String, String) = db.query_row(
        "SELECT message_type, metadata_json FROM events WHERE id = ?",
        [proposal.id.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(topic, TOPIC);
    let stored = serde_json::from_str::<Value>(&metadata)?;
    assert_eq!(Some(&stored), received.metadata.as_ref());
    let count: u64 = db.query_row(
        "SELECT COUNT(*) FROM events WHERE message_type NOT LIKE 'system.%'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 1);
    let ordinary: String = db.query_row(
        "SELECT metadata_json FROM events WHERE source = 'inspector'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&ordinary)?,
        json!({"trace":"keep"})
    );
    let mut logs = fs::read_to_string(dir.path().join("engine.log"))?;
    let mut logged = Vec::new();
    let proposal_id = proposal.id.to_string();
    for file in fs::read_dir(dir.path().join("logs"))? {
        let contents = fs::read_to_string(file?.path())?;
        for line in contents.lines() {
            let event = serde_json::from_str::<Value>(line)?;
            if event["message"]["id"] == proposal_id {
                logged.push(event["message"]["metadata"].clone());
            }
        }
        logs.push_str(&contents);
    }
    assert_eq!(logged, [stored]);
    for secret in [&peer.token, &hex::encode(signature)] {
        assert!(!logs.contains(secret));
        assert!(!metadata.contains(secret));
    }
    Ok(())
}

#[tokio::test]
async fn each_hop_has_its_own_publisher_even_when_the_metadata_is_copied() -> anyhow::Result<()> {
    const REVIEWER: &str =
        "agent://agents.example/assistant/chat/llm_chat_01h455vb4pex5vsknk084sn02r";
    const REVIEWED: &str = "action.reviewed";
    let ttl = Duration::from_secs(60);
    let issuer = Issuer::generate(ROOT, ttl);
    let engine = Engine::start(
        &issuer,
        &format!(
            r#"
[agent_identity.external.reviewer]
uri = "{REVIEWER}"
capability = "assistant/chat/review"
publishes = ["{REVIEWED}"]
subscribes = ["{TOPIC}", "{REVIEWED}"]
"#,
        ),
    )
    .await?;
    let author = Peer::issue(&issuer, ttl)?;
    let reviewer = Peer::issue_for(&issuer, REVIEWER, ttl)?;
    let source = EmergentSource::connect_to("assistant", &engine.socket).await?;
    let first = source
        .authenticate_agent(AUDIENCE, &author.token, |b| author.sign(b))
        .await?;
    let mut handler = EmergentHandler::connect_to("reviewer", &engine.socket).await?;
    let second = handler
        .authenticate_agent(AUDIENCE, &reviewer.token, |b| reviewer.sign(b))
        .await?;
    assert_ne!(first.uri, second.uri);
    let mut stream = handler.subscribe([TOPIC, REVIEWED]).await?;
    source.publish_ack(EmergentMessage::new(TOPIC)).await?;
    let proposal = timeout(Duration::from_secs(3), stream.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing proposal"))?;
    assert_eq!(proposal.verified_agent(), Some(first));
    let review = EmergentMessage::new(REVIEWED)
        .with_causation_from_message(&proposal.id)
        .with_metadata(proposal.metadata);
    handler.publish_ack(review.clone()).await?;
    let delivered = timeout(Duration::from_secs(3), stream.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing review"))?;
    assert_eq!(delivered.verified_agent(), Some(second));
    assert_eq!(delivered.source.as_str(), "reviewer");
    assert_eq!(delivered.causation_id, review.causation_id);
    engine.stop().await?;
    Ok(())
}

#[tokio::test]
async fn ordinary_topologies_keep_working_and_strip_forged_claims() -> anyhow::Result<()> {
    let engine = Engine::launch("off", "").await?;
    let mut client = EmergentHandler::connect_to("ordinary", &engine.socket).await?;
    let mut stream = client.subscribe([TOPIC]).await?;
    let message =
        EmergentMessage::new(TOPIC).with_metadata(json!({"verified_agent":{"uri":URI},"trace":7}));
    client.publish_ack(message).await?;
    let delivered = timeout(Duration::from_secs(3), stream.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing ordinary event"))?;
    assert_eq!(delivered.metadata, Some(json!({"trace":7})));
    let dir = engine.stop().await?;
    let db = Connection::open(dir.path().join("events.db"))?;
    let metadata: String = db.query_row(
        "SELECT metadata_json FROM events WHERE source = 'ordinary'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&metadata)?,
        json!({"trace":7})
    );
    Ok(())
}

// The child runs this same test function as an actual engine-managed source.
// Its fixture holds only short-lived, randomly generated credentials.
#[tokio::test]
async fn managed_proof_requires_both_child_identity_and_key() -> anyhow::Result<()> {
    const FIXTURE: &str = "EMERGENT_TEST_AGENT_FIXTURE";
    if let Some(path) = std::env::var_os(FIXTURE) {
        let path = PathBuf::from(path);
        let key = SigningKey::from_bytes(
            &fs::read(path.join("key"))?
                .try_into()
                .map_err(|_| anyhow::anyhow!("bad test key"))?,
        )?;
        let token = fs::read_to_string(path.join("token"))?;
        let source = EmergentSource::connect("worker").await?;
        assert!(
            source
                .publish_ack(EmergentMessage::new(TOPIC))
                .await
                .is_err()
        );
        source
            .authenticate_agent(AUDIENCE, &token, |bytes| key.sign(bytes).to_bytes())
            .await?;
        assert!(
            source
                .publish_ack(EmergentMessage::new("authorization.granted"))
                .await
                .is_err()
        );
        source.publish_ack(EmergentMessage::new(TOPIC)).await?;
        fs::write(path.join("done"), "ok")?;
        return Ok(());
    }
    let issuer = Issuer::generate(ROOT, Duration::from_secs(60));
    let peer = Peer::issue(&issuer, Duration::from_secs(60))?;
    let fixture = tempfile::tempdir()?;
    fs::write(fixture.path().join("key"), peer.key.to_bytes())?;
    fs::write(fixture.path().join("token"), &peer.token)?;
    let engine = Engine::start(
        &issuer,
        &format!(
            r#"
[agent_identity.primitives.worker]
uri = "{URI}"
capability = "assistant/chat/propose"

[[sources]]
name = "worker"
path = "{}"
args = ["--exact", "managed_proof_requires_both_child_identity_and_key", "--nocapture"]
publishes = ["{TOPIC}"]
env = {{ {FIXTURE} = "{}" }}
"#,
            std::env::current_exe()?.display(),
            fixture.path().display()
        ),
    )
    .await?;
    let outsider = EmergentSource::connect_to("worker", &engine.socket).await?;
    assert!(
        outsider
            .authenticate_agent(AUDIENCE, &peer.token, |m| peer.sign(m))
            .await
            .is_err()
    );
    timeout(Duration::from_secs(8), async {
        while !fixture.path().join("done").exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let dir = engine.stop().await?;
    let db = Connection::open(dir.path().join("events.db"))?;
    let rows: u64 = db.query_row(
        "SELECT COUNT(*) FROM events WHERE source='worker'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(rows, 1);
    let (topic, uri): (String, String) = db.query_row(
        "SELECT message_type, json_extract(metadata_json,'$.verified_agent.uri')
         FROM events WHERE source='worker'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(topic, TOPIC);
    assert_eq!(uri, URI);
    Ok(())
}

#[tokio::test]
async fn expiry_blocks_both_publish_and_delivery_on_open_subscriptions() -> anyhow::Result<()> {
    let issuer = Issuer::generate(ROOT, Duration::from_secs(60));
    let engine = Engine::start(&issuer, "").await?;
    let mut short = EmergentHandler::connect_to("assistant", &engine.socket).await?;
    let peer = Peer::issue(&issuer, Duration::from_secs(2))?;
    let id = short
        .authenticate_agent(AUDIENCE, &peer.token, |m| peer.sign(m))
        .await?;
    let mut stream = short.subscribe([TOPIC]).await?;
    short.publish_ack(EmergentMessage::new(TOPIC)).await?;
    assert!(
        timeout(Duration::from_secs(2), stream.next())
            .await?
            .is_some()
    );
    let expiry = chrono::DateTime::parse_from_rfc3339(&id.expires_at)?.to_utc();
    sleep((expiry - chrono::Utc::now()).to_std().unwrap_or_default() + Duration::from_millis(30))
        .await;
    assert!(
        short
            .publish_ack(EmergentMessage::new(TOPIC))
            .await
            .is_err()
    );
    let fresh = Peer::issue(&issuer, Duration::from_secs(60))?;
    let source = EmergentSource::connect_to("assistant", &engine.socket).await?;
    source
        .authenticate_agent(AUDIENCE, &fresh.token, |m| fresh.sign(m))
        .await?;
    source.publish_ack(EmergentMessage::new(TOPIC)).await?;
    assert!(
        timeout(Duration::from_millis(250), stream.next())
            .await
            .is_err()
    );
    engine.stop().await?;
    Ok(())
}
