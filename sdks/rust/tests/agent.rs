//! Exercise the challenge exchange over a private socket using real Acton frames.

use acton_reactive::ipc::transport::{UnixListener, UnixStream};
use acton_reactive::ipc::{
    IpcEnvelope, IpcResponse,
    protocol::{MSG_TYPE_REQUEST, read_frame, write_response},
};
use emergent_client::{ClientError, EmergentMessage, EmergentSink, EmergentSource, VerifiedAgent};
use serde_json::{Value, json};
use std::time::Duration;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const TOKEN: &str = "v4.public.test-attestation";
const CHALLENGE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn identity() -> Value {
    json!({"verified_agent": {
        "uri": "agent://acme.com/review/reviewer_01h455vb4pex5vsknk084sn02q",
        "issuer": "acme.com",
        "token_id": "01h455vb4pex5vsknk084sn02q",
        "capabilities": ["review"],
        "expires_at": "2030-01-01T12:00:00Z"
    }})
}

fn challenge() -> Value {
    json!({"name": "reviewer", "audience": "work", "challenge": CHALLENGE})
}

async fn read(socket: &mut UnixStream, kind: &str) -> TestResult<IpcEnvelope> {
    let (frame, format, bytes) = read_frame(socket, 16_384).await?;
    assert_eq!(frame, MSG_TYPE_REQUEST);
    let request: IpcEnvelope = format.deserialize(&bytes)?;
    assert_eq!(request.target, "message_broker");
    assert_eq!(request.message_type, kind);
    assert!(request.expects_reply);
    Ok(request)
}

async fn attempt(
    first: Value,
    second: Option<IpcResponse>,
) -> TestResult<emergent_client::Result<VerifiedAgent>> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("agent.sock");
    let listener = UnixListener::bind(&path)?;
    let should_sign = second.is_some();
    let serve = async {
        // connect_to probes the Unix socket before opening its IPC connection.
        drop(listener.accept().await?);
        let (mut socket, _) = listener.accept().await?;
        let request = read(&mut socket, "AgentChallenge").await?;
        assert_eq!(
            request.payload,
            json!({"name": "reviewer", "audience": "work"})
        );
        let response = IpcResponse::success(request.correlation_id, Some(first));
        write_response(&mut socket, &response).await?;
        if let Some(mut response) = second {
            let proof = read(&mut socket, "AgentAuthenticate").await?;
            assert_eq!(
                proof.payload,
                json!({"token": TOKEN, "signature": "03af".repeat(32)})
            );
            response.correlation_id = proof.correlation_id;
            write_response(&mut socket, &response).await?;
        }
        TestResult::Ok(())
    };
    let run = async {
        let source = EmergentSource::connect_to("reviewer", &path).await?;
        source
            .authenticate_agent("work", TOKEN, |text| {
                assert!(should_sign, "untrusted challenge reached the signer");
                assert_eq!(
                    text,
                    format!("emergent-agent-v1\nreviewer\nwork\n{CHALLENGE}\n{TOKEN}").as_bytes()
                );
                std::array::from_fn(|i| [0x03, 0xaf][i % 2])
            })
            .await
    };
    let (served, result) =
        tokio::time::timeout(Duration::from_secs(4), async { tokio::join!(serve, run) }).await?;
    served?;
    Ok(result)
}

#[tokio::test]
async fn signs_only_the_bound_transcript_and_reads_the_same_identity_on_messages() -> TestResult {
    let agent = attempt(
        challenge(),
        Some(IpcResponse::success("", Some(identity()))),
    )
    .await??;
    assert_eq!(agent.issuer, "acme.com");
    let event = EmergentMessage::new("review.ready");
    assert_eq!(
        event.clone().with_payload(identity()).verified_agent(),
        None
    );
    assert_eq!(
        event
            .clone()
            .with_metadata(json!({"verified_agent":{}}))
            .verified_agent(),
        None
    );
    assert_eq!(
        event.with_metadata(identity()).verified_agent(),
        Some(agent)
    );
    Ok(())
}

#[tokio::test]
async fn rejects_invalid_inputs_locally() -> TestResult {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("agent.sock");
    let _listener = UnixListener::bind(&path)?;
    let sink = EmergentSink::connect_to("reviewer", &path).await?;
    for (audience, token) in [
        (" ", TOKEN),
        ("work\nother", TOKEN),
        ("work", ""),
        ("work", "token\0"),
    ] {
        let proof = sink.authenticate_agent(audience, token, |_| [0; 64]);
        let result = tokio::time::timeout(Duration::from_secs(2), proof).await?;
        assert!(matches!(result, Err(ClientError::ProtocolError(_))));
    }
    Ok(())
}

#[tokio::test]
async fn refuses_to_sign_wrong_echoes_and_malformed_challenges() -> TestResult {
    for (key, bad) in [
        ("audience", "other"),
        ("name", "intruder"),
        ("challenge", "abcd"),
        ("challenge", &"A".repeat(64)),
        ("challenge", &"g".repeat(64)),
        ("error", "denied"),
    ] {
        let mut first = challenge();
        first[key] = json!(bad);
        assert!(attempt(first, None).await?.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn peer_errors_and_malformed_identities_do_not_echo_credentials() -> TestResult {
    let mut bad_issuer = identity();
    bad_issuer["verified_agent"]["issuer"] = json!("other.com");
    let mut no_capabilities = identity();
    no_capabilities["verified_agent"]["capabilities"] = json!([]);
    for response in [
        IpcResponse::error_with_message("", "DENIED", TOKEN),
        IpcResponse::success("", Some(json!({"error": TOKEN}))),
        IpcResponse::success("", Some(json!({"verified_agent": TOKEN}))),
        IpcResponse::success("", Some(bad_issuer)),
        IpcResponse::success("", Some(no_capabilities)),
    ] {
        let result = attempt(challenge(), Some(response)).await?;
        let error = result.err().ok_or("invalid credentials were accepted")?;
        assert!(matches!(
            error,
            ClientError::EngineError(_) | ClientError::ProtocolError(_)
        ));
        assert!(!format!("{error:?}").contains(TOKEN));
    }
    Ok(())
}
