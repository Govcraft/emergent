//! Opt-in connection recovery. A session owns exactly one transport at a time.
//! Only admission and subscriptions can be retried, never application requests.

use super::{
    EmergentHandler, EmergentSource, HandshakeFailure, PushReceiver, StreamEnd,
    extract_shutdown_kind, init_tracing, push_to_message_stream, resolve_socket_path,
    subscribe_topics,
};
use crate::helpers::{ShutdownReceiver, resolve_name};
use crate::ipc_runtime::IpcConnection;
use crate::publish_watch::PublishWatcher;
use crate::{ClientError, EmergentMessage, IntoSubscription, Result};
use acton_reactive::ipc::protocol::Format;
use acton_reactive::ipc::{IpcClient, IpcClientConfig, IpcError, socket_exists};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

/// Options for the three `run_reconnecting_*` helpers. Ordinary connections and
/// the original run helpers do not retry.
///
/// The budget covers the entire run. For example, one full-engine refusal and
/// two dropped connections consume all three default retries. A successful
/// handshake never resets the budget, so a flapping engine cannot keep a
/// primitive alive indefinitely.
#[derive(Clone, Debug)]
pub struct ReconnectPolicy {
    /// Additional connections after the immediate first attempt. Default 3.
    pub max_retries: u32,
    /// Positive delay before the first retry. Default 100 ms.
    pub initial_backoff: Duration,
    /// Ceiling for exponential delays. Default 2 s.
    pub max_backoff: Duration,
    /// Total time for dialing and admission per attempt. Default 30 s.
    pub attempt_timeout: Duration,
    /// Restore a handler's or sink's original topics after EOF. Default false.
    pub resubscribe: bool,
    /// Explicit socket instead of EMERGENT_SOCKET or the XDG default.
    pub socket_path: Option<PathBuf>,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(2),
            attempt_timeout: Duration::from_secs(30),
            resubscribe: false,
            socket_path: None,
        }
    }
}

impl ReconnectPolicy {
    fn validate(&self) -> Result<()> {
        if self.initial_backoff.is_zero()
            || self.max_backoff < self.initial_backoff
            || self.attempt_timeout.is_zero()
        {
            return Err(ClientError::ConnectionFailed(
                "reconnect delays and timeout must be positive and max_backoff >= initial_backoff"
                    .into(),
            ));
        }
        Ok(())
    }
}

struct Driver {
    name: String,
    path: PathBuf,
    policy: ReconnectPolicy,
    retries: u32,
    delay: Duration,
    terminate: Signal,
    interrupt: Signal,
}

struct Admission {
    client: IpcConnection,
    push: PushReceiver,
    subscriptions: Vec<String>,
}

impl Driver {
    fn new(name: Option<&str>, kind: &str, policy: ReconnectPolicy) -> Result<Self> {
        policy.validate()?;
        let name = resolve_name(name, kind);
        init_tracing(&name);
        let path = match &policy.socket_path {
            Some(path) => path.clone(),
            None => resolve_socket_path(&name)?,
        };
        Ok(Self {
            name,
            path,
            retries: 0,
            delay: policy.initial_backoff,
            policy,
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
        })
    }

    async fn stopped(&mut self) {
        tokio::select! {
            _ = self.terminate.recv() => (),
            _ = self.interrupt.recv() => (),
        }
    }

    async fn retry(&mut self, reason: &str) -> Result<bool> {
        if self.retries >= self.policy.max_retries {
            return Err(ClientError::ConnectionFailed(format!(
                "{reason}: reconnect budget exhausted after {} retries",
                self.retries
            )));
        }
        self.retries += 1;
        let delay = self.delay;
        self.delay = delay.saturating_mul(2).min(self.policy.max_backoff);
        tracing::warn!(primitive.name = %self.name, retry = self.retries, ?delay, reason, "reconnecting");
        tokio::select! {
            biased;
            () = self.stopped() => Ok(false),
            () = sleep(delay) => Ok(true),
        }
    }

    async fn open(&mut self, topics: Option<&[String]>) -> Result<Option<Admission>> {
        let path = self.path.clone();
        let limit = self.policy.attempt_timeout;
        loop {
            let admitted = tokio::select! {
                biased;
                () = self.stopped() => return Ok(None),
                result = timeout(limit, admit(&path, topics)) => result.map_err(|_| ClientError::Timeout)??,
            };
            if admitted.is_some() || !self.retry("engine connection limit reached").await? {
                return Ok(admitted);
            }
        }
    }

    async fn resume(&mut self, end: StreamEnd) -> Result<bool> {
        if end == StreamEnd::Stopped {
            return Ok(false);
        }
        if !self.policy.resubscribe {
            return Err(ClientError::ConnectionFailed(
                "engine disconnected, resubscribe disabled".into(),
            ));
        }
        self.retry("engine disconnected").await
    }
}

/// None denotes only a typed capacity refusal. Unix connect itself succeeds on
/// a refused socket. Do not open a throwaway health probe or use the first
/// application message to check admission.
async fn admit(path: &Path, topics: Option<&[String]>) -> Result<Option<Admission>> {
    if !socket_exists(path) {
        return Err(ClientError::SocketNotFound(path.display().to_string()));
    }
    let client = crate::ipc_runtime::connect(
        path,
        IpcClientConfig {
            format: Format::MessagePack,
            ..IpcClientConfig::default()
        },
    )
    .await?;
    let mut push = client.take_push_receiver().ok_or_else(|| {
        ClientError::ConnectionFailed("new connection has no push receiver".into())
    })?;
    let handshake = match topics {
        Some(topics) => subscribe_topics(&client, topics.to_vec()).await,
        None => verify_source(&client).await,
    };
    if let Err(HandshakeFailure::Subscribe(_, error) | HandshakeFailure::Discover(error)) =
        &handshake
    {
        // Acton wakes the failing writer's caller before that task exits.
        // The reader can still be recording the typed refusal at this point.
        // Wait only for transport failures, under the admission deadline.
        if matches!(error, IpcError::IoError(_) | IpcError::ConnectionClosed) {
            while push.recv().await.is_some() {}
        }
        if let Some(reason) = client.rejection_reason() {
            return match reason {
                IpcError::ConnectionLimitReached { .. } => Ok(None),
                other => Err(other.into()),
            };
        }
    }
    Ok(Some(Admission {
        client,
        push,
        subscriptions: handshake?,
    }))
}

async fn verify_source(client: &IpcClient) -> std::result::Result<Vec<String>, HandshakeFailure> {
    let response = client
        .discover()
        .await
        .map_err(HandshakeFailure::Discover)?;
    if !response.success {
        return Err(HandshakeFailure::Client(ClientError::DiscoveryFailed(
            response
                .error
                .unwrap_or_else(|| "source admission failed".into()),
        )));
    }
    Ok(Vec::new())
}

// A callback can retain a handler clone or move a source into another task.
// Closing the session must invalidate those handles too. Dropping the runner
// drops finish, so cancellation also closes the socket even if the caller
// stops polling during cleanup.
struct PublishingSession {
    watcher: PublishWatcher,
    finish: oneshot::Sender<()>,
    done: JoinHandle<Result<()>>,
}

impl PublishingSession {
    fn new(client: &Arc<IpcConnection>, watcher: &PublishWatcher) -> Self {
        let (finish, stopped) = oneshot::channel();
        let client = Arc::clone(client);
        let publisher = watcher.clone();
        let done = tokio::spawn(async move {
            let result = if stopped.await.is_ok() {
                // On normal completion let the watcher finish queued writes.
                publisher.shutdown().await;
                client.disconnect().await
            } else {
                // On cancellation stop the connection before draining work.
                let result = client.disconnect().await;
                publisher.shutdown().await;
                result
            };
            result.map_err(|error| {
                ClientError::ConnectionFailed(format!("disconnect failed: {error}"))
            })
        });
        Self {
            watcher: watcher.clone(),
            finish,
            done,
        }
    }

    async fn close(self) -> Result<bool> {
        let explicit = self.watcher.is_closed();
        let _ = self.finish.send(());
        self.done
            .await
            .map_err(|error| ClientError::IpcError(error.to_string()))??;
        Ok(explicit)
    }
}

/// Run a source with bounded recovery. The callback runs once per admitted
/// connection. Keep durable inputs and application state outside it. On EOF,
/// stop taking new work when the shutdown receiver changes and return success
/// to allow recovery. Returning early or returning an error stops the runner.
///
/// # Examples
///
/// ```rust,no_run
/// use emergent_client::prelude::*;
/// # async fn example() -> Result<()> {
/// let mut session = 0_u64;
/// run_reconnecting_source(Some("sensor"), ReconnectPolicy::default(), |source, mut stop| {
///     session += 1;
///     let online = EmergentMessage::new("sensor.online").with_payload(session);
///     async move {
///         source.publish_ack(online).await?;
///         let _ = stop.changed().await;
///         Ok(())
///     }
/// }).await
/// # }
/// ```
///
/// # Errors
///
/// Returns an error on invalid policy, failed admission, exhausted retries or
/// callback failure. No publish is retried, even when the outcome is unknown.
pub async fn run_reconnecting_source<F, Fut>(
    name: Option<&str>,
    policy: ReconnectPolicy,
    mut run: F,
) -> Result<()>
where
    F: FnMut(EmergentSource, ShutdownReceiver) -> Fut + Send,
    Fut: Future<Output = Result<()>> + Send,
{
    let mut driver = Driver::new(name, "source", policy)?;
    while let Some(admission) = driver.open(None).await? {
        let source = EmergentSource::with_client(&driver.name, admission.client);
        let session = PublishingSession::new(&source.client, &source.watcher);
        let (stop, shutdown) = watch::channel(false);
        let work = run(source, shutdown);
        tokio::pin!(work);
        let (end, result) = tokio::select! {
            biased;
            result = &mut work => (StreamEnd::Stopped, result),
            end = source_end(&mut driver, admission.push) => {
                let _ = stop.send(true);
                (end, work.await)
            }
        };
        let closed = session.close().await;
        result?;
        if closed? || end == StreamEnd::Stopped || !driver.retry("engine disconnected").await? {
            break;
        }
    }
    Ok(())
}

async fn source_end(driver: &mut Driver, mut push: PushReceiver) -> StreamEnd {
    loop {
        let item = tokio::select! {
            biased;
            () = driver.stopped() => return StreamEnd::Stopped,
            item = push.recv() => item,
        };
        let Some(item) = item else {
            return StreamEnd::Disconnected;
        };
        if item.message_type == "system.shutdown"
            && extract_shutdown_kind(&item.payload).as_deref() == Some("source")
        {
            return StreamEnd::Stopped;
        }
    }
}

/// Run a handler, providing the current connection to each callback. Enable
/// [`ReconnectPolicy::resubscribe`] to restore exact and wildcard topics after
/// an unexpected disconnect. No event or application request is replayed.
///
/// # Examples
///
/// ```rust,no_run
/// use emergent_client::prelude::*;
/// # async fn example() -> Result<()> {
/// let policy = ReconnectPolicy { resubscribe: true, ..Default::default() };
/// run_reconnecting_handler(Some("transform"), "sensor.online", policy, |msg, handler| async move {
///     handler.publish_ack(EmergentMessage::new("audit.session").with_payload(msg.payload)).await
/// }).await
/// # }
/// ```
///
/// # Errors
///
/// Returns an error on invalid policy, subscription failure, unexpected loss
/// without resubscription, exhausted retries or callback failure.
pub async fn run_reconnecting_handler<F, Fut>(
    name: Option<&str>,
    topics: impl IntoSubscription,
    policy: ReconnectPolicy,
    mut process: F,
) -> Result<()>
where
    F: FnMut(EmergentMessage, EmergentHandler) -> Fut + Send,
    Fut: Future<Output = Result<()>> + Send,
{
    let mut driver = Driver::new(name, "handler", policy)?;
    let topics = topics.into_topics();
    while let Some(admission) = driver.open(Some(&topics)).await? {
        let mut handler = EmergentHandler::with_client(&driver.name, admission.client);
        handler.subscribed_types = admission.subscriptions;
        handler.has_stream = true;
        let session = PublishingSession::new(&handler.client, &handler.watcher);
        let end = messages(
            &mut driver,
            "handler",
            &handler.client,
            admission.push,
            |msg| process(msg, handler.clone()),
        )
        .await;
        let closed = session.close().await;
        let end = end?;
        if closed? || !driver.resume(end).await? {
            break;
        }
    }
    Ok(())
}

/// Run a sink, optionally restoring its original topics on a fresh connection
/// after an unexpected disconnect. Kind-targeted shutdown always stops it.
///
/// # Examples
///
/// ```rust,no_run
/// use emergent_client::prelude::*;
/// # async fn example() -> Result<()> {
/// let policy = ReconnectPolicy { resubscribe: true, ..Default::default() };
/// run_reconnecting_sink(Some("audit"), "audit.*", policy, |msg| async move {
///     println!("{}", msg.payload);
///     Ok(())
/// }).await
/// # }
/// ```
///
/// # Errors
///
/// Returns an error on invalid policy, subscription failure, unexpected loss
/// without resubscription, exhausted retries or callback failure.
pub async fn run_reconnecting_sink<F, Fut>(
    name: Option<&str>,
    topics: impl IntoSubscription,
    policy: ReconnectPolicy,
    mut consume: F,
) -> Result<()>
where
    F: FnMut(EmergentMessage) -> Fut + Send,
    Fut: Future<Output = Result<()>> + Send,
{
    let mut driver = Driver::new(name, "sink", policy)?;
    let topics = topics.into_topics();
    while let Some(admission) = driver.open(Some(&topics)).await? {
        let end = messages(
            &mut driver,
            "sink",
            &admission.client,
            admission.push,
            &mut consume,
        )
        .await;
        drop(admission.client);
        if !driver.resume(end?).await? {
            break;
        }
    }
    Ok(())
}

async fn messages<F, Fut>(
    driver: &mut Driver,
    kind: &'static str,
    client: &IpcConnection,
    push: PushReceiver,
    mut consume: F,
) -> Result<StreamEnd>
where
    F: FnMut(EmergentMessage) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let (tx, mut rx) = mpsc::channel(256);
    let bridge = client.spawn(push_to_message_stream(push, tx, driver.name.clone(), kind));
    loop {
        tokio::select! {
            biased;
            () = driver.stopped() => return Ok(StreamEnd::Stopped),
            item = rx.recv() => match item {
                Some(message) => consume(message).await?,
                None => return bridge.await.map_err(|error| ClientError::IpcError(error.to_string())),
            },
        }
    }
}
