//! Actor-based primitive lifecycle management.
//!
//! Each primitive (Source, Handler, Sink) is managed by a PrimitiveActor that:
//! - Spawns the child process once its message loop is running
//! - Publishes `system.started.*` events after successful spawn
//! - Applies the configured restart policy when the child exits, publishing
//!   `system.restarted.*` on a successful respawn
//! - Terminates the child process in `before_stop`
//! - Publishes `system.stopped.*` events after graceful shutdown
//!
//! # Who owns what
//!
//! The actor owns the primitive's live state and makes every decision about
//! it. Spawning happens inside a handler, so the pid is in the actor's state
//! in the same turn the child comes to exist.
//!
//! Waiting on a child borrows its handle for as long as the child runs, which
//! a handler cannot do without stalling its mailbox. So the handle moves into
//! a task tracked on the actor ([`ActorHandleInterface::tracker`]), which
//! waits and then sends [`ChildExited`]. Stopping the actor waits for that
//! task. The task reports the exit and nothing else: clearing the pid,
//! revoking connections, broadcasting the event and deciding on a restart all
//! happen in the actor's `ChildExited` handler, in that order.
//!
//! A restart backoff is a [`ScheduledSend`], not a sleep inside a handler, so
//! the mailbox stays free and a stop request cancels it.

use crate::ipc_identity::ChildExitObserver;
use crate::lifecycle::{
    LifecycleEvent, PrimitiveStatus, exit_error_message, is_clean_exit_code, next_status,
};
use crate::messages::EmergentMessage;
use crate::primitives::PrimitiveInfo;
use crate::supervision::{
    RestartDecision, RestartLimits, RestartPolicy, decide_restart, outcome_from_exit_code,
    prune_attempts,
};
use crate::topology::ENGINE_PRIMITIVE_NAME;
use acton_reactive::prelude::*;
use emergent_client::types::{InvalidMessageType, PrimitiveName, Timestamp};
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::Arc;
use tokio::process::{Child, Command};
use tracing::{debug, error, info, warn};

/// Payload for system lifecycle events.
#[derive(Debug, Clone, Serialize)]
pub struct SystemEventPayload {
    /// Name of the primitive.
    pub name: String,
    /// Kind of the primitive (source, handler, sink).
    pub kind: String,
    /// Process ID if available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Message types this primitive publishes (Sources and Handlers).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub publishes: Vec<String>,
    /// Message types this primitive subscribes to (Handlers and Sinks).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subscribes: Vec<String>,
    /// Optional error message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Restart attempt number, present only on `system.restarted.<name>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart_attempt: Option<u32>,
}

impl SystemEventPayload {
    /// Create a payload for a started event (pure function).
    #[must_use]
    pub fn started(info: &PrimitiveInfo, pid: u32) -> Self {
        Self {
            name: info.name.clone(),
            kind: info.kind.as_str().to_string(),
            pid: Some(pid),
            publishes: info.publishes.clone(),
            subscribes: info.subscribes.clone(),
            error: None,
            restart_attempt: None,
        }
    }

    /// Create a payload for a stopped event (pure function).
    #[must_use]
    pub fn stopped(info: &PrimitiveInfo, pid: Option<u32>) -> Self {
        Self {
            name: info.name.clone(),
            kind: info.kind.as_str().to_string(),
            pid,
            publishes: info.publishes.clone(),
            subscribes: info.subscribes.clone(),
            error: None,
            restart_attempt: None,
        }
    }

    /// Create a payload for an error event (pure function).
    #[must_use]
    pub fn error(info: &PrimitiveInfo, pid: Option<u32>, error_msg: String) -> Self {
        Self {
            name: info.name.clone(),
            kind: info.kind.as_str().to_string(),
            pid,
            publishes: info.publishes.clone(),
            subscribes: info.subscribes.clone(),
            error: Some(error_msg),
            restart_attempt: None,
        }
    }

    /// Create a payload for a restarted event (pure function).
    #[must_use]
    pub fn restarted(info: &PrimitiveInfo, pid: u32, attempt: u32) -> Self {
        Self {
            name: info.name.clone(),
            kind: info.kind.as_str().to_string(),
            pid: Some(pid),
            publishes: info.publishes.clone(),
            subscribes: info.subscribes.clone(),
            error: None,
            restart_attempt: Some(attempt),
        }
    }

    /// Create a payload for a shutdown event (pure function).
    #[must_use]
    pub fn shutdown(kind: &str) -> serde_json::Value {
        json!({ "kind": kind })
    }
}

/// Send SIGKILL to a child's process group, falling back to the process itself.
///
/// Children are spawned with `process_group(0)`, so each child leads its own
/// group and the group ID equals its PID. Killing the group therefore reaches
/// the child and anything it spawned (a shell's backgrounded `sleep`, for
/// instance) without touching the engine or any sibling primitive.
#[cfg(unix)]
pub fn sigkill_process_group(pid: u32) {
    use nix::errno::Errno;
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let Ok(raw) = i32::try_from(pid) else {
        warn!("Cannot SIGKILL pid {}: out of range", pid);
        return;
    };

    match kill(Pid::from_raw(-raw), Signal::SIGKILL) {
        Ok(()) => {}
        // The group is already gone; nothing to escalate against.
        Err(Errno::ESRCH) => {}
        Err(e) => {
            warn!("Failed to SIGKILL process group {}: {}", pid, e);
            if let Err(e) = kill(Pid::from_raw(raw), Signal::SIGKILL) {
                warn!("Failed to SIGKILL pid {}: {}", pid, e);
            }
        }
    }
}

/// SIGKILL is not available on this platform.
#[cfg(not(unix))]
pub fn sigkill_process_group(pid: u32) {
    warn!("SIGKILL not supported on this platform for pid {}", pid);
}

/// Ask the kernel to SIGTERM this process when the engine goes away.
///
/// Runs in the forked child, between `fork` and `exec`. Everything it does is
/// a bare syscall, which is what makes it safe in that window.
///
/// # Which death arms the signal
///
/// `PR_SET_PDEATHSIG` fires when the parent *thread* that forked this child
/// exits, not when the parent process exits. The engine forks from an Acton
/// worker thread: the `SpawnChild` handler calls `Command::spawn`, which forks
/// inline on the thread polling the actor, and actors are polled only by the
/// pool's workers. `Builder::build` starts a fixed set of them and each runs
/// until the runtime is dropped, which [`crate::runtime::EngineRuntime`] does
/// only as `main` returns. The pool never retires or replaces a worker, so a
/// worker thread dying while the engine lives is not a case that arises and
/// the signal is not delivered spuriously.
///
/// # The fork/prctl race
///
/// The engine can die between `fork` and this call, in which case the kernel
/// already delivered the parent-death signal to nobody and never will. After
/// arming, the child compares its current parent against the engine PID read
/// before the fork; if they differ it has been reparented and exits rather than
/// living on as the orphan this guard exists to prevent.
///
/// The signal reaches this process only, not its process group, so a primitive
/// that spawns its own children is still responsible for them.
#[cfg(target_os = "linux")]
fn arm_parent_death_signal(engine_pid: nix::unistd::Pid) -> std::io::Result<()> {
    use nix::sys::prctl::set_pdeathsig;
    use nix::sys::signal::Signal;
    use nix::unistd::getppid;

    // A raw `prctl(2)`: no allocation, no locks.
    set_pdeathsig(Signal::SIGTERM).map_err(std::io::Error::from)?;

    if getppid() != engine_pid {
        // SAFETY: `_exit(2)` is async-signal-safe. `std::process::exit` is not:
        // it runs at-exit handlers and flushes buffers inherited from the
        // engine, which would be wrong in a forked child.
        unsafe { nix::libc::_exit(1) };
    }

    Ok(())
}

/// Tells the actor to spawn its child process.
///
/// The actor sends itself the first one from `after_start`, and the restart
/// policy schedules every later one with `send_after`, so a backoff never
/// occupies the mailbox: a stop request that arrives while one is running is
/// handled at once.
#[acton_message]
pub struct SpawnChild {
    /// `None` for the first start, `Some(n)` for restart number `n`.
    pub attempt: Option<u32>,
}

/// Message sent when a child process has exited.
///
/// Sent by the task that waits on the child, which the actor tracks so that
/// stopping the actor waits for it.
#[acton_message]
pub struct ChildExited {
    /// Process ID of the exited child.
    pub pid: u32,
    /// Exit code, using 128 + signal for a signalled exit and -1 when the
    /// operating system could not say.
    pub status: i32,
}

/// Message to request graceful stop.
#[acton_message]
pub struct StopPrimitive;

/// Message telling the actor the engine is tearing the topology down.
///
/// Sent to every actor before the first shutdown phase begins, so that a child
/// which exits during the drain is not mistaken for a crash and respawned.
#[acton_message]
pub struct EngineShuttingDown;

/// Asks an actor to answer once it has handled everything sent to it before.
///
/// Shutdown asks each primitive's actor and then the topology actor. A spawn
/// that was under way when the shutdown was announced has then been reported,
/// and the report is in the published topology.
#[acton_message]
pub struct Settle;

/// The answer to [`Settle`].
#[acton_message]
pub struct Settled;

impl Request for Settle {
    type Response = Settled;
}

/// A primitive's live information, reported to the process manager after
/// every change.
///
/// The actor owns the information and is its only writer. The process manager
/// keeps the last report per primitive and publishes the set as one snapshot,
/// which is what topology queries, startup readiness, admission and shutdown
/// read.
#[acton_message]
pub struct StatusChanged {
    /// The primitive's information as its actor now holds it.
    pub info: PrimitiveInfo,
}

/// State for a primitive actor managing a child process.
///
/// The child handle itself lives in the task that waits on it, because
/// waiting borrows it for as long as the child runs. Everything decided about
/// the child is decided here.
#[derive(Default, Debug)]
pub struct PrimitiveActorState {
    /// Information about the primitive (name, kind, state, etc.).
    ///
    /// The actor is the only writer of the live parts of this value: `state`,
    /// `pid` and `error`. `pid` is `Some` exactly while a child is running.
    pub info: PrimitiveInfo,
    /// Whether the engine is shutting down, which suppresses restarts.
    pub shutting_down: bool,
    /// Unix-millisecond timestamps of restarts inside the current window.
    pub restart_attempts: Vec<u64>,
    /// The restart backoff currently armed, so a stop can cancel it.
    backoff: Option<ScheduledSend>,
}

impl PrimitiveActorState {
    /// The live status currently held in `info`.
    fn status(&self) -> PrimitiveStatus {
        PrimitiveStatus {
            state: self.info.state,
            pid: self.info.pid,
            error: self.info.error.clone(),
        }
    }

    /// Apply a lifecycle event to the live info.
    ///
    /// Every transition goes through the pure [`next_status`] function, so the
    /// state, the pid and the error can never disagree.
    fn apply(&mut self, event: &LifecycleEvent) {
        let next = next_status(&self.status(), event);
        self.info.state = next.state;
        self.info.pid = next.pid;
        self.info.error = next.error;
    }

    /// The report that tells the process manager what `info` now says.
    fn report(&self) -> StatusChanged {
        StatusChanged {
            info: self.info.clone(),
        }
    }

    /// Stop a restart that is waiting out its backoff.
    fn cancel_backoff(&mut self) {
        if let Some(backoff) = self.backoff.take() {
            backoff.cancel();
        }
    }
}

/// Configuration for building a primitive actor.
#[derive(Clone)]
pub struct PrimitiveActorConfig {
    /// Primitive information (name, kind, publishes, subscribes).
    pub info: PrimitiveInfo,
    /// Path to the executable.
    pub path: PathBuf,
    /// Command-line arguments.
    pub args: Vec<String>,
    /// Environment variables.
    pub env: HashMap<String, String>,
    /// Socket path for IPC connections.
    pub socket_path: PathBuf,
    /// HTTP API port for topology queries.
    pub api_port: u16,
    /// Where the actor reports its live info, normally the process manager.
    pub status_reports: ActorHandle,
    /// Told the moment the child is known to have exited, before any restart
    /// is scheduled.
    pub child_exits: Option<Arc<dyn ChildExitObserver>>,
    /// What to do when the child exits.
    pub restart: RestartPolicy,
    /// How restarts are paced and capped.
    pub restart_limits: RestartLimits,
}

/// Fork and exec the child process for a primitive.
///
/// This is a blocking `fork`/`exec`, as it is under any runtime. It runs
/// inside the actor's handler, so the pid is in the actor's state before the
/// handler returns and nothing can observe a child the actor does not know.
fn spawn_child(config: &PrimitiveActorConfig) -> std::io::Result<(Child, u32)> {
    let mut cmd = Command::new(&config.path);
    cmd.args(&config.args);

    for (key, value) in &config.env {
        cmd.env(key, value);
    }

    cmd.env(
        "EMERGENT_SOCKET",
        config.socket_path.to_string_lossy().as_ref(),
    );
    cmd.env("EMERGENT_NAME", &config.info.name);
    cmd.env("EMERGENT_API_PORT", config.api_port.to_string());
    cmd.env("EMERGENT_PUBLISHES", config.info.publishes.join(","));
    cmd.env("EMERGENT_SUBSCRIBES", config.info.subscribes.join(","));

    // Isolate child from terminal SIGINT - only engine handles Ctrl+C.
    // Children get their own process group so Ctrl+C only affects the engine,
    // and so shutdown can escalate to a group-wide SIGKILL.
    #[cfg(unix)]
    cmd.process_group(0);

    // Tie the child's lifetime to the engine's, so a SIGKILLed or aborting
    // engine does not leave the primitive running with no parent.
    #[cfg(target_os = "linux")]
    {
        // Read in the parent, before the fork, so the child can tell whether
        // the engine it was forked from is still its parent.
        let engine_pid = nix::unistd::Pid::this();
        // SAFETY: `arm_parent_death_signal` runs in the forked child between
        // `fork` and `exec`, where only async-signal-safe work is allowed. It
        // makes three bare syscalls (`prctl`, `getppid`, `_exit`) and nothing
        // else: no allocation, no locking, no Rust runtime re-entry. The
        // `io::Error` it can return is built only on the failure path, after
        // which the child is about to be reaped anyway.
        unsafe {
            cmd.pre_exec(move || arm_parent_death_signal(engine_pid));
        }
    }

    let child = cmd.spawn()?;
    let pid = child
        .id()
        .ok_or_else(|| std::io::Error::other("Spawned child reported no PID"))?;
    Ok((child, pid))
}

/// Wait for the child to exit and tell the actor.
///
/// The child handle lives here because waiting borrows it until the child is
/// gone. The task reports the outcome and decides nothing: what an exit means
/// is the actor's call.
async fn report_child_exit(mut child: Child, pid: u32, name: String, actor: ActorHandle) {
    let status = match child.wait().await {
        Ok(status) => exit_code_from_status(&status),
        Err(e) => {
            error!("Error waiting for {}: {}", name, e);
            -1
        }
    };
    actor.send(ChildExited { pid, status }).await;
}

/// Send SIGTERM to a child, logging a failure.
#[cfg(unix)]
fn sigterm(name: &str, pid: u32) {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let Ok(raw) = i32::try_from(pid) else {
        warn!("Cannot SIGTERM {} (pid: {}): out of range", name, pid);
        return;
    };
    match kill(Pid::from_raw(raw), Signal::SIGTERM) {
        Ok(()) => info!("Sent SIGTERM to {} (pid: {})", name, pid),
        Err(e) => warn!("Failed to send SIGTERM to {} (pid: {}): {}", name, pid, e),
    }
}

/// SIGTERM is not available on this platform.
#[cfg(not(unix))]
fn sigterm(name: &str, _pid: u32) {
    warn!("SIGTERM not supported on this platform for {}", name);
}

/// Build and configure a primitive actor.
///
/// The actor will:
/// - Send itself [`SpawnChild`] in `after_start`, and spawn the child when it
///   handles it
/// - Broadcast `system.started.<name>` after a successful spawn
/// - Handle [`ChildExited`] when the child terminates: tell the exit observer,
///   broadcast `system.stopped.<name>` or `system.error.<name>`, and apply the
///   configured restart policy
/// - Broadcast `system.restarted.<name>` after a successful respawn
/// - Terminate the child via SIGTERM in `before_stop`
/// - Report its live [`PrimitiveInfo`] to `config.status_reports` after every
///   change
pub fn build_primitive_actor(
    runtime: &mut ActorRuntime,
    config: PrimitiveActorConfig,
) -> ManagedActor<Idle, PrimitiveActorState> {
    let name = config.info.name.clone();

    let mut actor = runtime.new_actor_with_name::<PrimitiveActorState>(name);

    // The actor owns the live info from the start, so a primitive that has not
    // spawned yet still reports its own name, kind and wiring.
    actor.model.info = config.info.clone();

    let config = Arc::new(config);
    let spawn_config = Arc::clone(&config);
    let exit_config = Arc::clone(&config);
    let stop_config = config;

    actor
        .after_start(|actor| {
            let me = actor.handle().clone();
            async move { me.send(SpawnChild { attempt: None }).await }
        })
        .before_stop(|actor| {
            let name = actor.model.info.name.clone();
            let pid = actor.model.info.pid;

            async move {
                info!("Stopping {}", name);
                // Stopping the actor waits for the task that is waiting on the
                // child, so a child still running here has to be told to go.
                if let Some(pid) = pid {
                    sigterm(&name, pid);
                }
            }
        })
        .mutate_on::<SpawnChild>(move |actor, envelope| {
            let attempt = envelope.message().attempt;
            let config = Arc::clone(&spawn_config);
            let name = &config.info.name;
            actor.model.backoff = None;

            // Shutdown may have started while the backoff was running, or the
            // child may already be back: either way there is nothing to do.
            if actor.model.shutting_down || actor.model.info.pid.is_some() {
                return Reply::ready();
            }

            actor.model.apply(&LifecycleEvent::SpawnRequested);
            let (event_type, event) = match spawn_child(&config) {
                Ok((child, pid)) => {
                    match attempt {
                        None => info!("Started {} (pid: {})", name, pid),
                        Some(n) => info!("Restarted {} (pid: {}, attempt: {})", name, pid, n),
                    }
                    actor.model.apply(&LifecycleEvent::Spawned { pid });
                    let me = actor.handle().clone();
                    actor
                        .handle()
                        .tracker()
                        .spawn(report_child_exit(child, pid, name.clone(), me));
                    match attempt {
                        None => (
                            "system.started",
                            create_system_event("system.started", &config.info, Some(pid), None),
                        ),
                        Some(n) => (
                            "system.restarted",
                            create_restarted_event(&config.info, pid, n),
                        ),
                    }
                }
                Err(e) => {
                    error!("Failed to spawn {}: {}", name, e);
                    let error = e.to_string();
                    actor.model.apply(&LifecycleEvent::SpawnFailed {
                        error: error.clone(),
                    });
                    (
                        "system.error",
                        create_system_event("system.error", &config.info, None, Some(error)),
                    )
                }
            };

            let report = actor.model.report();
            let broker = actor.broker().clone();
            Reply::pending(async move {
                // The pid is reported before the event is broadcast, so the
                // process manager names this child before anything reacts to
                // `system.started`.
                config.status_reports.send(report).await;
                broadcast_lifecycle_event(&broker, &config.info.name, event_type, event).await;
            })
        })
        .mutate_on::<ChildExited>(move |actor, envelope| {
            let msg = envelope.message();
            let config = Arc::clone(&exit_config);
            let name = &config.info.name;

            // A stale notice from a PID we have already replaced: ignore it.
            if actor.model.info.pid != Some(msg.pid) {
                return Reply::ready();
            }

            // Before anything else, and before any restart can be scheduled:
            // whatever the engine vouched for under this child's name goes
            // with the child.
            if let Some(observer) = &config.child_exits {
                observer.on_child_exit(name, msg.pid);
            }

            let clean = is_clean_exit_code(msg.status);
            if clean {
                debug!(
                    "{} exited with status {} (pid: {})",
                    name, msg.status, msg.pid
                );
            } else {
                warn!(
                    "{} exited with status {} (pid: {})",
                    name, msg.status, msg.pid
                );
            }

            actor.model.apply(&LifecycleEvent::Exited {
                pid: msg.pid,
                code: msg.status,
            });

            let (event_type, error) = if clean {
                ("system.stopped", None)
            } else {
                ("system.error", Some(exit_error_message(msg.status)))
            };
            let mut events = vec![(
                event_type,
                create_system_event(event_type, &config.info, Some(msg.pid), error),
            )];

            let now_ms = Timestamp::now().as_millis();
            let limits = config.restart_limits;
            actor.model.restart_attempts =
                prune_attempts(&actor.model.restart_attempts, now_ms, limits.window_ms);

            let decision = decide_restart(
                config.restart,
                outcome_from_exit_code(msg.status),
                &actor.model.restart_attempts,
                &limits,
                now_ms,
                actor.model.shutting_down,
            );

            match decision {
                RestartDecision::NoRestart | RestartDecision::SuppressedByShutdown => {}
                RestartDecision::Restart { delay, attempt } => {
                    actor.model.restart_attempts.push(now_ms);
                    // The backoff is part of the respawn, so the primitive
                    // reads as `starting` while it waits.
                    actor.model.apply(&LifecycleEvent::SpawnRequested);
                    info!(
                        "Restarting {} in {} ms (attempt {} of {})",
                        name,
                        delay.as_millis(),
                        attempt,
                        limits.max_retries
                    );
                    actor.model.backoff = Some(actor.handle().send_after(
                        SpawnChild {
                            attempt: Some(attempt),
                        },
                        delay,
                    ));
                }
                RestartDecision::Exhausted {
                    attempts,
                    window_ms,
                } => {
                    let reason = format!(
                        "Restarts exhausted: {} attempts within {} ms",
                        attempts, window_ms
                    );
                    warn!("{} will not be restarted. {}", name, reason);
                    actor.model.apply(&LifecycleEvent::RestartsExhausted {
                        reason: reason.clone(),
                    });
                    events.push((
                        "system.error",
                        create_system_event("system.error", &config.info, None, Some(reason)),
                    ));
                }
            }

            let report = actor.model.report();
            let broker = actor.broker().clone();
            Reply::pending(async move {
                config.status_reports.send(report).await;
                for (event_type, event) in events {
                    broadcast_lifecycle_event(&broker, &config.info.name, event_type, event).await;
                }
            })
        })
        .mutate_on::<EngineShuttingDown>(|actor, _envelope| {
            actor.model.shutting_down = true;
            actor.model.cancel_backoff();
            Reply::ready()
        })
        .mutate_on::<Settle>(|_actor, envelope| {
            let reply = envelope.reply_envelope();
            Reply::pending(async move { reply.send(Settled).await })
        })
        .mutate_on::<StopPrimitive>(move |actor, _envelope| {
            // A stop request is always engine-initiated, so the child exiting
            // from here on is expected rather than a failure to recover from.
            actor.model.shutting_down = true;
            actor.model.cancel_backoff();

            let Some(pid) = actor.model.info.pid else {
                return Reply::ready();
            };
            actor.model.apply(&LifecycleEvent::StopRequested);
            sigterm(&actor.model.info.name, pid);

            let report = actor.model.report();
            let config = Arc::clone(&stop_config);
            Reply::pending(async move { config.status_reports.send(report).await })
        });

    actor
}

/// Determine the exit code to report from an `ExitStatus`.
///
/// On Unix, if the process was killed by a signal (no exit code), the
/// conventional representation 128+signal is returned. Falls back to -1
/// if neither code nor signal is available.
#[must_use]
fn exit_code_from_status(status: &ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }

    -1
}

/// Message type of the event the engine emits when it is shutting down.
///
/// A literal, so it cannot fail validation. `shutdown_event_type_is_valid`
/// guards that against a future rename.
const SHUTDOWN_EVENT_TYPE: &str = "system.shutdown";

/// The name the engine publishes its own events under.
///
/// [`ENGINE_PRIMITIVE_NAME`] is a valid primitive name, so this never falls
/// back; the fallback exists only to keep the function total.
/// `engine_source_is_the_engine_primitive_name` guards the invariant.
fn engine_source() -> PrimitiveName {
    PrimitiveName::new(ENGINE_PRIMITIVE_NAME).unwrap_or_else(|_| PrimitiveName::unknown())
}

/// Create a system event message wrapped for IPC (pure function).
///
/// The message type is built from the primitive's configured name, which is
/// runtime data, so this returns an error instead of panicking. Config
/// validation rejects such a name before anything is spawned; this is the
/// second line of defense, because a panic here aborts the whole engine and
/// orphans every child it has spawned.
///
/// # Errors
///
/// Returns [`InvalidMessageType`] if `event_type` and the primitive's name do
/// not form a valid message type.
fn create_system_event(
    event_type: &str,
    info: &PrimitiveInfo,
    pid: Option<u32>,
    error: Option<String>,
) -> Result<IpcSystemEvent, InvalidMessageType> {
    let payload = match (event_type, error) {
        ("system.started", None) => SystemEventPayload::started(info, pid.unwrap_or(0)),
        ("system.stopped", None) => SystemEventPayload::stopped(info, pid),
        (_, Some(err)) => SystemEventPayload::error(info, pid, err),
        _ => SystemEventPayload::stopped(info, pid),
    };

    let message = EmergentMessage::try_new(&format!("{}.{}", event_type, info.name))?
        .with_source_name(engine_source())
        .with_payload(json!(payload));

    Ok(IpcSystemEvent { inner: message })
}

/// Create a `system.restarted.<name>` event wrapped for IPC (pure function).
///
/// # Errors
///
/// Returns [`InvalidMessageType`] if the primitive's name does not form a valid
/// message type, for the same reason as [`create_system_event`].
fn create_restarted_event(
    info: &PrimitiveInfo,
    pid: u32,
    attempt: u32,
) -> Result<IpcSystemEvent, InvalidMessageType> {
    let message = EmergentMessage::try_new(&format!("system.restarted.{}", info.name))?
        .with_source_name(engine_source())
        .with_payload(json!(SystemEventPayload::restarted(info, pid, attempt)));

    Ok(IpcSystemEvent { inner: message })
}

/// Broadcast a lifecycle event, or log why it could not be built.
///
/// A name that cannot form a message type is rejected at config load, so the
/// error arm is a second line of defense: it keeps a bad name from taking the
/// engine down, at the cost of one missing event.
async fn broadcast_lifecycle_event(
    broker: &ActorHandle,
    primitive: &str,
    event_type: &str,
    event: Result<IpcSystemEvent, InvalidMessageType>,
) {
    match event {
        Ok(event) => broker.broadcast(event).await,
        Err(e) => warn!(
            primitive = %primitive,
            error = %e,
            "Skipping {event_type} event: the primitive name does not form a valid message type"
        ),
    }
}

/// Create a shutdown system event wrapped for IPC.
///
/// The message type is a literal here, not runtime data, so this cannot fail.
/// `kind` only ever reaches the payload.
pub fn create_shutdown_event(kind: &str) -> IpcSystemEvent {
    let message = EmergentMessage::new(SHUTDOWN_EVENT_TYPE)
        .with_source_name(engine_source())
        .with_payload(SystemEventPayload::shutdown(kind));

    IpcSystemEvent { inner: message }
}

/// IPC wrapper for system events.
///
/// This allows system events to be broadcast through the acton broker
/// and forwarded to IPC subscribers.
#[acton_message(ipc)]
pub struct IpcSystemEvent {
    /// The wrapped emergent message.
    pub inner: EmergentMessage,
}

impl From<EmergentMessage> for IpcSystemEvent {
    fn from(msg: EmergentMessage) -> Self {
        Self { inner: msg }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_source_info(name: &str, publishes: Vec<String>) -> PrimitiveInfo {
        PrimitiveInfo::source(name, publishes)
    }

    fn make_handler_info(
        name: &str,
        subscribes: Vec<String>,
        publishes: Vec<String>,
    ) -> PrimitiveInfo {
        PrimitiveInfo::handler(name, subscribes, publishes)
    }

    fn make_sink_info(name: &str, subscribes: Vec<String>) -> PrimitiveInfo {
        PrimitiveInfo::sink(name, subscribes)
    }

    #[test]
    fn test_system_event_payload_started() {
        let info = make_source_info("my-source", vec!["timer.tick".to_string()]);
        let payload = SystemEventPayload::started(&info, 1234);

        assert_eq!(payload.name, "my-source");
        assert_eq!(payload.kind, "source");
        assert_eq!(payload.pid, Some(1234));
        assert_eq!(payload.publishes, vec!["timer.tick".to_string()]);
        assert!(payload.subscribes.is_empty());
        assert!(payload.error.is_none());
    }

    #[test]
    fn test_system_event_payload_stopped() {
        let info = make_handler_info(
            "my-handler",
            vec!["timer.tick".to_string()],
            vec!["timer.filtered".to_string()],
        );
        let payload = SystemEventPayload::stopped(&info, Some(5678));

        assert_eq!(payload.name, "my-handler");
        assert_eq!(payload.kind, "handler");
        assert_eq!(payload.pid, Some(5678));
        assert_eq!(payload.subscribes, vec!["timer.tick".to_string()]);
        assert_eq!(payload.publishes, vec!["timer.filtered".to_string()]);
        assert!(payload.error.is_none());
    }

    #[test]
    fn test_system_event_payload_stopped_without_pid() {
        let info = make_sink_info("my-sink", vec!["timer.filtered".to_string()]);
        let payload = SystemEventPayload::stopped(&info, None);

        assert_eq!(payload.name, "my-sink");
        assert_eq!(payload.kind, "sink");
        assert!(payload.pid.is_none());
        assert!(payload.publishes.is_empty());
        assert_eq!(payload.subscribes, vec!["timer.filtered".to_string()]);
        assert!(payload.error.is_none());
    }

    #[test]
    fn test_system_event_payload_error() {
        let info = make_source_info("failing-source", vec!["data.event".to_string()]);
        let payload =
            SystemEventPayload::error(&info, Some(9999), "Connection refused".to_string());

        assert_eq!(payload.name, "failing-source");
        assert_eq!(payload.kind, "source");
        assert_eq!(payload.pid, Some(9999));
        assert_eq!(payload.publishes, vec!["data.event".to_string()]);
        assert_eq!(payload.error, Some("Connection refused".to_string()));
    }

    #[test]
    fn test_system_event_payload_restarted_carries_the_attempt() {
        let info = make_handler_info(
            "victim",
            vec!["in.event".to_string()],
            vec!["out.event".to_string()],
        );
        let payload = SystemEventPayload::restarted(&info, 4321, 3);

        assert_eq!(payload.name, "victim");
        assert_eq!(payload.kind, "handler");
        assert_eq!(payload.pid, Some(4321));
        assert_eq!(payload.restart_attempt, Some(3));
        assert!(payload.error.is_none());
    }

    #[test]
    fn test_restart_attempt_is_absent_from_other_payloads() -> Result<(), serde_json::Error> {
        let info = make_source_info("s", vec!["e".to_string()]);
        for payload in [
            SystemEventPayload::started(&info, 1),
            SystemEventPayload::stopped(&info, Some(1)),
            SystemEventPayload::error(&info, Some(1), "boom".to_string()),
        ] {
            let json = serde_json::to_string(&payload)?;
            assert!(
                !json.contains("restart_attempt"),
                "restart_attempt leaked into {json}"
            );
        }
        Ok(())
    }

    #[test]
    fn test_restarted_event_type_is_namespaced_by_primitive() {
        let info = make_sink_info("logger", vec!["a".to_string()]);
        let Ok(event) = create_restarted_event(&info, 77, 2) else {
            panic!("a valid primitive name must form a system.restarted event");
        };

        assert_eq!(event.inner.message_type.as_str(), "system.restarted.logger");
        assert_eq!(event.inner.payload["name"], "logger");
        assert_eq!(event.inner.payload["pid"], 77);
        assert_eq!(event.inner.payload["restart_attempt"], 2);
    }

    #[test]
    fn test_system_event_payload_shutdown() {
        let payload = SystemEventPayload::shutdown("handler");

        assert_eq!(payload["kind"], "handler");
    }

    #[test]
    fn test_system_event_payload_is_serializable() -> Result<(), serde_json::Error> {
        let info = make_source_info("test", vec!["test.event".to_string()]);
        let payload = SystemEventPayload::started(&info, 100);
        let json = serde_json::to_string(&payload)?;

        assert!(json.contains("\"name\":\"test\""));
        assert!(json.contains("\"kind\":\"source\""));
        assert!(json.contains("\"pid\":100"));
        assert!(json.contains("\"publishes\":[\"test.event\"]"));
        // error should not be present when None
        assert!(!json.contains("\"error\""));
        // subscribes should not be present when empty (skip_serializing_if)
        assert!(!json.contains("\"subscribes\""));
        Ok(())
    }

    #[test]
    fn test_system_event_payload_includes_both_publishes_and_subscribes()
    -> Result<(), serde_json::Error> {
        let info = make_handler_info(
            "enricher",
            vec!["input.event".to_string()],
            vec!["output.enriched".to_string()],
        );
        let payload = SystemEventPayload::started(&info, 42);
        let json = serde_json::to_string(&payload)?;

        assert!(json.contains("\"publishes\":[\"output.enriched\"]"));
        assert!(json.contains("\"subscribes\":[\"input.event\"]"));
        Ok(())
    }

    #[cfg(unix)]
    mod unix_exit_status_tests {
        use super::*;
        use std::os::unix::process::ExitStatusExt;

        #[test]
        fn test_is_clean_exit_success() {
            let status = ExitStatus::from_raw(0);
            assert!(is_clean_exit_code(exit_code_from_status(&status)));
        }

        #[test]
        fn test_is_clean_exit_sigterm_signal() {
            // Process killed by SIGTERM (signal 15), raw wait status = signal << 0
            // On Unix, raw status for signal N is just N (no high byte set)
            let status = ExitStatus::from_raw(15);
            assert!(is_clean_exit_code(exit_code_from_status(&status)));
        }

        #[test]
        fn test_is_clean_exit_sigterm_exit_code_143() {
            // Process caught SIGTERM and exited with 143 (128+15)
            // On Unix, raw status for exit code N is N << 8
            let status = ExitStatus::from_raw(143 << 8);
            assert!(is_clean_exit_code(exit_code_from_status(&status)));
        }

        #[test]
        fn test_is_clean_exit_sigkill_is_error() {
            // SIGKILL (signal 9) is not a clean exit
            let status = ExitStatus::from_raw(9);
            assert!(!is_clean_exit_code(exit_code_from_status(&status)));
        }

        #[test]
        fn test_is_clean_exit_nonzero_code_is_error() {
            // Exit code 1 is not clean
            let status = ExitStatus::from_raw(1 << 8);
            assert!(!is_clean_exit_code(exit_code_from_status(&status)));
        }

        #[test]
        fn test_exit_code_from_status_normal() {
            let status = ExitStatus::from_raw(0);
            assert_eq!(exit_code_from_status(&status), 0);
        }

        #[test]
        fn test_exit_code_from_status_exit_code() {
            let status = ExitStatus::from_raw(42 << 8);
            assert_eq!(exit_code_from_status(&status), 42);
        }

        #[test]
        fn test_exit_code_from_status_signal_gives_128_plus_signal() {
            // Signal 15 (SIGTERM) => 128 + 15 = 143
            let status = ExitStatus::from_raw(15);
            assert_eq!(exit_code_from_status(&status), 143);
        }
    }

    #[test]
    fn engine_source_is_the_engine_primitive_name() {
        assert_eq!(engine_source().as_str(), ENGINE_PRIMITIVE_NAME);
        assert!(!engine_source().is_default());
    }

    #[test]
    fn shutdown_event_type_is_valid() {
        assert!(emergent_client::types::MessageType::new(SHUTDOWN_EVENT_TYPE).is_ok());
        let event = create_shutdown_event("signal");
        assert_eq!(event.inner.message_type.as_str(), SHUTDOWN_EVENT_TYPE);
        assert_eq!(event.inner.source.as_str(), ENGINE_PRIMITIVE_NAME);
    }

    #[test]
    fn create_system_event_builds_the_type_from_the_primitive_name() {
        let info = make_source_info("my-source", vec!["timer.tick".to_string()]);
        let Ok(event) = create_system_event("system.started", &info, Some(7), None) else {
            panic!("a valid name must produce an event");
        };
        assert_eq!(
            event.inner.message_type.as_str(),
            "system.started.my-source"
        );
        assert_eq!(event.inner.source.as_str(), ENGINE_PRIMITIVE_NAME);
    }

    #[test]
    fn create_system_event_reports_an_invalid_name_instead_of_panicking() {
        // The engine used to panic here, and with panic = "abort" that killed
        // the engine after the child was already spawned (Govcraft/emergent#42).
        let info = make_sink_info("Bad Name", vec!["tick.out".to_string()]);
        for event_type in ["system.started", "system.stopped", "system.error"] {
            assert!(
                create_system_event(event_type, &info, Some(7), None).is_err(),
                "expected {event_type} for 'Bad Name' to report an error"
            );
        }
    }
}
