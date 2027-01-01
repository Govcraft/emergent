//! Process management for spawning and monitoring Sources, Handlers, and Sinks.
//!
//! The ProcessManager coordinates actor-based lifecycle management:
//! - Ordered startup (Sinks → Handlers → Sources)
//! - Graceful shutdown (Sources → Handlers → Sinks)
//! - Health monitoring via actor state
//!
//! Each primitive is managed by a PrimitiveActor that handles:
//! - Process spawning once its message loop is running
//! - System event broadcasting (`system.started.*`, `system.stopped.*`)
//! - Graceful termination in `before_stop`
//!
//! # Who owns the topology
//!
//! One actor does. Each primitive's actor owns its own live info and reports
//! every change as a [`StatusChanged`]; the topology actor keeps the last
//! report per primitive and publishes the set as a snapshot on a
//! `runtime::sync::watch`. Everything that reads the topology reads that
//! snapshot: the HTTP API, the `system.request.*` answers, startup readiness,
//! IPC admission and the shutdown sequence. Readers never lock and never ask
//! the actor, and anything that has to wait (a tier becoming ready, children
//! exiting, a pid admission does not know yet) awaits the next snapshot
//! instead of polling on a timer.
//!
//! [`ProcessManager`] is the cloneable handle to that actor and its snapshots.

use crate::config::{EngineConfig, HandlerConfig, RestartConfig, SinkConfig, SourceConfig};
use crate::ipc_identity::{ChildExitObserver, ChildTable, SpawnedChildren};
use crate::primitive_actor::{
    EngineShuttingDown, PrimitiveActorConfig, Settle, Settled, StatusChanged, StopPrimitive,
    build_primitive_actor, create_shutdown_event, sigkill_process_group,
};
use crate::primitives::{PrimitiveInfo, PrimitiveKind, PrimitiveState};
use crate::readiness::{
    Ledger, ObservedSubscriber, SubscribeSignals, TierMember, absorb, classify, evaluate_tier,
};
use acton_reactive::prelude::*;
use acton_reactive::runtime::sync::watch;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tracing::{debug, error, info, warn};

/// How long to wait for a SIGKILLed child to be reaped before giving up.
///
/// SIGKILL is not catchable, so this only covers the kernel delivering the
/// signal and the actor observing the exit.
const REAP_TIMEOUT: Duration = Duration::from_millis(500);

/// How long an announced shutdown waits for actors that are mid-handler.
///
/// Forking a child takes about a millisecond, so this is only reached when an
/// actor is stuck, and shutdown must not be held by one.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(1);

/// Time budgets for the shutdown sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownTimings {
    /// How long a phase waits for children to exit on the `system.shutdown`
    /// broadcast alone, before SIGTERM.
    pub drain: Duration,
    /// How long a phase waits after SIGTERM before escalating to SIGKILL.
    pub grace: Duration,
}

impl Default for ShutdownTimings {
    fn default() -> Self {
        Self::from_engine(&EngineConfig::default())
    }
}

impl ShutdownTimings {
    /// Read the timings out of an engine configuration (pure function).
    #[must_use]
    pub const fn from_engine(engine: &EngineConfig) -> Self {
        Self {
            drain: engine.shutdown_drain(),
            grace: engine.shutdown_grace(),
        }
    }
}

/// What startup waits on between tiers.
///
/// `timeout` bounds the wait; `signals` is the stream of subscribes the
/// engine's IPC policy observed. Without it nothing can ever be confirmed, so
/// every tier that declares subscriptions runs to its deadline.
pub struct StartupReadiness {
    /// Deadline for one tier, from `[engine].startup_ready_timeout_ms`.
    pub timeout: Duration,
    /// Subscribes the policy authorized, as [`crate::readiness`] describes.
    pub signals: Option<SubscribeSignals>,
}

impl StartupReadiness {
    /// Readiness with no subscribe signal, for tests and for a process manager
    /// driven without an IPC policy.
    #[must_use]
    pub const fn unobserved(timeout: Duration) -> Self {
        Self {
            timeout,
            signals: None,
        }
    }

    /// Everything the policy has observed and nobody has read yet.
    fn drain(&mut self) -> Vec<ObservedSubscriber> {
        self.signals
            .as_mut()
            .map(SubscribeSignals::drain)
            .unwrap_or_default()
    }

    /// The next subscribe the policy observes.
    ///
    /// Never resolves when there is no signal, or once its sender is gone, so
    /// it can sit in a `select!` beside the deadline.
    async fn next(&mut self) -> ObservedSubscriber {
        if let Some(signals) = self.signals.as_mut()
            && let Some(subscriber) = signals.next().await
        {
            return subscriber;
        }
        self.signals = None;
        std::future::pending().await
    }
}

/// Process manager errors.
#[derive(Debug, Error)]
pub enum ProcessManagerError {
    #[error("Primitive not found: {0}")]
    NotFound(String),

    #[error("Primitive already exists: {0}")]
    AlreadyExists(String),

    #[error("Runtime not available")]
    RuntimeUnavailable,

    #[error("Failed to start actor: {0}")]
    StartError(String),
}

/// One primitive as the topology actor last heard about it.
#[derive(Debug, Clone)]
struct Member {
    /// The primitive's information as its actor last reported it.
    info: PrimitiveInfo,
    /// Handle to the actor that owns it.
    handle: ActorHandle,
}

/// Every registered primitive at one moment, in registration order.
///
/// A snapshot: the topology actor publishes a new one after each change and
/// never mutates one it has published.
#[derive(Debug, Clone, Default)]
pub struct TopologyView {
    members: Vec<Member>,
}

impl TopologyView {
    /// Information about every primitive, in registration order.
    #[must_use]
    pub fn infos(&self) -> Vec<PrimitiveInfo> {
        self.members.iter().map(|m| m.info.clone()).collect()
    }

    /// Information about one primitive.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&PrimitiveInfo> {
        self.members
            .iter()
            .map(|m| &m.info)
            .find(|info| info.name == name)
    }

    /// How many primitives are registered.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.members.len()
    }

    /// Whether nothing is registered.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    /// The pid of every running child, by primitive name (pure function).
    #[must_use]
    pub fn child_names_by_pid(&self) -> HashMap<u32, String> {
        self.members
            .iter()
            .filter_map(|m| m.info.pid.map(|pid| (pid, m.info.name.clone())))
            .collect()
    }

    /// The primitives of one kind whose child is running, with the pid to
    /// signal (pure function).
    #[must_use]
    pub fn alive(&self, kind: PrimitiveKind) -> Vec<(String, u32)> {
        self.members
            .iter()
            .filter(|m| m.info.kind == kind)
            .filter_map(|m| m.info.pid.map(|pid| (m.info.name.clone(), pid)))
            .collect()
    }

    /// The primitives of one kind as the readiness decision sees them (pure
    /// function).
    #[must_use]
    pub fn tier_members(
        &self,
        kind: PrimitiveKind,
        confirmed: &BTreeSet<String>,
    ) -> Vec<TierMember> {
        self.members
            .iter()
            .filter(|m| m.info.kind == kind)
            .map(|m| {
                let info = &m.info;
                let running =
                    !matches!(info.state, PrimitiveState::Stopped | PrimitiveState::Failed);
                TierMember {
                    declares_subscriptions: !info.subscribes.is_empty(),
                    evidence: classify(running, confirmed.contains(&info.name)),
                    name: info.name.clone(),
                }
            })
            .collect()
    }

    /// The actors of one kind, with their names.
    fn actors(&self, kind: PrimitiveKind) -> Vec<(String, ActorHandle)> {
        self.members
            .iter()
            .filter(|m| m.info.kind == kind)
            .map(|m| (m.info.name.clone(), m.handle.clone()))
            .collect()
    }

    /// This view with one more primitive, or `None` when the name is taken
    /// (pure function).
    fn with_member(&self, info: PrimitiveInfo, handle: ActorHandle) -> Option<Self> {
        if self.get(&info.name).is_some() {
            return None;
        }
        let mut next = self.clone();
        next.members.push(Member { info, handle });
        Some(next)
    }

    /// This view with one primitive's info replaced, or `None` when the name
    /// is unknown (pure function).
    fn with_status(&self, info: &PrimitiveInfo) -> Option<Self> {
        let index = self.members.iter().position(|m| m.info.name == info.name)?;
        let mut next = self.clone();
        next.members[index].info = info.clone();
        Some(next)
    }
}

/// Ask the topology actor to add a primitive.
///
/// A request rather than a plain send so that registration is a barrier: once
/// it is answered the primitive is in the published snapshot, which is what
/// lets the startup wait trust the tier it reads.
#[acton_message]
struct Register {
    info: PrimitiveInfo,
    handle: ActorHandle,
}

/// The answer to [`Register`].
#[acton_message]
struct Registered {
    /// False when a primitive of that name was already registered.
    accepted: bool,
}

impl Request for Register {
    type Response = Registered;
}

/// State of the topology actor: the two snapshots it publishes.
///
/// The snapshots are the state. Keeping a second private copy would only be
/// something for the published one to disagree with.
#[derive(Debug)]
struct Topology {
    /// Every registered primitive.
    view: watch::Sender<Arc<TopologyView>>,
    /// The running children by pid, republished only when a pid changes, so
    /// admission is not woken by a state change that names nobody new.
    children: watch::Sender<ChildTable>,
}

impl Default for Topology {
    fn default() -> Self {
        Self {
            view: watch::Sender::new(Arc::default()),
            children: watch::Sender::new(Arc::default()),
        }
    }
}

impl Topology {
    /// Publish a new snapshot, and the child table if it changed.
    fn publish(&self, next: TopologyView) {
        let children = next.child_names_by_pid();
        self.view.send_replace(Arc::new(next));
        self.children.send_if_modified(|current| {
            if **current == children {
                return false;
            }
            *current = Arc::new(children);
            true
        });
    }
}

/// Manages the lifecycle of Source, Handler, and Sink processes.
///
/// A cloneable handle to the topology actor and the snapshots it publishes.
/// Each primitive is managed by a PrimitiveActor that handles process
/// spawning, monitoring, and termination.
#[derive(Clone)]
pub struct ProcessManager {
    /// Socket path for clients to connect to.
    socket_path: PathBuf,
    /// HTTP API port for topology queries.
    api_port: u16,
    /// The actor that owns the topology.
    topology: ActorHandle,
    /// Every registered primitive, as the topology actor last published it.
    view: watch::Receiver<Arc<TopologyView>>,
    /// The running children by pid.
    children: watch::Receiver<ChildTable>,
    /// Told whenever a primitive's child exits, if anything asked to be.
    child_exits: Option<Arc<dyn ChildExitObserver>>,
}

impl ProcessManager {
    /// Start the topology actor and return the handle to it.
    pub async fn start(runtime: &mut ActorRuntime, socket_path: PathBuf, api_port: u16) -> Self {
        let mut topology = runtime.new_actor_with_name::<Topology>("topology".to_string());
        let view = topology.model.view.subscribe();
        let children = topology.model.children.subscribe();

        topology
            .mutate_on::<Register>(|actor, envelope| {
                let request = envelope.message();
                let next = actor
                    .model
                    .view
                    .borrow()
                    .with_member(request.info.clone(), request.handle.clone());
                let accepted = next.is_some();
                if let Some(next) = next {
                    actor.model.publish(next);
                }
                let reply = envelope.reply_envelope();
                Reply::pending(async move { reply.send(Registered { accepted }).await })
            })
            .mutate_on::<StatusChanged>(|actor, envelope| {
                let info = &envelope.message().info;
                let next = actor.model.view.borrow().with_status(info);
                match next {
                    Some(next) => actor.model.publish(next),
                    None => warn!("Status report from unregistered primitive {}", info.name),
                }
                Reply::ready()
            })
            .mutate_on::<Settle>(|_actor, envelope| {
                let reply = envelope.reply_envelope();
                Reply::pending(async move { reply.send(Settled).await })
            });

        Self {
            socket_path,
            api_port,
            topology: topology.start().await,
            view,
            children,
            child_exits: None,
        }
    }

    /// Report every child exit to this observer.
    ///
    /// The engine's connection registry uses it to revoke the IPC connections
    /// a primitive held, so that a name the engine vouched for dies with the
    /// process it was vouching for.
    #[must_use]
    pub fn observing_child_exits(mut self, observer: Arc<dyn ChildExitObserver>) -> Self {
        self.child_exits = Some(observer);
        self
    }

    /// The topology as last published.
    #[must_use]
    pub fn view(&self) -> Arc<TopologyView> {
        Arc::clone(&self.view.borrow())
    }

    /// A receiver for the topology snapshots, for a caller that needs to wait
    /// for one.
    #[must_use]
    pub fn watch(&self) -> watch::Receiver<Arc<TopologyView>> {
        self.view.clone()
    }

    /// Register a source from configuration and start its actor.
    pub async fn register_source(
        &self,
        runtime: &mut ActorRuntime,
        config: &SourceConfig,
    ) -> Result<(), ProcessManagerError> {
        let info = PrimitiveInfo::source(&config.name, config.publishes.clone());
        self.register_primitive(
            runtime,
            info,
            &config.path,
            &config.args,
            &config.env,
            &config.restart,
        )
        .await
    }

    /// Register a handler from configuration and start its actor.
    pub async fn register_handler(
        &self,
        runtime: &mut ActorRuntime,
        config: &HandlerConfig,
    ) -> Result<(), ProcessManagerError> {
        let info = PrimitiveInfo::handler(
            &config.name,
            config.subscribes.clone(),
            config.publishes.clone(),
        );
        let mut env = config.env.clone();
        if config.unwrap_stdout {
            env.insert("EMERGENT_UNWRAP_STDOUT".into(), "true".into());
        }
        if config.durable.durable {
            env.insert("EMERGENT_DURABLE".into(), "true".into());
        }
        self.register_primitive(
            runtime,
            info,
            &config.path,
            &config.args,
            &env,
            &config.restart,
        )
        .await
    }

    /// Register a sink from configuration and start its actor.
    pub async fn register_sink(
        &self,
        runtime: &mut ActorRuntime,
        config: &SinkConfig,
    ) -> Result<(), ProcessManagerError> {
        let info = PrimitiveInfo::sink(&config.name, config.subscribes.clone());
        let mut env = config.env.clone();
        if config.unwrap_stdout {
            env.insert("EMERGENT_UNWRAP_STDOUT".into(), "true".into());
        }
        if config.durable.durable {
            env.insert("EMERGENT_DURABLE".into(), "true".into());
        }
        self.register_primitive(
            runtime,
            info,
            &config.path,
            &config.args,
            &env,
            &config.restart,
        )
        .await
    }

    /// Register a primitive, then start its actor.
    ///
    /// In that order: the primitive is in the published topology before its
    /// actor exists to spawn a child, so nothing can observe a child of a
    /// primitive the topology does not hold.
    async fn register_primitive(
        &self,
        runtime: &mut ActorRuntime,
        info: PrimitiveInfo,
        path: &std::path::Path,
        args: &[String],
        env: &HashMap<String, String>,
        supervision: &RestartConfig,
    ) -> Result<(), ProcessManagerError> {
        let name = info.name.clone();

        // A cheap early answer; the topology actor's reply below decides.
        if self.contains(&name) {
            return Err(ProcessManagerError::AlreadyExists(name));
        }

        let actor = build_primitive_actor(
            runtime,
            PrimitiveActorConfig {
                info: info.clone(),
                path: path.to_path_buf(),
                args: args.to_vec(),
                env: env.clone(),
                socket_path: self.socket_path.clone(),
                api_port: self.api_port,
                status_reports: self.topology.clone(),
                child_exits: self.child_exits.clone(),
                // Configuration validation rejects unknown policies before we
                // get here, so the fallback is unreachable in practice.
                restart: supervision.policy().unwrap_or_default(),
                restart_limits: supervision.limits(),
            },
        );

        let registered = self
            .topology
            .ask(Register {
                info,
                handle: actor.handle().clone(),
            })
            .await
            .map_err(|e| ProcessManagerError::StartError(format!("{name}: {e}")))?;
        if !registered.accepted {
            return Err(ProcessManagerError::AlreadyExists(name));
        }

        // Starting the actor is what spawns the process.
        actor.start().await;

        info!("Registered {}", name);
        Ok(())
    }

    /// Start sinks first, then handlers, then sources.
    ///
    /// Before starting the next tier, wait for the current tier to subscribe.
    /// When `[engine].startup_ready_timeout_ms` expires, startup continues
    /// and late subscribers can miss early events. Zero skips the wait.
    pub async fn start_all(
        &self,
        runtime: &mut ActorRuntime,
        sinks: &[&SinkConfig],
        handlers: &[&HandlerConfig],
        sources: &[&SourceConfig],
        readiness: &mut StartupReadiness,
    ) -> Result<(), ProcessManagerError> {
        // Register and start sinks first
        for sink in sinks {
            info!("Starting sink: {}", sink.name);
            if let Err(e) = self.register_sink(runtime, sink).await {
                error!("Failed to start sink {}: {}", sink.name, e);
                return Err(e);
            }
        }
        self.wait_for_tier(PrimitiveKind::Sink, readiness).await;

        // Then handlers
        for handler in handlers {
            info!("Starting handler: {}", handler.name);
            if let Err(e) = self.register_handler(runtime, handler).await {
                error!("Failed to start handler {}: {}", handler.name, e);
                return Err(e);
            }
        }
        self.wait_for_tier(PrimitiveKind::Handler, readiness).await;

        // Finally sources
        for source in sources {
            info!("Starting source: {}", source.name);
            if let Err(e) = self.register_source(runtime, source).await {
                error!("Failed to start source {}: {}", source.name, e);
                return Err(e);
            }
        }

        Ok(())
    }

    /// Wait until every primitive of `kind` that declares subscriptions has
    /// been heard from, or until `timeout` passes.
    ///
    /// Sources declare no subscriptions, so their tier returns at once and no
    /// caller has to special-case them. At the deadline the engine names the
    /// primitives it never heard from and carries on: one that never connects
    /// costs the tier its deadline, not the engine its startup.
    ///
    /// The decision is [`evaluate_tier`]; this is the loop that feeds it. It
    /// re-evaluates when one of three things happens and sleeps otherwise: the
    /// engine's IPC policy authorized a subscribe (reported through
    /// [`crate::readiness::StartupObserver`] and attributed to a name by
    /// [`absorb`]), the topology changed (a primitive failed or exited, or a
    /// pid became known), or the deadline arrived. [`crate::readiness`]
    /// documents what the subscribe signal rests on.
    async fn wait_for_tier(&self, kind: PrimitiveKind, readiness: &mut StartupReadiness) {
        let timeout = readiness.timeout;
        // A zero deadline is an operator opting out, not a tier that failed to
        // become ready, so it earns no warning.
        if timeout.is_zero() {
            return;
        }
        let started = Instant::now();
        let deadline = started + timeout;
        let mut topology = self.view.clone();
        let mut ledger = Ledger::default();
        let mut observed = Vec::new();
        loop {
            observed.extend(readiness.drain());
            let view = Arc::clone(&topology.borrow_and_update());
            ledger = absorb(ledger, observed.drain(..), &view.child_names_by_pid());
            let members = view.tier_members(kind, &ledger.confirmed);
            let verdict = evaluate_tier(&members);
            if verdict.ready {
                if !members.is_empty() {
                    debug!(
                        "{} tier ready after {} ms",
                        kind.as_str(),
                        started.elapsed().as_millis()
                    );
                }
                return;
            }

            tokio::select! {
                subscriber = readiness.next() => observed.push(subscriber),
                // The actor outlives startup, so an error here cannot happen;
                // if it did there is nothing left to wait for.
                changed = topology.changed() => if changed.is_err() { return },
                () = runtime::time::sleep_until(deadline) => {
                    warn!(
                        "Starting the next tier after {} ms without hearing from {} {}(s): {}. \
                         Events published now may not reach them. Raise \
                         [engine].startup_ready_timeout_ms if they are only slow to start.",
                        timeout.as_millis(),
                        verdict.waiting_on.len(),
                        kind.as_str(),
                        verdict.waiting_on.join(", ")
                    );
                    return;
                }
            }
        }
    }

    /// The pid of every child the engine has spawned, by primitive name.
    ///
    /// One table, read by two callers: [`crate::readiness::attribute`] turns a
    /// subscriber's pid into a name with it, and
    /// [`crate::ipc_identity::AncestryResolver`] walks a connecting peer's
    /// ancestry into it.
    #[must_use]
    pub fn live_child_pids(&self) -> HashMap<u32, String> {
        HashMap::clone(&self.children.borrow())
    }

    /// Get information about all registered primitives.
    #[must_use]
    pub fn list_all(&self) -> Vec<PrimitiveInfo> {
        self.view.borrow().infos()
    }

    /// Get information about a specific primitive.
    #[must_use]
    pub fn get_info(&self, name: &str) -> Option<PrimitiveInfo> {
        self.view.borrow().get(name).cloned()
    }

    /// Get the count of registered primitives.
    #[must_use]
    pub fn count(&self) -> usize {
        self.view.borrow().len()
    }

    /// Check if a primitive is registered.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.view.borrow().get(name).is_some()
    }

    /// Get primitives by kind.
    #[must_use]
    pub fn get_by_kind(&self, kind: PrimitiveKind) -> Vec<PrimitiveInfo> {
        self.view
            .borrow()
            .infos()
            .into_iter()
            .filter(|info| info.kind == kind)
            .collect()
    }

    /// Graceful shutdown with a coordinated, bounded drain protocol.
    ///
    /// Three phases run in order, each draining completely before the next is
    /// signalled:
    ///
    /// 1. Sources stop first, so nothing new enters the topology.
    /// 2. Handlers drain, finishing whatever the sources already produced.
    /// 3. Sinks drain last, so every `system.stopped.*` message is still
    ///    delivered somewhere.
    ///
    /// Each phase waits on its children's actual exit rather than a fixed
    /// sleep: it moves on as soon as they are all gone, and at the deadline it
    /// SIGKILLs whatever is left so no child outlives the engine.
    pub async fn graceful_shutdown(&self, broker: &ActorHandle, timings: ShutdownTimings) {
        // Tell every actor the topology is going down before anything is
        // signalled, so a child exiting during the drain is not treated as a
        // crash and respawned underneath us.
        self.announce_shutdown().await;

        // Sources cannot subscribe, so the broadcast is only for observers and
        // there is nothing to gain from a voluntary-exit window: go straight to
        // SIGTERM after announcing.
        info!("Stopping sources...");
        self.shutdown_phase(broker, PrimitiveKind::Source, timings, false)
            .await;

        info!("Draining handlers...");
        self.shutdown_phase(broker, PrimitiveKind::Handler, timings, true)
            .await;

        info!("Draining sinks...");
        self.shutdown_phase(broker, PrimitiveKind::Sink, timings, true)
            .await;

        info!("All primitives stopped.");
    }

    /// Tell every actor that the engine is shutting down, and wait until the
    /// published topology holds every child they have spawned.
    ///
    /// An actor may be forking its child when the shutdown arrives. The phases
    /// decide whom to wait for and whom to kill from the topology snapshot, so
    /// a child reported after they read it would be missed. An actor that has
    /// handled [`EngineShuttingDown`] spawns nothing more, and its report was
    /// sent before it answers [`Settle`]; the topology actor answers its own
    /// once those reports are published.
    async fn announce_shutdown(&self) {
        let view = self.view();
        for member in &view.members {
            member.handle.send(EngineShuttingDown).await;
        }
        let settled = async {
            for member in &view.members {
                if let Err(e) = member.handle.ask(Settle).await {
                    debug!("{} did not settle: {}", member.info.name, e);
                }
            }
            if let Err(e) = self.topology.ask(Settle).await {
                warn!("The topology did not settle before shutdown: {e}");
            }
        };
        if runtime::time::timeout(SETTLE_TIMEOUT, settled)
            .await
            .is_err()
        {
            warn!(
                "Primitives were still busy {} ms after the shutdown was announced; \
                 continuing without them",
                SETTLE_TIMEOUT.as_millis()
            );
        }
    }

    /// Wait until no child of `kind` is running, within a time budget.
    ///
    /// Returns the primitives still running when the budget expired, with the
    /// pid to escalate against. An empty result means the phase drained on its
    /// own and the caller can move on immediately. A zero budget is a liveness
    /// snapshot.
    async fn wait_for_exit(&self, kind: PrimitiveKind, budget: Duration) -> Vec<(String, u32)> {
        let mut topology = self.view.clone();
        let drained = topology.wait_for(|view| view.alive(kind).is_empty());
        // Whether it drained, timed out or the actor went away, the answer is
        // whatever the latest snapshot says.
        let _ = runtime::time::timeout(budget, drained).await;
        topology.borrow().alive(kind)
    }

    /// Run one shutdown phase for a primitive kind.
    ///
    /// `allow_voluntary_exit` gives subscribers a bounded window to act on the
    /// `system.shutdown` broadcast before SIGTERM arrives. Sources do not
    /// subscribe, so that window is skipped for them.
    async fn shutdown_phase(
        &self,
        broker: &ActorHandle,
        kind: PrimitiveKind,
        timings: ShutdownTimings,
        allow_voluntary_exit: bool,
    ) {
        broker.broadcast(create_shutdown_event(kind.as_str())).await;

        let targets = self.view().actors(kind);
        if targets.is_empty() {
            return;
        }

        // Give well-behaved subscribers a chance to exit on the broadcast alone.
        let mut alive = if allow_voluntary_exit {
            self.wait_for_exit(kind, timings.drain).await
        } else {
            self.view().alive(kind)
        };

        if !alive.is_empty() {
            for (name, handle) in &targets {
                info!("Signaling {} to stop", name);
                handle.send(StopPrimitive).await;
            }
            alive = self.wait_for_exit(kind, timings.grace).await;
        }

        // Anything still alive ignored SIGTERM. Escalate so it cannot outlive
        // the engine as an orphan.
        if !alive.is_empty() {
            for (name, pid) in &alive {
                warn!(
                    "{} (pid: {}) did not exit within {} ms of SIGTERM; sending SIGKILL",
                    name,
                    pid,
                    timings.grace.as_millis()
                );
                sigkill_process_group(*pid);
            }
            for (name, pid) in self.wait_for_exit(kind, REAP_TIMEOUT).await {
                error!(
                    "{} (pid: {}) survived SIGKILL and was not reaped",
                    name, pid
                );
            }
        }

        // Stop the actors themselves now their children are gone. Stopping
        // waits for the task that waits on the child, so a child that somehow
        // survived SIGKILL must not be allowed to hold the engine's shutdown.
        for (name, handle) in &targets {
            info!("Stopping actor {}", name);
            if runtime::time::timeout(REAP_TIMEOUT, handle.stop())
                .await
                .is_err()
            {
                error!("Actor {} did not stop: its child is still running", name);
            }
        }
    }
}

impl SpawnedChildren for ProcessManager {
    fn children(&self) -> watch::Receiver<ChildTable> {
        self.children.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::readiness::{DISCOVERY_RESPONSE_TOPIC, ObservedSubscriber, StartupObserver};
    use crate::runtime::testing::engine_test;
    use std::sync::Mutex;

    /// Build a source config for a real executable.
    fn source_config(name: &str, path: &str, args: &[&str]) -> SourceConfig {
        SourceConfig {
            name: name.to_string(),
            path: PathBuf::from(path),
            args: args.iter().map(|a| (*a).to_string()).collect(),
            enabled: true,
            publishes: Vec::new(),
            env: HashMap::new(),
            restart: RestartConfig::default(),
        }
    }

    /// Wait until a primitive satisfies `predicate`.
    ///
    /// The manager publishes a snapshot after every change, so the wait is for
    /// the snapshot that satisfies the predicate, not for a timer.
    async fn wait_for(
        manager: &ProcessManager,
        name: &str,
        predicate: impl Fn(&PrimitiveInfo) -> bool + Send + Sync,
    ) -> Option<PrimitiveInfo> {
        let mut topology = manager.watch();
        let satisfied = topology.wait_for(|view| view.get(name).is_some_and(&predicate));
        match runtime::time::timeout(Duration::from_secs(5), satisfied).await {
            Ok(Ok(view)) => view.get(name).cloned(),
            _ => None,
        }
    }

    /// Shut a test's primitives down without a voluntary-exit window.
    async fn shut_down(manager: &ProcessManager, runtime: &ActorRuntime) {
        let timings = ShutdownTimings {
            drain: Duration::ZERO,
            grace: Duration::from_secs(2),
        };
        manager.graceful_shutdown(&runtime.broker(), timings).await;
    }

    fn info(
        name: &str,
        kind: PrimitiveKind,
        state: PrimitiveState,
        pid: Option<u32>,
    ) -> PrimitiveInfo {
        PrimitiveInfo {
            name: name.to_string(),
            kind,
            state,
            pid,
            subscribes: vec!["burst.event".to_string()],
            ..PrimitiveInfo::default()
        }
    }

    // ========================================================================
    // The snapshot's pure functions
    // ========================================================================

    #[test]
    fn a_view_refuses_a_second_primitive_of_the_same_name() {
        let handle = ActorHandle::default();
        let first = info(
            "timer",
            PrimitiveKind::Source,
            PrimitiveState::Configured,
            None,
        );
        let view = TopologyView::default().with_member(first.clone(), handle.clone());
        let Some(view) = view else {
            panic!("an empty view refused its first primitive");
        };
        assert_eq!(view.len(), 1);
        assert!(view.with_member(first, handle).is_none());
    }

    #[test]
    fn a_view_takes_a_status_only_for_a_primitive_it_holds() {
        let handle = ActorHandle::default();
        let configured = info("log", PrimitiveKind::Sink, PrimitiveState::Configured, None);
        let Some(view) = TopologyView::default().with_member(configured, handle) else {
            panic!("an empty view refused its first primitive");
        };

        let running = info(
            "log",
            PrimitiveKind::Sink,
            PrimitiveState::Running,
            Some(41),
        );
        let Some(updated) = view.with_status(&running) else {
            panic!("a view refused a report from a primitive it holds");
        };
        assert_eq!(updated.get("log").and_then(|i| i.pid), Some(41));
        // The published snapshot it was derived from is untouched.
        assert_eq!(view.get("log").and_then(|i| i.pid), None);

        let stranger = info(
            "ghost",
            PrimitiveKind::Sink,
            PrimitiveState::Running,
            Some(42),
        );
        assert!(view.with_status(&stranger).is_none());
    }

    #[test]
    fn a_view_names_the_running_children_of_each_kind() {
        let handle = ActorHandle::default();
        let members = [
            info(
                "log",
                PrimitiveKind::Sink,
                PrimitiveState::Running,
                Some(41),
            ),
            info("gone", PrimitiveKind::Sink, PrimitiveState::Stopped, None),
            info(
                "timer",
                PrimitiveKind::Source,
                PrimitiveState::Running,
                Some(43),
            ),
        ];
        let mut view = TopologyView::default();
        for member in members {
            let Some(next) = view.with_member(member, handle.clone()) else {
                panic!("a view refused a distinct primitive");
            };
            view = next;
        }

        assert_eq!(
            view.alive(PrimitiveKind::Sink),
            vec![("log".to_string(), 41)]
        );
        assert_eq!(view.alive(PrimitiveKind::Handler), Vec::new());
        let children = view.child_names_by_pid();
        assert_eq!(children.len(), 2);
        assert_eq!(children.get(&43).map(String::as_str), Some("timer"));

        // Readiness sees the tier in registration order: a stopped primitive
        // can no longer become ready, a running one is waited on until it is
        // confirmed.
        let confirmed = BTreeSet::from(["log".to_string()]);
        let tier = view.tier_members(PrimitiveKind::Sink, &confirmed);
        assert_eq!(
            tier.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["log", "gone"]
        );
        assert!(evaluate_tier(&tier).ready);
        let unconfirmed = view.tier_members(PrimitiveKind::Sink, &BTreeSet::new());
        assert_eq!(evaluate_tier(&unconfirmed).waiting_on, ["log"]);
    }

    // ========================================================================
    // The manager over real child processes
    // ========================================================================

    #[test]
    fn test_process_manager_creation() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager =
                ProcessManager::start(&mut runtime, PathBuf::from("/tmp/test.sock"), 8891).await;
            assert_eq!(manager.count(), 0);
        });
    }

    #[test]
    fn test_list_empty() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager =
                ProcessManager::start(&mut runtime, PathBuf::from("/tmp/test.sock"), 8891).await;
            assert!(manager.list_all().is_empty());
            assert!(manager.live_child_pids().is_empty());
        });
    }

    #[test]
    fn a_second_primitive_of_the_same_name_is_refused() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-duplicate-test.sock"),
                0,
            )
            .await;
            let twin = source_config("twin", "/bin/sleep", &["30"]);
            assert!(manager.register_source(&mut runtime, &twin).await.is_ok());
            assert!(matches!(
                manager.register_source(&mut runtime, &twin).await,
                Err(ProcessManagerError::AlreadyExists(name)) if name == "twin"
            ));
            assert_eq!(manager.count(), 1, "the refused twin was not registered");
            shut_down(&manager, &runtime).await;
        });
    }

    /// The defect behind Govcraft/emergent#40: every managed primitive reported
    /// `Configured` with no pid for the life of the engine.
    #[test]
    fn queries_report_the_live_state_of_each_primitive() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-issue-40-test.sock"),
                0,
            )
            .await;

            let alive = source_config("alive", "/bin/sleep", &["30"]);
            let one_shot = source_config("one-shot", "/bin/true", &[]);
            let crasher = source_config("crasher", "/bin/false", &[]);

            for config in [&alive, &one_shot, &crasher] {
                assert!(manager.register_source(&mut runtime, config).await.is_ok());
            }

            let running = wait_for(&manager, "alive", |i| i.state == PrimitiveState::Running).await;
            let Some(running) = running else {
                panic!(
                    "alive never reported Running: {:?}",
                    manager.get_info("alive")
                );
            };
            assert!(running.pid.is_some(), "a running primitive reports its pid");
            assert_eq!(running.error, None);

            let stopped =
                wait_for(&manager, "one-shot", |i| i.state == PrimitiveState::Stopped).await;
            let Some(stopped) = stopped else {
                panic!(
                    "one-shot never reported Stopped: {:?}",
                    manager.get_info("one-shot")
                );
            };
            assert_eq!(stopped.pid, None, "a stopped primitive has no pid");
            assert_eq!(stopped.error, None);

            let failed = wait_for(&manager, "crasher", |i| i.state == PrimitiveState::Failed).await;
            let Some(failed) = failed else {
                panic!(
                    "crasher never reported Failed: {:?}",
                    manager.get_info("crasher")
                );
            };
            assert_eq!(failed.pid, None);
            assert_eq!(failed.error.as_deref(), Some("Exited with status: 1"));

            // list_all agrees with the per-primitive query, since both read the
            // state the actors publish.
            let all = manager.list_all();
            assert_eq!(all.len(), 3);
            assert!(
                all.iter()
                    .any(|i| i.name == "alive" && i.state == PrimitiveState::Running)
            );

            shut_down(&manager, &runtime).await;

            let after_stop =
                wait_for(&manager, "alive", |i| i.state != PrimitiveState::Running).await;
            let Some(after_stop) = after_stop else {
                panic!("alive stayed Running after stop_all");
            };
            assert_ne!(after_stop.state, PrimitiveState::Running);
        });
    }

    /// Build a sink config for a real executable.
    fn sink_config(name: &str, path: &str, args: &[&str], subscribes: &[&str]) -> SinkConfig {
        SinkConfig {
            name: name.to_string(),
            path: PathBuf::from(path),
            args: args.iter().map(|a| (*a).to_string()).collect(),
            enabled: true,
            subscribes: subscribes.iter().map(|s| (*s).to_string()).collect(),
            env: HashMap::new(),
            unwrap_stdout: false,
            restart: RestartConfig::default(),
            durable: crate::config::DurableConfig::default(),
        }
    }

    /// `startup_ready_timeout_ms = 0` opts out of the wait entirely, which is
    /// the pre-0.10.10 behaviour minus the sleeps.
    #[test]
    fn a_zero_deadline_skips_the_wait() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-issue-66-zero.sock"),
                0,
            )
            .await;
            let mut readiness = StartupReadiness::unobserved(Duration::ZERO);

            let mute = sink_config("mute", "/bin/sleep", &["30"], &["burst.event"]);

            let started = Instant::now();
            assert!(
                manager
                    .start_all(&mut runtime, &[&mute], &[], &[], &mut readiness)
                    .await
                    .is_ok()
            );
            assert!(
                started.elapsed() < Duration::from_millis(500),
                "a zero deadline still waited: {:?}",
                started.elapsed()
            );

            shut_down(&manager, &runtime).await;
        });
    }

    /// Govcraft/emergent#66: the wait must be bounded. `/bin/sleep` never
    /// connects to the engine, so nothing will ever satisfy the tier and only
    /// the deadline can end it.
    #[test]
    fn a_primitive_that_never_connects_holds_its_tier_only_to_the_deadline() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-issue-66-deadline.sock"),
                0,
            )
            .await;
            let mut readiness = StartupReadiness::unobserved(Duration::from_millis(200));

            let mute = sink_config("mute", "/bin/sleep", &["30"], &["burst.event"]);

            let started = Instant::now();
            assert!(
                manager
                    .start_all(&mut runtime, &[&mute], &[], &[], &mut readiness)
                    .await
                    .is_ok()
            );
            let waited = started.elapsed();

            assert!(
                waited >= Duration::from_millis(200),
                "start_all returned before the deadline: {waited:?}"
            );
            assert!(
                waited < Duration::from_secs(2),
                "start_all overran the deadline: {waited:?}"
            );

            shut_down(&manager, &runtime).await;
        });
    }

    /// A sink that declares no subscriptions has nothing to be ready for, so
    /// its tier must not wait at all.
    #[test]
    fn a_tier_with_nothing_to_subscribe_does_not_wait() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-issue-66-nowait.sock"),
                0,
            )
            .await;
            let mut readiness = StartupReadiness::unobserved(Duration::from_secs(30));

            let quiet = sink_config("quiet", "/bin/sleep", &["30"], &[]);

            let started = Instant::now();
            assert!(
                manager
                    .start_all(&mut runtime, &[&quiet], &[], &[], &mut readiness)
                    .await
                    .is_ok()
            );
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "a tier with no subscribers waited: {:?}",
                started.elapsed()
            );

            shut_down(&manager, &runtime).await;
        });
    }

    /// A primitive that exits during the wait can never become ready, so it
    /// must release the tier instead of holding it to the deadline.
    #[test]
    fn a_primitive_that_exits_during_the_wait_releases_its_tier() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-issue-66-exits.sock"),
                0,
            )
            .await;
            let mut readiness = StartupReadiness::unobserved(Duration::from_secs(30));

            let gone = sink_config("gone", "/bin/true", &[], &["burst.event"]);

            let started = Instant::now();
            assert!(
                manager
                    .start_all(&mut runtime, &[&gone], &[], &[], &mut readiness)
                    .await
                    .is_ok()
            );
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "an exited primitive held its tier: {:?}",
                started.elapsed()
            );

            shut_down(&manager, &runtime).await;
        });
    }

    /// A subscribe the policy reported releases the tier at once, instead of
    /// the tier running to its deadline as it would with no signal at all.
    #[test]
    fn an_observed_subscribe_releases_its_tier() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-issue-66-observed.sock"),
                0,
            )
            .await;

            let (observer, signals) = StartupObserver::channel();
            let mut readiness = StartupReadiness {
                timeout: Duration::from_secs(30),
                signals: Some(signals),
            };

            // The policy reports the subscribe before the tier is waited on, which
            // is the ordering the channel exists to tolerate.
            observer.note_subscribe(
                ObservedSubscriber::Named("mute".to_string()),
                &["burst.event".to_string(), "system.shutdown".to_string()],
            );

            let mute = sink_config("mute", "/bin/sleep", &["30"], &["burst.event"]);

            let started = Instant::now();
            assert!(
                manager
                    .start_all(&mut runtime, &[&mute], &[], &[], &mut readiness)
                    .await
                    .is_ok()
            );
            let waited = started.elapsed();

            assert!(
                waited < Duration::from_secs(5),
                "the tier waited although its subscribe was observed: {waited:?}"
            );

            shut_down(&manager, &runtime).await;
        });
    }

    /// The discovery connection is not a subscription, so it must not release
    /// a tier that has not really subscribed.
    #[test]
    fn a_discovery_only_report_does_not_release_its_tier() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-issue-66-discovery.sock"),
                0,
            )
            .await;

            let (observer, signals) = StartupObserver::channel();
            let mut readiness = StartupReadiness {
                timeout: Duration::from_millis(200),
                signals: Some(signals),
            };
            observer.note_subscribe(
                ObservedSubscriber::Named("mute".to_string()),
                &[DISCOVERY_RESPONSE_TOPIC.to_string()],
            );

            let mute = sink_config("mute", "/bin/sleep", &["30"], &["burst.event"]);

            let started = Instant::now();
            assert!(
                manager
                    .start_all(&mut runtime, &[&mute], &[], &[], &mut readiness)
                    .await
                    .is_ok()
            );
            assert!(
                started.elapsed() >= Duration::from_millis(200),
                "a discovery-only report released the tier"
            );

            shut_down(&manager, &runtime).await;
        });
    }

    #[test]
    fn a_restarting_primitive_ends_failed_with_the_exhaustion_reason() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-issue-40-restart.sock"),
                0,
            )
            .await;

            let mut flapper = source_config("flapper", "/bin/false", &[]);
            flapper.restart = RestartConfig {
                restart: "on-failure".to_string(),
                restart_backoff_ms: 10,
                restart_max_backoff_ms: 20,
                restart_max_retries: 2,
                restart_window_ms: 60_000,
            };
            assert!(
                manager
                    .register_source(&mut runtime, &flapper)
                    .await
                    .is_ok()
            );

            let exhausted = wait_for(&manager, "flapper", |i| {
                i.error
                    .as_deref()
                    .is_some_and(|e| e.starts_with("Restarts exhausted"))
            })
            .await;
            let Some(exhausted) = exhausted else {
                panic!(
                    "flapper never reported exhaustion: {:?}",
                    manager.get_info("flapper")
                );
            };
            assert_eq!(exhausted.state, PrimitiveState::Failed);
            assert_eq!(exhausted.pid, None);

            shut_down(&manager, &runtime).await;
        });
    }

    /// Records the exits it is told about.
    #[derive(Default)]
    struct Exits(Mutex<Vec<(String, u32)>>);

    impl Exits {
        fn seen(&self) -> Vec<(String, u32)> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }
    }

    impl ChildExitObserver for Exits {
        fn on_child_exit(&self, name: &str, pid: u32) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((name.to_string(), pid));
        }
    }

    /// Whatever the engine vouched for under a child's name has to go when the
    /// child does, so the observer hears of every exit, under the pid that
    /// exited, by the time the topology shows the primitive as down.
    #[test]
    fn a_child_exit_is_reported_before_the_topology_shows_it() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let exits = Arc::new(Exits::default());
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-exit-observer-test.sock"),
                0,
            )
            .await
            .observing_child_exits(exits.clone());

            let alive = source_config("alive", "/bin/sleep", &["30"]);
            assert!(manager.register_source(&mut runtime, &alive).await.is_ok());
            let running = wait_for(&manager, "alive", |i| i.pid.is_some()).await;
            let Some(pid) = running.and_then(|info| info.pid) else {
                panic!("alive never reported a pid");
            };
            assert_eq!(
                manager.live_child_pids().get(&pid).map(String::as_str),
                Some("alive"),
                "the child table names a running child"
            );
            assert!(exits.seen().is_empty());

            shut_down(&manager, &runtime).await;

            assert!(
                wait_for(&manager, "alive", |i| i.pid.is_none())
                    .await
                    .is_some()
            );
            assert_eq!(exits.seen(), vec![("alive".to_string(), pid)]);
            assert!(manager.live_child_pids().is_empty());
        });
    }

    /// A restart backoff must not hold the primitive's mailbox. Up to engine
    /// 0.18 the backoff was a sleep inside the exit handler, so a stop request
    /// sent during it sat unread until the backoff ended, and shutdown waited
    /// on it.
    #[test]
    fn a_stop_during_a_restart_backoff_is_honoured_at_once() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-backoff-stop-test.sock"),
                0,
            )
            .await;

            let mut flapper = source_config("flapper", "/bin/false", &[]);
            flapper.restart = RestartConfig {
                restart: "on-failure".to_string(),
                restart_backoff_ms: 60_000,
                restart_max_backoff_ms: 60_000,
                restart_max_retries: 5,
                restart_window_ms: 600_000,
            };
            assert!(
                manager
                    .register_source(&mut runtime, &flapper)
                    .await
                    .is_ok()
            );

            // The first child has exited and the restart is waiting out its
            // minute: `starting`, with no pid.
            let backing_off = wait_for(&manager, "flapper", |i| {
                i.state == PrimitiveState::Starting && i.pid.is_none()
            })
            .await;
            assert!(backing_off.is_some(), "flapper never entered its backoff");

            let started = Instant::now();
            shut_down(&manager, &runtime).await;
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "shutdown waited on the backoff: {:?}",
                started.elapsed()
            );
            assert!(
                manager.live_child_pids().is_empty(),
                "the cancelled restart did not spawn a child"
            );
        });
    }

    /// A shutdown that starts while children are still being forked has to see
    /// every one of them. A child missing from the snapshot is never waited
    /// for or escalated against, and its tier is reported drained around it.
    #[test]
    fn an_announced_shutdown_sees_children_that_were_still_spawning() {
        engine_test(async {
            let mut runtime = ActonApp::launch_async().await;
            let manager = ProcessManager::start(
                &mut runtime,
                PathBuf::from("/tmp/emergent-announce-barrier-test.sock"),
                0,
            )
            .await;
            for n in 0..8 {
                let source = source_config(&format!("fresh_{n}"), "/bin/sleep", &["30"]);
                assert!(manager.register_source(&mut runtime, &source).await.is_ok());
            }

            manager.announce_shutdown().await;
            let announced = manager.live_child_pids();
            runtime::time::sleep(Duration::from_millis(200)).await;
            let settled = manager.live_child_pids();

            shut_down(&manager, &runtime).await;
            assert_eq!(announced, settled, "a child appeared after the barrier");
        });
    }
}
