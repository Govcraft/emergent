//! Drive real IPC frames without relying on a running engine or global env.
use acton_reactive::ipc::transport::{UnixListener, UnixStream};
use acton_reactive::ipc::{
    IpcPushNotification, IpcResponse,
    protocol::{
        Format, MSG_TYPE_DISCOVER, MSG_TYPE_ERROR, MSG_TYPE_PUSH, MSG_TYPE_REQUEST,
        MSG_TYPE_RESPONSE, MSG_TYPE_SUBSCRIBE, MSG_TYPE_SUBSCRIBE_PATTERNS, MSG_TYPE_UNSUBSCRIBE,
        read_frame, write_frame, write_response,
    },
};
use emergent_client::{
    ClientError, EmergentMessage, ReconnectPolicy, run_reconnecting_handler, run_reconnecting_sink,
    run_reconnecting_source,
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, timeout};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const LIMIT: Duration = Duration::from_secs(4);

struct Peer {
    listener: UnixListener,
    policy: ReconnectPolicy,
    _dir: tempfile::TempDir,
}

impl Peer {
    fn new() -> TestResult<Self> {
        let _ = tracing_subscriber::fmt().with_test_writer().try_init();
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.sock");
        Ok(Self {
            listener: UnixListener::bind(&path)?,
            policy: ReconnectPolicy {
                initial_backoff: Duration::from_millis(5),
                max_backoff: Duration::from_millis(8),
                attempt_timeout: Duration::from_secs(1),
                resubscribe: true,
                socket_path: Some(path),
                ..ReconnectPolicy::default()
            },
            _dir: dir,
        })
    }

    async fn accept(&self) -> TestResult<UnixStream> {
        Ok(timeout(LIMIT, self.listener.accept()).await??.0)
    }

    async fn reject(&self) -> TestResult {
        let mut socket = self.accept().await?;
        // Acton refuses the connection before the first client write.
        write_response(&mut socket, &IpcResponse::connection_rejected(1)).await?;
        Ok(())
    }
}

async fn request(socket: &mut UnixStream, kind: u8) -> TestResult<Value> {
    let (msg_type, format, bytes) = timeout(LIMIT, read_frame(socket, 1_048_576)).await??;
    assert_eq!(msg_type, kind);
    Ok(format.deserialize(&bytes)?)
}

async fn respond(socket: &mut UnixStream, request: &Value, mut body: Value) -> TestResult {
    body["correlation_id"] = request["correlation_id"].clone();
    let kind = if body["success"] == true {
        MSG_TYPE_RESPONSE
    } else {
        MSG_TYPE_ERROR
    };
    write_frame(socket, kind, Format::Json, &serde_json::to_vec(&body)?).await?;
    Ok(())
}

async fn subscribe(socket: &mut UnixStream, wildcard: bool) -> TestResult {
    let sub = request(socket, MSG_TYPE_SUBSCRIBE).await?;
    assert_eq!(
        sub["message_types"],
        json!(["task.input", "system.shutdown"])
    );
    respond(
        socket,
        &sub,
        json!({"success":true,"subscribed_types":sub["message_types"]}),
    )
    .await?;
    if wildcard {
        let pat = request(socket, MSG_TYPE_SUBSCRIBE_PATTERNS).await?;
        assert_eq!(pat["patterns"], json!(["task.*"]));
        respond(
            socket,
            &pat,
            json!({"success":true, "subscribed_patterns":["task.*"]}),
        )
        .await?;
    }
    Ok(())
}

async fn push(socket: &mut UnixStream, topic: &str, payload: Value) -> TestResult {
    let notification = IpcPushNotification::new(topic, None, payload);
    write_frame(
        socket,
        MSG_TYPE_PUSH,
        Format::Json,
        &serde_json::to_vec(&notification)?,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn handler_restores_both_topic_kinds_and_uses_the_fresh_connection() -> TestResult {
    let peer = Peer::new()?;
    let serve = async {
        peer.reject().await?;
        for n in 1..=2 {
            let mut socket = peer.accept().await?;
            subscribe(&mut socket, true).await?;
            push(&mut socket, "system.shutdown", json!({"kind":"sink"})).await?;
            push(&mut socket, "task.input", json!({"n":n})).await?;
            let publish = request(&mut socket, MSG_TYPE_REQUEST).await?;
            assert_eq!(publish["payload"]["inner"]["payload"], json!({"n":n}));
            if n == 1 {
                // Delivery uncertain. The SDK must not replay this publish.
                continue;
            }
            respond(&mut socket, &publish, json!({"success":true})).await?;
            push(
                &mut socket,
                "system.shutdown",
                json!({"payload":{"kind":"Handler"}}),
            )
            .await?;
        }
        TestResult::Ok(())
    };
    let mut count = 0;
    let run = run_reconnecting_handler(
        Some("worker"),
        ["task.input", "task.*"],
        peer.policy.clone(),
        |msg, handler| {
            count += 1;
            let n = count;
            async move {
                assert_eq!(handler.subscribed_types(), &["task.input", "task.*"]);
                assert_eq!(msg.payload, json!({"n":n}));
                let result = handler
                    .publish_ack(EmergentMessage::new("task.result").with_payload(msg.payload))
                    .await;
                assert_eq!(result.is_ok(), n == 2);
                Ok(())
            }
        },
    );
    let (served, stopped) = timeout(LIMIT, async { tokio::join!(serve, run) }).await?;
    served?;
    stopped?;
    assert_eq!(count, 2);
    Ok(())
}

#[tokio::test]
async fn source_checks_admission_before_running_and_recovers_on_eof() -> TestResult {
    let peer = Peer::new()?;
    let serve = async {
        peer.reject().await?;
        for _ in 0..2 {
            let mut socket = peer.accept().await?;
            let discover = request(&mut socket, MSG_TYPE_DISCOVER).await?;
            respond(&mut socket, &discover, json!({"success":true})).await?;
            let publish = request(&mut socket, MSG_TYPE_REQUEST).await?;
            respond(&mut socket, &publish, json!({"success":true})).await?;
        }
        TestResult::Ok(())
    };
    let mut calls = 0;
    let run = run_reconnecting_source(Some("producer"), peer.policy.clone(), |source, mut stop| {
        calls += 1;
        let first = calls == 1;
        async move {
            source
                .publish_ack(EmergentMessage::new("task.input"))
                .await?;
            if first {
                assert!(stop.changed().await.is_ok());
            }
            Ok(())
        }
    });
    let (served, stopped) = timeout(LIMIT, async { tokio::join!(serve, run) }).await?;
    served?;
    stopped?;
    assert_eq!(calls, 2);
    Ok(())
}

#[tokio::test]
async fn sink_requires_opt_in_after_eof_but_always_stops_on_shutdown() -> TestResult {
    for resubscribe in [false, true] {
        let mut peer = Peer::new()?;
        peer.policy.resubscribe = resubscribe;
        let serve = async {
            let mut socket = peer.accept().await?;
            subscribe(&mut socket, false).await?;
            drop(socket);
            if resubscribe {
                let mut socket = peer.accept().await?;
                subscribe(&mut socket, false).await?;
                push(&mut socket, "system.shutdown", json!({"kind":"sink"})).await?;
            }
            TestResult::Ok(())
        };
        let run = run_reconnecting_sink(
            Some("consumer"),
            "task.input",
            peer.policy.clone(),
            |_| async { Ok(()) },
        );
        let (served, ended) = timeout(LIMIT, async { tokio::join!(serve, run) }).await?;
        served?;
        if resubscribe {
            ended?;
        } else {
            assert!(
                matches!(ended,Err(ClientError::ConnectionFailed(reason)) if reason.contains("disabled"))
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn rejection_and_eof_share_a_capped_retry_budget() -> TestResult {
    let peer = Peer::new()?;
    let serve = async {
        let mut socket = peer.accept().await?;
        subscribe(&mut socket, false).await?;
        let start = Instant::now();
        drop(socket);
        for _ in 0..3 {
            peer.reject().await?;
        }
        assert!(start.elapsed() >= Duration::from_millis(5 + 8 + 8));
        TestResult::Ok(())
    };
    let run = run_reconnecting_sink(
        Some("consumer"),
        "task.input",
        peer.policy.clone(),
        |_| async { Ok(()) },
    );
    let (served, ended) = timeout(LIMIT, async { tokio::join!(serve, run) }).await?;
    served?;
    assert!(
        matches!(ended,Err(ClientError::ConnectionFailed(reason)) if reason.contains("budget exhausted"))
    );
    Ok(())
}

#[tokio::test]
async fn denial_even_with_matching_error_text_and_code_is_terminal() -> TestResult {
    let peer = Peer::new()?;
    let serve = async {
        let mut socket = peer.accept().await?;
        let sub = request(&mut socket, MSG_TYPE_SUBSCRIBE).await?;
        respond(
            &mut socket,
            &sub,
            json!({
                "success":false,"error":"not authorized: connection limit reached",
                "error_code":"CONNECTION_LIMIT_REACHED","subscribed_types":[]
            }),
        )
        .await?;
        TestResult::Ok(())
    };
    let run = run_reconnecting_sink(
        Some("consumer"),
        "task.input",
        peer.policy.clone(),
        |_| async { Ok(()) },
    );
    let (served, ended) = timeout(LIMIT, async { tokio::join!(serve, run) }).await?;
    served?;
    assert!(
        matches!(ended, Err(ClientError::SubscriptionFailed(reason)) if reason.contains("not authorized"))
    );
    Ok(())
}

#[tokio::test]
async fn missing_socket_and_invalid_backoff_are_terminal_before_retry() -> TestResult {
    let mut peer = Peer::new()?;
    peer.policy.initial_backoff = Duration::from_secs(10);
    peer.policy.max_backoff = Duration::from_secs(10);
    peer.policy.socket_path = Some(peer._dir.path().join("missing.sock"));
    let run = |policy| run_reconnecting_source(Some("producer"), policy, |_, _| async { Ok(()) });
    let result = timeout(LIMIT, run(peer.policy.clone())).await?;
    assert!(matches!(result, Err(ClientError::SocketNotFound(_))));
    peer.policy.initial_backoff = Duration::ZERO;
    let result = timeout(LIMIT, run(peer.policy)).await?;
    assert!(matches!(result, Err(ClientError::ConnectionFailed(_))));
    Ok(())
}

#[tokio::test]
async fn silent_peer_times_out_and_cancellation_drops_an_open_socket() -> TestResult {
    for cancel in [false, true] {
        let mut peer = Peer::new()?;
        peer.policy.attempt_timeout = if cancel {
            Duration::from_secs(30)
        } else {
            Duration::from_millis(100)
        };
        let task = tokio::spawn(run_reconnecting_sink(
            Some("consumer"),
            "task.input",
            peer.policy.clone(),
            |_| async { Ok(()) },
        ));
        let mut socket = peer.accept().await?;
        request(&mut socket, MSG_TYPE_SUBSCRIBE).await?;
        if cancel {
            task.abort();
            assert!(timeout(LIMIT, task).await?.is_err_and(|e| e.is_cancelled()));
        } else {
            assert!(matches!(
                timeout(LIMIT, task).await??,
                Err(ClientError::Timeout)
            ));
        }
        assert!(
            timeout(LIMIT, read_frame(&mut socket, 1_048_576))
                .await?
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_reader_sees_capacity_before_classifying_a_failed_write() -> TestResult {
    let mut peer = Peer::new()?;
    peer.policy.max_retries = 16;
    peer.policy.initial_backoff = Duration::from_millis(1);
    peer.policy.max_backoff = peer.policy.initial_backoff;
    let serve = async {
        for _ in 0..=peer.policy.max_retries {
            peer.reject().await?;
        }
        TestResult::Ok(())
    };
    let run = run_reconnecting_sink(
        Some("consumer"),
        "task.input",
        peer.policy.clone(),
        |_| async { Ok(()) },
    );
    let expect_exhausted = async {
        match run.await {
            Err(ClientError::ConnectionFailed(reason)) if reason.contains("budget exhausted") => {
                Ok(())
            }
            other => TestResult::Err(format!("unexpected outcome: {other:?}").into()),
        }
    };
    timeout(LIMIT, async { tokio::try_join!(serve, expect_exhausted) }).await??;
    Ok(())
}

#[tokio::test]
async fn connection_level_denials_are_terminal_and_preserve_the_reason() -> TestResult {
    for code in ["ACCESS_DENIED", "PROTOCOL_ERROR"] {
        let peer = Peer::new()?;
        let serve = async {
            let mut socket = peer.accept().await?;
            let refusal = IpcResponse::error_with_message(
                "__acton_connection_rejected__",
                code,
                "denied by policy",
            );
            write_response(&mut socket, &refusal).await?;
            TestResult::Ok(())
        };
        let run = run_reconnecting_sink(
            Some("consumer"),
            "task.input",
            peer.policy.clone(),
            |_| async { Ok(()) },
        );
        let (served, result) = timeout(LIMIT, async { tokio::join!(serve, run) }).await?;
        served?;
        assert!(
            matches!(result, Err(ClientError::IpcError(reason)) if reason.contains("denied by policy"))
        );
    }
    Ok(())
}

#[tokio::test]
async fn callback_failure_or_explicit_close_is_terminal() -> TestResult {
    for close in [false, true] {
        let peer = Peer::new()?;
        let serve = async {
            let mut socket = peer.accept().await?;
            let discover = request(&mut socket, MSG_TYPE_DISCOVER).await?;
            respond(&mut socket, &discover, json!({"success":true})).await?;
            TestResult::Ok(())
        };
        let mut calls = 0;
        let run = run_reconnecting_source(Some("sensor"), peer.policy.clone(), |source, _| {
            calls += 1;
            async move {
                if close {
                    return source.disconnect().await;
                }
                Err(ClientError::ConnectionFailed("application error".into()))
            }
        });
        let (served, result) = timeout(LIMIT, async { tokio::join!(serve, run) }).await?;
        served?;
        if close {
            result?;
        } else {
            assert!(
                matches!(result, Err(ClientError::ConnectionFailed(reason)) if reason == "application error")
            );
        }
        assert_eq!(calls, 1);
    }
    Ok(())
}

async fn expect_closed(socket: &mut UnixStream) -> TestResult {
    // Acton's graceful disconnect sends one best-effort unsubscribe-all frame
    // after its queued writes. Acton 10 sent it as a request envelope instead.
    if let Ok((kind, format, body)) = timeout(LIMIT, read_frame(socket, 1_048_576)).await? {
        assert_eq!(kind, MSG_TYPE_UNSUBSCRIBE);
        let request: Value = format.deserialize(&body)?;
        assert_eq!(request["message_types"], json!([]));
        assert!(
            timeout(LIMIT, read_frame(socket, 1_048_576))
                .await?
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn cancellation_stops_an_active_session_or_a_backoff() -> TestResult {
    for active in [true, false] {
        let mut peer = Peer::new()?;
        peer.policy.initial_backoff = Duration::from_millis(80);
        peer.policy.max_backoff = peer.policy.initial_backoff;
        let (started, mut seen) = tokio::sync::mpsc::channel(1);
        let task = tokio::spawn(run_reconnecting_handler(
            Some("worker"),
            "task.input",
            peer.policy.clone(),
            move |_, handler| {
                let started = started.clone();
                async move {
                    let _ = started.send(handler).await;
                    Ok(())
                }
            },
        ));
        let mut socket = peer.accept().await?;
        subscribe(&mut socket, false).await?;
        push(&mut socket, "task.input", json!({})).await?;
        let handler = timeout(LIMIT, seen.recv())
            .await?
            .ok_or("handler missing")?;
        if active {
            task.abort();
            expect_closed(&mut socket).await?;
        } else {
            drop(socket);
            tokio::time::sleep(Duration::from_millis(10)).await;
            task.abort();
            assert!(
                timeout(Duration::from_millis(100), peer.listener.accept())
                    .await
                    .is_err()
            );
        }
        assert!(timeout(LIMIT, task).await?.is_err_and(|e| e.is_cancelled()));
        assert!(
            handler
                .publish(EmergentMessage::new("stale.write"))
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn retained_source_cannot_keep_a_socket_alive_after_return_or_cancellation() -> TestResult {
    for cancel in [false, true] {
        let peer = Peer::new()?;
        let (send, mut retained) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(run_reconnecting_source(
            Some("sensor"),
            peer.policy.clone(),
            move |source, _| {
                let _ = send.send(source);
                async move {
                    if cancel {
                        std::future::pending::<()>().await;
                    }
                    Ok(())
                }
            },
        ));
        let mut socket = peer.accept().await?;
        let discover = request(&mut socket, MSG_TYPE_DISCOVER).await?;
        respond(&mut socket, &discover, json!({"success":true})).await?;
        let source = timeout(LIMIT, retained.recv())
            .await?
            .ok_or("source missing")?;
        if cancel {
            task.abort();
            assert!(timeout(LIMIT, task).await?.is_err_and(|e| e.is_cancelled()));
        } else {
            timeout(LIMIT, task).await???;
        }
        expect_closed(&mut socket).await?;
        assert!(
            source
                .publish(EmergentMessage::new("stale.write"))
                .await
                .is_err()
        );
    }
    Ok(())
}
