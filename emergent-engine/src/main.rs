//! Emergent Engine - Event-based workflow platform.
//!
//! This is the main entry point for the Emergent engine, which:
//! - Loads configuration from TOML
//! - Initializes the event store (JSON logs + SQLite)
//! - Starts the IPC server for client connections
//! - Manages Source, Handler, and Sink processes via actors
//! - Handles graceful shutdown

use acton_reactive::ipc::{IpcPushNotification, SubscriptionManager};
use acton_reactive::prelude::*;
use acton_reactive::runtime::mpsc;
use acton_reactive::runtime::sync::oneshot;
use acton_reactive::runtime::task::spawn_blocking;
use anyhow::{Context, Result};
use axum::{Json, Router, routing::get};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::writer::BoxMakeWriter;

use emergent_engine::scaffold;

/// Emergent Engine - Event-based workflow platform
#[derive(Parser, Debug)]
#[command(name = "emergent")]
#[command(version, about, long_about = None)]
#[command(after_long_help = "\
Examples:
  # Initialize a new config file
  emergent init

  # Initialize with a custom engine name
  emergent init --name my-pipeline

  # Start the engine with a config file
  emergent --config ./config/emergent.toml

  # Start with verbose logging
  emergent --config ./config/emergent.toml --verbose

  # Start in a container, logging to stdout instead of emergent.log
  emergent --config /etc/emergent/emergent.toml --log-stdout

  # Check a config without starting anything
  emergent validate --config ./config/emergent.toml

  # Check it on a host where the primitives are not installed, as JSON
  emergent validate --config ./emergent.toml --skip-path-check --json

  # Scaffold a new primitive (interactive wizard)
  emergent scaffold

  # Scaffold a Rust handler non-interactively
  emergent scaffold -t handler -n my_filter -l rust -S timer.tick -p timer.filtered

  # List available marketplace primitives
  emergent marketplace list

  # Install a marketplace primitive
  emergent marketplace install http-source

  # Install multiple marketplace primitives at once
  emergent marketplace install exec-source exec-handler exec-sink
")]
struct Args {
    /// Path to configuration file
    #[arg(
        short,
        long,
        value_name = "FILE",
        global = true,
        help_heading = "Global Options"
    )]
    config: Option<PathBuf>,

    /// Override the socket path from config
    #[arg(
        short,
        long,
        value_name = "PATH",
        global = true,
        help_heading = "Global Options"
    )]
    socket: Option<PathBuf>,

    /// Run in verbose mode (debug logging)
    #[arg(short, long, global = true, help_heading = "Global Options")]
    verbose: bool,

    /// Send logs to stdout for containers and supervisors. The default log
    /// file is ~/.local/share/emergent/{name}/emergent.log on Linux.
    /// EMERGENT_LOG_STDOUT=1 also enables stdout logging.
    #[arg(long)]
    log_stdout: bool,

    /// Subcommand to run
    #[command(subcommand)]
    command: Option<Command>,
}

/// Available subcommands
#[derive(Subcommand, Debug)]
enum Command {
    /// Initialize a new emergent.toml configuration file
    Init(emergent_engine::init::InitArgs),
    /// Generate a new primitive (source, handler, or sink)
    Scaffold(scaffold::cli::ScaffoldArgs),
    /// Manage marketplace primitives
    Marketplace(emergent_engine::marketplace::MarketplaceArgs),
    /// Update emergent to the latest release
    Update(emergent_engine::update::UpdateArgs),
    /// Check a configuration with the engine's startup checks, without starting it
    Validate(ValidateArgs),
}

/// Arguments for `emergent validate`.
///
/// The file comes from the global `--config`, then `./emergent.toml`, then the
/// XDG config directory, exactly as when starting the engine.
#[derive(clap::Args, Debug)]
#[command(after_long_help = "\
Runs the checks the engine runs before it spawns anything: the TOML schema
(unknown keys are errors), primitive names, duplicate names, restart policies,
subscription topics, [engine].api_allowed_hosts, that every enabled primitive's
path exists, and that the IPC connection limit covers every enabled primitive.
Every problem is reported, not only the first. Exits 0 when the engine would
start and 1 when it would not.

--json prints {\"ok\", \"engine_version\", \"errors\", \"warnings\"}, where each
issue has a \"code\", a \"message\" and, when it has one, a \"path\" such as
\"sinks[2].publishes\".")]
struct ValidateArgs {
    /// Print the result as JSON on stdout
    #[arg(long)]
    json: bool,

    /// Do not check that each enabled primitive's path exists, for a host
    /// where the primitives are installed elsewhere
    #[arg(long)]
    skip_path_check: bool,
}

use emergent_engine::agent_identity::{
    AgentAuthenticate, AgentChallenge, AgentReply, attributed_message,
};
use emergent_engine::api_host::{describe_allowed_hosts, guard_host};
use emergent_engine::config::{ConfigError, ConfigIssue, EmergentConfig, IssueCode, PathCheck};
use emergent_engine::declarations::{RejectionEvents, RejectionReport};
use emergent_engine::durable::{Deliveries, DeliveryReply, DeliveryRequest, FollowUp, ring};
use emergent_engine::event_store::{EventStore, EventStoreError, JsonEventLog, SqliteEventStore};
use emergent_engine::ipc_identity::{
    AncestryResolver, ConnectionRegistry, SpawnedChildren, ancestry_available,
};
use emergent_engine::ipc_policy::{
    EnginePolicy, Observers, PolicyObserver, UnmanagedNames, policy_is_needed,
};
use emergent_engine::logging::{LOG_STDOUT_ENV, LogDestination, log_destination};
use emergent_engine::messages::{EmergentMessage, Timestamp};
use emergent_engine::preflight::{self, Findings, ValidationReport};
use emergent_engine::primitive_actor::IpcSystemEvent;
use emergent_engine::process_manager::{ProcessManager, ShutdownTimings, StartupReadiness};
use emergent_engine::publish_reply::should_reply;
use emergent_engine::readiness::StartupObserver;
use emergent_engine::replay::{EventReplay, ReplayReply};
use emergent_engine::retention;
use emergent_engine::runtime::EngineRuntime;
use emergent_engine::topology::build_topology_payload;

// ============================================================================
// IPC Message Registration
// ============================================================================

/// Register EmergentMessage for IPC.
///
/// This allows external clients to send and receive messages through the broker.
#[acton_message(ipc)]
struct IpcEmergentMessage {
    /// The wrapped emergent message.
    inner: EmergentMessage,
}

/// Acknowledgment reply sent back to publishers using request-response mode.
///
/// When a client publishes with `expects_reply: true`, the broker sends this
/// back after storing and forwarding the message, providing backpressure.
#[acton_message]
struct PublishAck;

/// Send the broker's `PublishAck` if anybody other than the broker is waiting
/// for it.
///
/// acton addresses a fire-and-forget publish's reply at the recipient itself,
/// so replying unconditionally posts an ack into the broker's own bounded inbox
/// for every publish. See [`emergent_engine::publish_reply::should_reply`].
fn ack_publish(reply_envelope: &OutboundEnvelope) {
    let recipient = reply_envelope
        .recipient()
        .as_ref()
        .map(MessageAddress::name);
    if should_reply(reply_envelope.reply_to().name(), recipient) {
        let _ = reply_envelope.reply(PublishAck);
    }
}

impl From<EmergentMessage> for IpcEmergentMessage {
    fn from(msg: EmergentMessage) -> Self {
        Self { inner: msg }
    }
}

impl From<IpcEmergentMessage> for EmergentMessage {
    fn from(msg: IpcEmergentMessage) -> Self {
        msg.inner
    }
}

/// Payload for subscriptions response messages.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct SubscriptionsResponsePayload {
    /// The message types this primitive should subscribe to.
    subscribes: Vec<String>,
}

// ============================================================================
// Engine State
// ============================================================================

/// Internal state for the message broker actor.
#[derive(Default, Debug)]
struct MessageBrokerState {
    /// Count of messages processed.
    message_count: u64,
    /// Who holds which durable delivery, and who is waiting for one.
    deliveries: Deliveries,
    /// The next look at delivery deadlines, and when it is due in Unix ms.
    sweep: Option<(u64, ScheduledSend)>,
}

/// Tells the broker that a delivery deadline or a retry has come due.
#[acton_message]
struct SweepDeliveries;

/// The clock delivery deadlines are kept in. They outlive the process, so
/// they cannot be monotonic instants.
fn now_ms() -> u64 {
    Timestamp::now().as_millis()
}

/// Forward dead letters, ring subscribers and arm the next deadline.
fn follow_up_deliveries(
    broker: &mut MessageBrokerState,
    handle: &ActorHandle,
    store: &EventStoreWrapper,
    subscribers: &SubscriptionManager,
    follow_up: FollowUp,
) {
    for message in follow_up.dead {
        warn!(
            message_id = %message.payload["message_id"],
            "'{}' did not process an event after {} deliveries: {}",
            message.payload["primitive"], message.payload["deliveries"], message.payload["reason"]
        );
        store.append_log(&message);
        subscribers.forward_to_subscribers(&IpcPushNotification::new(
            message.message_type.to_string(),
            Some(message.source.to_string()),
            serde_json::to_value(&message).unwrap_or_default(),
        ));
    }
    for name in follow_up.ring {
        subscribers.forward_to_subscribers(&ring(&name));
    }
    if let Some(at) = follow_up.wake_at
        && broker.sweep.as_ref().is_none_or(|(due, _)| at < *due)
    {
        if let Some((_, earlier)) = broker.sweep.take() {
            earlier.cancel();
        }
        let delay = Duration::from_millis(at.saturating_sub(now_ms()));
        broker.sweep = Some((at, handle.send_after(SweepDeliveries, delay)));
    }
}

/// Event store wrapper for async operations.
struct EventStoreWrapper {
    json_log: Option<JsonEventLog>,
    sqlite: SqliteEventStore,
}

impl EventStoreWrapper {
    fn store(&self, message: &EmergentMessage) -> Result<(), EventStoreError> {
        self.store_ingress(message, None)
    }

    fn store_ingress(
        &self,
        message: &EmergentMessage,
        ctx: Option<&acton_reactive::ipc::IpcConnectionContext>,
    ) -> Result<(), EventStoreError> {
        self.mirror(self.sqlite.store_ingress(message, ctx), |log| {
            log.store(message)
        })
    }

    /// Return the live notification with a local link only after SQLite commits.
    fn record_rejection(&self, events: RejectionEvents) -> Option<EmergentMessage> {
        let stored = self.mirror(self.sqlite.store_rejection(&events), |log| {
            log.store_rejection(&events)
        });
        let mut message = events.into_report();
        if let Err(e) = stored {
            error!(report_id = %message.id, "Failed to store rejection evidence: {e}");
            if matches!(e, EventStoreError::ProtectedId) {
                return None;
            }
            // Keep the alert and the submitted IDs. A best-effort log copy
            // does not imply that the sink can look up the attempt in SQLite.
            message.causation_id = None;
        }
        Some(message)
    }

    fn mirror(
        &self,
        primary: Result<(), EventStoreError>,
        append: impl FnOnce(&JsonEventLog) -> Result<(), EventStoreError>,
    ) -> Result<(), EventStoreError> {
        // Suppress conflicting IDs in both stores.
        if matches!(primary, Err(EventStoreError::ProtectedId)) {
            return primary;
        }
        // A failing replica must never suppress the primary write (or vice versa).
        if let Some(log) = &self.json_log
            && let Err(e) = append(log)
        {
            error!("Failed to append JSON event log: {e}");
        }
        primary
    }

    /// Mirror an event the SQLite store has already committed.
    fn append_log(&self, message: &EmergentMessage) {
        let _ = self.mirror(Ok(()), |log| log.store(message));
    }

    fn flush(&self) -> Result<(), EventStoreError> {
        if let Some(log) = &self.json_log
            && let Err(e) = log.flush()
        {
            error!("Failed to flush JSON event log: {e}");
        }
        self.sqlite.flush()
    }
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Persist the local evidence, then forward only `system.error.<name>`.
///
/// Dispatched straight to the subscription manager rather than broadcast
/// through the broker, because the broker is what just refused a message:
/// sending the report back through it would put the report on the path being
/// reported on. The event is the engine's own, with the engine as its source,
/// so the publish check never sees it and a rejection cannot cascade.
fn report_rejection(
    event_store: &EventStoreWrapper,
    sub_mgr: &SubscriptionManager,
    report: &RejectionReport,
) {
    let events = match report.events() {
        Ok(events) => events,
        Err(e) => {
            warn!(
                primitive = %report.primitive,
                error = %e,
                "Rejection could not be reported: the primitive name does not form a message type"
            );
            return;
        }
    };

    let Some(message) = event_store.record_rejection(events) else {
        return;
    };
    let notification = IpcPushNotification::new(
        message.message_type.to_string(),
        Some(message.source.to_string()),
        serde_json::to_value(message).unwrap_or_default(),
    );
    sub_mgr.forward_to_subscribers(&notification);
}

/// Initialize the event stores based on configuration.
fn init_event_stores(config: &EmergentConfig) -> Result<EventStoreWrapper> {
    let policy = &config.event_store;
    let json_log = if policy.json_log {
        info!(
            "Initializing JSON event log at {}",
            policy.json_log_dir.display()
        );
        Some(JsonEventLog::new(&policy.json_log_dir).context("Failed to create JSON event log")?)
    } else {
        info!("JSON event log disabled");
        None
    };

    info!(
        "Initializing SQLite event store at {}",
        policy.sqlite_path.display()
    );
    // With JSONL disabled the XDG parent may not have been created yet.
    if let Some(parent) = policy.sqlite_path.parent() {
        std::fs::create_dir_all(parent).context("Failed to create SQLite event store directory")?;
    }
    let sqlite = SqliteEventStore::new(&policy.sqlite_path)
        .context("Failed to create SQLite event store")?;
    Ok(EventStoreWrapper { json_log, sqlite })
}

fn next_pass(report: &retention::PruneReport, interval: Duration) -> Duration {
    // A failure in one store must not stall catch-up in the other.
    if report.more {
        interval.min(Duration::from_millis(50))
    } else if !report.errors.is_empty() {
        interval.min(Duration::from_secs(5))
    } else {
        interval
    }
}

/// Tells the checkpoint actor that the event store's write-ahead log has grown
/// long enough to be copied into the database.
#[acton_message]
struct CheckpointWal;

/// The actor that checkpoints the event store off the broker's path.
///
/// The broker is the store's only writer, so a checkpoint run inside a commit
/// is a published message that waits for two fsyncs before it is forwarded.
/// The store asks this actor instead, which runs the checkpoint from the
/// store's second connection on the blocking pool. See
/// `event_store/sqlite/checkpoint.rs` for when it asks and what bounds the log
/// when this actor cannot keep up.
#[derive(Default, Debug)]
struct WalCheckpointer;

/// Start the checkpoint actor and have the store send it its requests.
async fn start_wal_checkpointer(
    runtime: &mut ActorRuntime,
    event_store: &Arc<EventStoreWrapper>,
) -> ActorHandle {
    let mut actor = runtime.new_actor_with_name::<WalCheckpointer>("wal_checkpointer".to_string());
    let store = event_store.clone();
    actor.mutate_on::<CheckpointWal>(move |_, _| {
        let store = store.clone();
        // Awaited in the handler on purpose: checkpoints run one at a time,
        // and a stop waits for the one in flight before the shutdown flush.
        Reply::pending(async move {
            match spawn_blocking(move || store.sqlite.checkpoint()).await {
                Ok(Ok(Some(done))) => debug!(
                    log_pages = done.log_pages,
                    checkpointed_pages = done.checkpointed_pages,
                    "Event store checkpoint"
                ),
                // The writer got there first.
                Ok(Ok(None)) => {}
                Ok(Err(e)) => warn!("Event store checkpoint failed: {e}"),
                Err(e) => warn!("Event store checkpoint did not run: {e}"),
            }
        })
    });
    let handle = actor.start().await;

    let checkpointer = handle.clone();
    event_store.sqlite.on_checkpoint_due(move || {
        // Called inside a commit on the broker's thread, so only schedule the
        // delivery. A request the stopped actor never takes is harmless: the
        // writer checkpoints for itself once the log reaches its bound.
        let _ = checkpointer
            .create_envelope(Some(checkpointer.reply_address()))
            .reply(CheckpointWal);
    });
    handle
}

/// Tells the retention actor to run one maintenance pass.
#[acton_message]
struct RunRetentionPass;

/// The outcome of a pass, sent by the retention actor to itself.
///
/// A pass runs on the blocking pool, so its result comes back as a message.
/// `maintenance` is `None` when the pass panicked and took its state with it.
#[acton_message]
struct RetentionPassFinished {
    maintenance: Option<retention::Maintenance>,
    delay: Duration,
}

/// The actor that prunes the event store on a schedule.
///
/// It owns the maintenance state and holds it between passes. A pass takes the
/// state with it and brings it back, and the next pass is scheduled only then,
/// so two passes cannot overlap. Stopping the actor cancels the timer and
/// waits for a pass already in flight, which lets its transaction finish.
#[derive(Default, Debug)]
struct Retention {
    maintenance: retention::Maintenance,
}

/// Run the startup pass, then start the actor that runs every later one.
async fn start_retention(
    runtime: &mut ActorRuntime,
    event_store: &Arc<EventStoreWrapper>,
    config: &EmergentConfig,
) -> Option<ActorHandle> {
    let policy = config.event_store.clone();
    let Some(interval) = policy.interval() else {
        info!("Event retention disabled (retention_days = 0): nothing is pruned");
        return None;
    };
    info!(window = ?policy.window(), max_size = ?policy.max_size, json_log_max_size = ?policy.log_budget(), ?interval, "Event retention enabled");
    let store = event_store.clone();
    let mut wal = policy.sqlite_path.as_os_str().to_owned();
    wal.push("-wal");
    let run = move |mut maintenance: retention::Maintenance| {
        let now = chrono::Utc::now();
        let report = maintenance.run(&store.sqlite, store.json_log.as_ref(), &policy, now);
        let delay = next_pass(&report, interval);
        for error in &report.errors {
            warn!(?delay, "Event retention failed, retrying: {error}");
        }
        info!(
            at_ms = now.timestamp_millis(),
            complete = report.errors.is_empty() && !report.more,
            events_deleted = report.events_deleted,
            files_deleted = report.files_deleted.len(),
            retained_bytes = ?report.retained_bytes,
            database_bytes = ?std::fs::metadata(&policy.sqlite_path).ok().map(|file| file.len()),
            wal_bytes = ?std::fs::metadata(&wal).ok().map(|file| file.len()),
            sealed_log_bytes = report.log_bytes,
            pressure = report.storage_pressure,
            "Event retention pass"
        );
        (maintenance, delay)
    };

    // Run one bounded pass before producers start.
    let (maintenance, delay) = run(retention::Maintenance::default());

    let mut actor = runtime.new_actor_with_name::<Retention>("retention".to_string());
    actor.model.maintenance = maintenance;
    actor
        .mutate_on::<RunRetentionPass>(move |actor, _| {
            let maintenance = std::mem::take(&mut actor.model.maintenance);
            let pass = run.clone();
            let me = actor.handle().clone();
            // Awaited in the handler on purpose: the mailbox is held for the
            // length of the pass, so a stop waits for it instead of abandoning
            // a transaction halfway.
            Reply::pending(async move {
                let finished = match spawn_blocking(move || pass(maintenance)).await {
                    Ok((maintenance, delay)) => RetentionPassFinished {
                        maintenance: Some(maintenance),
                        delay,
                    },
                    Err(e) => {
                        warn!("Retention pass failed: {e}");
                        RetentionPassFinished {
                            maintenance: None,
                            delay: interval.min(Duration::from_secs(5)),
                        }
                    }
                };
                me.send(finished).await;
            })
        })
        .mutate_on::<RetentionPassFinished>(|actor, envelope| {
            let finished = envelope.message();
            if let Some(maintenance) = &finished.maintenance {
                actor.model.maintenance = maintenance.clone();
            }
            // Fire and forget: the schedule ends with the actor.
            let _ = actor.handle().send_after(RunRetentionPass, finished.delay);
            Reply::ready()
        });
    let handle = actor.start().await;
    let _ = handle.send_after(RunRetentionPass, delay);
    Some(handle)
}

/// Find the configuration file: the given path, else `./emergent.toml`, else
/// the XDG config directory.
fn resolve_config_path(path: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = path {
        if !p.exists() {
            anyhow::bail!(
                "Configuration file not found: {}\n\n\
                 To get started, create a config file:\n  \
                 emergent init\n  \
                 emergent --config path/to/emergent.toml",
                p.display()
            );
        }
        return Ok(p);
    }

    // Check for config in current directory first
    let local = PathBuf::from("emergent.toml");
    if local.exists() {
        return Ok(local);
    }
    if let Some(dirs) = directories::ProjectDirs::from("ai", "govcraft", "emergent") {
        let xdg_config = dirs.config_dir().join("emergent.toml");
        if xdg_config.exists() {
            return Ok(xdg_config);
        }
        anyhow::bail!(
            "No configuration file found.\n\n\
             Searched:\n  \
             ./emergent.toml\n  \
             {}\n\n\
             To get started, create a config file:\n  \
             emergent init\n  \
             emergent --config path/to/emergent.toml",
            xdg_config.display()
        );
    }
    anyhow::bail!(
        "No configuration file found.\n\n\
         Searched:\n  \
         ./emergent.toml\n\n\
         To get started, create a config file:\n  \
         emergent init\n  \
         emergent --config path/to/emergent.toml"
    );
}

/// Refuse to start on the first pre-flight error, returning the warnings
/// otherwise.
///
/// The checks are the ones `emergent validate` runs, through the same
/// [`preflight::preflight`] call; startup names the first problem and points
/// at `validate` when there are more.
fn refuse_on_errors(findings: Findings, config_path: &Path) -> Result<Vec<ConfigIssue>> {
    let more = findings.errors.len().saturating_sub(1);
    findings.into_result().map_err(|e| {
        let context = if more > 0 {
            format!(
                "Failed to load {path} ({more} more problem(s): run `emergent validate --config {path}` to list them all)",
                path = config_path.display()
            )
        } else {
            format!("Failed to load {}", config_path.display())
        };
        anyhow::Error::new(e).context(context)
    })
}

/// Check for a stale socket file and clean it up if no listener is active.
///
/// After an unclean shutdown (kill -9, OOM, crash), the Unix socket file may
/// remain on disk. This function detects whether the socket is stale by
/// attempting a connection with a timeout:
///
/// - If the socket file does not exist, returns `Ok(())`.
/// - If a connection succeeds, another engine instance is running -- returns an error.
/// - If the connection fails or times out, the socket is stale and is removed.
async fn check_and_cleanup_stale_socket(socket_path: &Path) -> Result<()> {
    if !socket_path.exists() {
        return Ok(());
    }

    // A live listener answers at once. The timeout covers one that is alive
    // but not accepting, which reads as stale.
    let alive = runtime::time::timeout(
        Duration::from_secs(2),
        acton_reactive::ipc::socket_is_alive(socket_path),
    )
    .await
    .unwrap_or(false);

    if alive {
        anyhow::bail!(
            "Another engine instance is already running (socket: {})\n\n\
             If this is unexpected, stop the other instance first, or remove the \
             socket manually:\n  rm {}",
            socket_path.display(),
            socket_path.display()
        );
    }

    // Connection refused or timed out -- stale socket from a previous crash
    warn!(
        "Detected stale socket from a previous unclean shutdown: {}",
        socket_path.display()
    );
    std::fs::remove_file(socket_path).with_context(|| {
        format!(
            "Failed to remove stale socket file: {}",
            socket_path.display()
        )
    })?;
    info!("Removed stale socket, proceeding with startup");

    Ok(())
}

/// Run `emergent validate` and return the process exit code.
///
/// Reads the file with [`EmergentConfig::read`] and checks it with
/// [`preflight::preflight`], which is what startup does, so a config that
/// passes here is one the engine will start (the socket and the event store
/// aside, which are only known by trying).
fn run_validate(config: Option<PathBuf>, args: &ValidateArgs) -> Result<i32> {
    let paths = if args.skip_path_check {
        PathCheck::Skip
    } else {
        PathCheck::Check
    };

    let (display_path, report) = match resolve_config_path(config) {
        Err(e) => (
            PathBuf::from("emergent.toml"),
            ValidationReport::failed(ConfigIssue::new(
                IssueCode::ConfigNotFound,
                format!("{e:#}"),
            )),
        ),
        Ok(path) => {
            let report = match std::fs::read_to_string(&path) {
                Err(e) => ValidationReport::failed(preflight::load_issue(
                    &ConfigError::ReadError(e),
                    None,
                )),
                Ok(text) => match EmergentConfig::parse_unchecked(&text) {
                    Err(e) => ValidationReport::failed(preflight::load_issue(&e, Some(&text))),
                    Ok(config) => {
                        let max_connections = preflight::effective_max_connections(&config);
                        ValidationReport::from_findings(preflight::preflight(
                            &config,
                            max_connections,
                            paths,
                        ))
                    }
                },
            };
            (path, report)
        }
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", report.to_human(&display_path));
    }
    Ok(report.exit_code())
}

// ============================================================================
// Main
// ============================================================================

fn main() -> Result<()> {
    // Parse command-line arguments
    let args = Args::parse();

    // Subcommands log at info level. validate keeps stdout for its result, so
    // its log lines go to stderr.
    if let Some(command) = &args.command {
        let subscriber =
            tracing_subscriber::fmt().with_env_filter(EnvFilter::new("info,acton_reactive=off"));
        if matches!(command, Command::Validate(_)) {
            subscriber.with_writer(std::io::stderr).init();
        } else {
            subscriber.init();
        }
    }

    // validate is synchronous and ends in an exit code, so it never needs the
    // runtime.
    if let Some(Command::Validate(validate_args)) = &args.command {
        let code = run_validate(args.config, validate_args)?;
        std::process::exit(code);
    }

    // Acton schedules the engine; a Tokio reactor rides along for the HTTP
    // API, downloads, child processes and signals.
    let runtime = EngineRuntime::new().context("Failed to start the engine runtime")?;
    runtime.block_on(run(args))
}

/// Run a subcommand, or the engine itself when there is none.
async fn run(args: Args) -> Result<()> {
    match args.command {
        Some(Command::Init(init_args)) => Ok(emergent_engine::init::execute(init_args).await?),
        Some(Command::Scaffold(scaffold_args)) => Ok(scaffold::run_scaffold(scaffold_args).await?),
        Some(Command::Marketplace(marketplace_args)) => {
            Ok(emergent_engine::marketplace::execute(marketplace_args).await?)
        }
        Some(Command::Update(update_args)) => {
            Ok(emergent_engine::update::execute(update_args).await?)
        }
        // Answered in `main`, before the runtime exists.
        Some(Command::Validate(_)) => Ok(()),
        None => run_engine(args).await,
    }
}

/// Start the engine, run until a shutdown signal, and tear it down in order.
async fn run_engine(args: Args) -> Result<()> {
    // Load configuration (before tracing init so we know the engine name)
    let config_path = resolve_config_path(args.config).context("Failed to load configuration")?;
    let mut config = EmergentConfig::read(&config_path)
        .with_context(|| format!("Failed to load {}", config_path.display()))
        .context("Failed to load configuration")?;

    // Override socket path if specified
    if let Some(socket) = args.socket {
        config.engine.socket_path = socket.display().to_string();
    }
    let socket_path = config.socket_path();

    // Resolve the IPC configuration now: the connection limit it settles on is
    // one of the pre-flight checks.
    let ipc_config = preflight::listener_config(&socket_path, &config.engine);
    let max_connections = ipc_config.limits.max_connections;

    // Refuse a config the engine cannot run before anything is created: the
    // same checks `emergent validate` runs, through the same call. The
    // capacity check sees the limit acton actually resolved, not just the one
    // written in emergent.toml; without it the primitives that lose the race
    // to the accept semaphore are dropped silently, and the engine reports
    // them as running.
    let warnings = refuse_on_errors(
        preflight::preflight(&config, max_connections, PathCheck::Check),
        &config_path,
    )
    .context("Failed to load configuration")?;

    let agent_policy = config.agent_policy().map_err(ConfigIssue::into_error)?;

    // Initialize tracing
    // --verbose: log to the terminal
    // --log-stdout or EMERGENT_LOG_STDOUT=1: log to stdout, for containers
    // default: log to file at ~/.local/share/emergent/<engine-name>/emergent.log
    let log_level = "info,acton_reactive=off";
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(log_level));
    let log_stdout_env = std::env::var(LOG_STDOUT_ENV).ok();

    match log_destination(args.verbose, args.log_stdout, log_stdout_env.as_deref()) {
        LogDestination::Terminal => {
            tracing_subscriber::fmt().with_env_filter(env_filter).init();
        }
        LogDestination::Stdout => {
            use std::io::IsTerminal;
            tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_writer(std::io::stdout)
                .with_ansi(std::io::stdout().is_terminal())
                .init();
        }
        LogDestination::File => {
            let log_dir = directories::ProjectDirs::from("ai", "govcraft", "emergent")
                .map(|dirs| dirs.data_dir().join(&config.engine.name))
                .unwrap_or_else(|| PathBuf::from("."));
            let _ = std::fs::create_dir_all(&log_dir);
            let log_file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_dir.join("emergent.log"));
            // Without a writable log file, log to stderr rather than lose the logs
            let writer = match log_file {
                Ok(file) => BoxMakeWriter::new(std::sync::Mutex::new(file)),
                Err(e) => {
                    eprintln!(
                        "Cannot open {}: {e}. Logging to stderr instead.",
                        log_dir.join("emergent.log").display()
                    );
                    BoxMakeWriter::new(std::io::stderr)
                }
            };
            tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_writer(writer)
                .with_ansi(false)
                .init();
        }
    }

    info!("Loaded configuration from {}", config_path.display());
    info!("Engine name: {}", config.engine.name);

    // Pre-flight warnings, such as the inert wire_format key
    for warning in &warnings {
        warn!("{}", warning.message);
    }

    info!("Socket path: {}", socket_path.display());
    info!(
        "IPC connection limit: {} ({} enabled primitive(s) plus {} reserved)",
        max_connections,
        config.enabled_primitive_count(),
        emergent_engine::config::RESERVED_IPC_CONNECTIONS
    );

    if ipc_config.rate_limit.enabled {
        info!(
            "IPC requests per connection: {} per second, burst {}",
            ipc_config.rate_limit.requests_per_second, ipc_config.rate_limit.burst_size
        );
    } else {
        info!("IPC rate limiting disabled in Acton configuration");
    }

    // Check for stale socket from a previous unclean shutdown
    check_and_cleanup_stale_socket(&socket_path)
        .await
        .context("Socket pre-flight check failed")?;

    // Initialize event stores
    let mut event_store = init_event_stores(&config)?;
    let replay = config
        .replay_policy()
        .map_err(ConfigIssue::into_error)?
        .map(|policy| policy.open(&mut event_store.sqlite))
        .transpose()
        .context("Failed to initialize event replay")?;
    let durable = config.durable_subscriptions();
    let backlogs = event_store
        .sqlite
        .enable_durable(durable.clone())
        .context("Failed to initialize durable subscriptions")?;
    for backlog in backlogs {
        if backlog.waiting > 0 {
            info!(
                "{} event(s) waiting for durable primitive '{}'",
                backlog.waiting, backlog.name
            );
        }
        if backlog.parked > 0 {
            warn!(
                "{} undelivered event(s) are held for '{}', which no longer has a durable \
                 subscription to them. They are kept and delivered if it does again",
                backlog.parked, backlog.name
            );
        }
    }
    let event_store = Arc::new(event_store);

    // Initialize process manager.
    //
    // The connection registry has to exist first: the policy that feeds it is
    // an argument to starting the listener, and the process manager is what
    // tells it a child has died. It gets the listener to revoke through once
    // that listener exists.
    let connections = Arc::new(ConnectionRegistry::new());

    // Launch the acton runtime
    let mut runtime = ActonApp::launch_async().await;

    let wal_checkpointer = start_wal_checkpointer(&mut runtime, &event_store).await;
    let retention = start_retention(&mut runtime, &event_store, &config).await;

    let process_manager =
        ProcessManager::start(&mut runtime, socket_path.clone(), config.engine.api_port)
            .await
            .observing_child_exits(connections.clone());

    // Register IPC message types
    let registry = runtime.ipc_registry();
    registry.register::<IpcEmergentMessage>("EmergentMessage");
    registry.register::<IpcSystemEvent>("SystemEvent");
    if replay.is_some() {
        registry.register::<EventReplay>(EventReplay::NAME);
        registry.register::<ReplayReply>("ReplayReply");
    }
    if !durable.is_empty() {
        registry.register::<DeliveryRequest>(DeliveryRequest::NAME);
        registry.register::<DeliveryReply>("DeliveryReply");
    }
    if agent_policy.is_some() {
        registry.register::<AgentChallenge>("AgentChallenge");
        registry.register::<AgentAuthenticate>("AgentAuthenticate");
        registry.register::<AgentReply>("AgentReply");
    }
    info!("Registered {} IPC message type(s)", registry.len());

    // Build the declaration table before the listener, because the security
    // policy that enforces it has to be installed as the listener starts.
    let declarations = Arc::new(config.declaration_table());
    if declarations.mode().is_enforcing() {
        info!(
            "Declaration enforcement: {} ({} primitive(s) declared)",
            declarations.mode(),
            declarations.len()
        );
    }

    // Admission names a connection by walking the peer's process ancestry to a
    // child the engine spawned. Where that cannot be read, a primitive behind
    // a launcher arrives unnamed through no fault of its own, so enforcement
    // falls back to the source the client writes and the operator is told the
    // mode is worth less there than it says.
    let unmanaged_names = if ancestry_available() || agent_policy.is_some() {
        UnmanagedNames::Ignored
    } else {
        if declarations.mode().is_enforcing() {
            warn!(
                "This platform does not report process ancestry, so a primitive launched \
                 through a wrapper such as `uv` cannot be named: its publishes are checked \
                 against the source it writes itself and it may not subscribe to anything \
                 beyond the engine protocol"
            );
        }
        UnmanagedNames::Claimed
    };
    if config.engine.authenticate_connections.is_enforcing() {
        info!(
            "Connection authentication: {}",
            config.engine.authenticate_connections
        );
    }

    // Rejections are reported from a task of their own. `authorize` runs on
    // acton's connection task and must not block, and the subscription manager
    // it would need does not exist until the listener below has started, so the
    // policy only hands the report over and returns.
    let (rejections_tx, mut rejections_rx) = mpsc::unbounded_channel();

    // Start the IPC listener first to get the subscription manager.
    //
    // Two observers watch what the policy decides: startup readiness needs the
    // subscribes it authorizes, which is the only way the engine learns a tier
    // is listening, and the connection registry needs the admissions, so that
    // a primitive's connections can be closed when its child exits.
    // Registering an observer is itself enough to install the policy, so this
    // works with enforcement off.
    let (startup_observer, startup_signals) = StartupObserver::channel();
    let observers: Arc<dyn PolicyObserver> = Arc::new(Observers::new(vec![
        Arc::new(startup_observer),
        connections.clone(),
    ]));
    let children: Arc<dyn SpawnedChildren> = Arc::new(process_manager.clone());

    let listener_handle = if policy_is_needed(declarations.mode(), true) {
        let resolver = Arc::new(AncestryResolver::new(
            children,
            config.engine.authenticate_connections,
        ));
        let policy = Arc::new(
            EnginePolicy::new(declarations.clone(), resolver, Some(observers))
                .with_agents(agent_policy.clone())
                .naming_unmanaged(unmanaged_names)
                .with_durable(durable.iter().map(|s| s.name.clone()))
                .reporting_to(rejections_tx),
        );
        runtime
            .start_ipc_listener_with_policy(ipc_config, policy)
            .await
    } else {
        runtime.start_ipc_listener_with_config(ipc_config).await
    }
    .context("Failed to start IPC listener")?;
    let listener_handle = Arc::new(listener_handle);
    connections.install_revoker(listener_handle.clone());

    // Get subscription manager for message routing to IPC clients
    let subscription_manager = listener_handle.subscription_manager();

    // Connections can outlive listener shutdown. Close the receiver explicitly
    // so a retained policy cannot keep the reporter alive during the final flush.
    let (stop_reporting, mut stopping) = oneshot::channel::<()>();
    let reporter = {
        let store = event_store.clone();
        let subscriptions = subscription_manager.clone();
        runtime::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stopping, if !rejections_rx.is_closed() => rejections_rx.close(),
                    received = rejections_rx.recv() => {
                        let Some(report) = received else { break };
                        report_rejection(&store, &subscriptions, &report);
                    }
                }
            }
        })
    };

    // Create the message broker actor that:
    // 1. Logs events to the event store
    // 2. Forwards messages to IPC subscribers based on inner message_type
    let event_store_clone = event_store.clone();
    let sub_mgr_clone = subscription_manager.clone();
    let mut broker_actor =
        runtime.new_actor_with_name::<MessageBrokerState>("message_broker".to_string());

    // No history request or result ever enters pub/sub or the event store.
    if let Some(reader) = replay {
        let reader = Arc::new(reader);
        broker_actor.act_on::<EventReplay>(move |_, envelope| {
            let reader = Arc::clone(&reader);
            let ctx = envelope.ipc_context().cloned();
            let request = envelope.message().clone();
            let reply = envelope.reply_envelope();
            Reply::pending(async move {
                let response = spawn_blocking(move || reader.reply(ctx.as_ref(), &request))
                    .await
                    .unwrap_or_else(|_| ReplayReply::failed());
                let _ = reply.reply(response);
            })
        });
    }

    // Settlements share the broker's mailbox with publishes, so one is applied
    // only after everything its primitive published before it is stored.
    if !durable.is_empty() {
        broker_actor.model.deliveries = Deliveries::new(durable);
        let store = event_store.clone();
        let subscribers = subscription_manager.clone();
        broker_actor.mutate_on::<DeliveryRequest>(move |actor, envelope| {
            let (reply, follow_up) = actor.model.deliveries.exchange(
                &store.sqlite,
                envelope.ipc_context(),
                envelope.message(),
                now_ms(),
            );
            let _ = envelope.reply_envelope().reply(reply);
            let broker = actor.handle().clone();
            follow_up_deliveries(&mut actor.model, &broker, &store, &subscribers, follow_up);
            Reply::ready()
        });

        let store = event_store.clone();
        let subscribers = subscription_manager.clone();
        broker_actor.mutate_on::<SweepDeliveries>(move |actor, _| {
            actor.model.sweep = None;
            let now = now_ms();
            let follow_up = actor
                .model
                .deliveries
                .sweep(&store.sqlite, now)
                .unwrap_or_else(|e| {
                    error!("Failed to check delivery deadlines, retrying: {e}");
                    FollowUp {
                        wake_at: Some(now + 1000),
                        ..FollowUp::default()
                    }
                });
            let broker = actor.handle().clone();
            follow_up_deliveries(&mut actor.model, &broker, &store, &subscribers, follow_up);
            Reply::ready()
        });
        // Arms the timer for retries an earlier run left waiting.
        broker_actor.after_start(|actor| {
            let broker = actor.handle().clone();
            Reply::pending(async move { broker.send(SweepDeliveries).await })
        });
    }

    // These are private, addressed IPC exchanges. Neither credentials nor
    // challenges may pass through the event store or wildcard subscriptions.
    if let Some(agents) = agent_policy {
        let issuer = Arc::clone(&agents);
        broker_actor.act_on::<AgentChallenge>(move |_, envelope| {
            let response = issuer.challenge(envelope.ipc_context(), envelope.message());
            let _ = envelope.reply_envelope().reply(response);
            Reply::ready()
        });
        broker_actor.act_on::<AgentAuthenticate>(move |_, envelope| {
            let policy = Arc::clone(&agents);
            let ctx = envelope.ipc_context().cloned();
            let proof = envelope.message().clone();
            let reply = envelope.reply_envelope();
            Reply::pending(async move {
                let response = spawn_blocking(move || policy.authenticate(ctx.as_ref(), &proof))
                    .await
                    .unwrap_or_else(|_| AgentReply::denied());
                let _ = reply.reply(response);
            })
        });
    }

    // Handle IpcEmergentMessage (from external clients)
    // system.request.subscriptions and system.request.topology are both answered
    // directly by the engine, because the engine is the only holder of that state
    // and SDKs block on the answer.
    let event_store_for_emergent = event_store_clone.clone();
    let sub_mgr_for_emergent = sub_mgr_clone.clone();
    let pm_for_subscriptions = process_manager.clone();
    let pm_for_topology = process_manager.clone();
    broker_actor.mutate_on::<IpcEmergentMessage>(move |actor, envelope| {
        let msg = attributed_message(&envelope.message().inner, envelope.ipc_context());
        actor.model.message_count += 1;

        // Strict refusals reach the reporter before routing. Their original
        // envelopes never enter the broker.

        // Log to event store
        let stored = event_store_for_emergent.store_ingress(&msg, envelope.ipc_context());
        if let Err(e) = &stored {
            error!("Failed to store event: {}", e);
        }

        info!(
            "Message #{}: {} from {}",
            actor.model.message_count, msg.message_type, msg.source
        );

        let sub_mgr = sub_mgr_for_emergent.clone();

        // system.request.subscriptions is handled directly by the engine
        // because SDKs need their subscription list before they can subscribe to messages
        if msg.message_type.as_str() == "system.request.subscriptions" {
            let pm = pm_for_subscriptions.clone();
            let inner = msg.into_owned();
            let reply_envelope = envelope.reply_envelope();

            return Reply::pending(async move {
                // Extract the name from the payload
                let name = inner
                    .payload
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                // Look up the primitive's configured subscriptions
                let subscribes = if let Some(p) = pm.get_info(name) {
                    p.subscribes
                } else {
                    Vec::new()
                };

                info!(
                    "system.request.subscriptions for '{}': {:?}",
                    name, subscribes
                );

                // Create response message with matching correlation_id
                let response_payload = SubscriptionsResponsePayload { subscribes };
                let response = EmergentMessage::new("system.response.subscriptions")
                    .with_source("emergent-engine")
                    .with_correlation_id_option(inner.correlation_id.as_ref())
                    .with_payload(serde_json::to_value(&response_payload).unwrap_or_default());

                // Send response to subscribers
                let notification = IpcPushNotification::new(
                    response.message_type.to_string(),
                    Some(response.source.to_string()),
                    serde_json::to_value(&response).unwrap_or_default(),
                );
                sub_mgr.forward_to_subscribers(&notification);

                // A request is a publish like any other, so it gets the same
                // acknowledgement. Without it a client that used publish_ack is
                // told its request failed although the engine just served it.
                ack_publish(&reply_envelope);
            });
        }

        // system.request.topology is handled directly by the engine because the
        // process manager is the only source of truth for primitive state. The
        // response carries the request's correlation_id on the envelope, which is
        // where every SDK matches it.
        if msg.message_type.as_str() == "system.request.topology" {
            let pm = pm_for_topology.clone();
            let inner = msg.into_owned();
            let reply_envelope = envelope.reply_envelope();

            return Reply::pending(async move {
                let payload = build_topology_payload(std::process::id(), pm.list_all());

                info!(
                    "system.request.topology from '{}': {} primitive(s)",
                    inner.source,
                    payload.primitives.len()
                );

                let response = EmergentMessage::new("system.response.topology")
                    .with_source("emergent-engine")
                    .with_correlation_id_option(inner.correlation_id.as_ref())
                    .with_payload(serde_json::to_value(&payload).unwrap_or_default());

                let notification = IpcPushNotification::new(
                    response.message_type.to_string(),
                    Some(response.source.to_string()),
                    serde_json::to_value(&response).unwrap_or_default(),
                );
                sub_mgr.forward_to_subscribers(&notification);

                // A request is a publish like any other, so it gets the same
                // acknowledgement. Without it a client that used publish_ack is
                // told its request failed although the engine just served it.
                ack_publish(&reply_envelope);
            });
        }

        // Forward all other messages to IPC subscribers based on the inner message_type
        let notification = IpcPushNotification::new(
            msg.message_type.to_string(),
            Some(msg.source.to_string()),
            serde_json::to_value(&*msg).unwrap_or_default(),
        );

        // Debug: log subscription state before forwarding
        debug!(
            "Forwarding '{}': {} connections, {} types, {} total subs",
            msg.message_type,
            sub_mgr.connection_count(),
            sub_mgr.subscribed_types_count(),
            sub_mgr.total_subscriptions()
        );

        sub_mgr.forward_to_subscribers(&notification);

        // A durable subscriber was owed this event and will not get it. Saying
        // nothing makes acton answer a waiting publisher with an error.
        if stored.is_err() && actor.model.deliveries.covers(msg.message_type.as_str()) {
            return Reply::ready();
        }
        for name in actor.model.deliveries.stored(msg.message_type.as_str()) {
            sub_mgr.forward_to_subscribers(&ring(&name));
        }

        // Acknowledge the publish for a client that is waiting on one. A
        // fire-and-forget publish is not: acton addressed its reply back at the
        // broker, and delivering it would cost a task and an inbox slot for a
        // message no handler accepts.
        ack_publish(&envelope.reply_envelope());

        Reply::ready()
    });

    // Handle IpcSystemEvent (from PrimitiveActors)
    let event_store_for_system = event_store_clone.clone();
    let sub_mgr_for_system = sub_mgr_clone.clone();
    broker_actor.mutate_on::<IpcSystemEvent>(move |actor, envelope| {
        let msg = attributed_message(&envelope.message().inner, None);
        actor.model.message_count += 1;

        // Log to event store
        if let Err(e) = event_store_for_system.store(&msg) {
            error!("Failed to store system event: {}", e);
        }

        info!(
            "System event #{}: {} from {}",
            actor.model.message_count, msg.message_type, msg.source
        );

        // Forward to IPC subscribers based on the inner message_type
        let notification = IpcPushNotification::new(
            msg.message_type.to_string(),
            Some(msg.source.to_string()),
            serde_json::to_value(&*msg).unwrap_or_default(),
        );
        sub_mgr_for_system.forward_to_subscribers(&notification);

        Reply::ready()
    });

    // Subscribe to IpcSystemEvent broadcasts from PrimitiveActors
    // This is REQUIRED - .mutate_on() only defines the handler, not the subscription
    broker_actor.handle().subscribe::<IpcSystemEvent>().await;

    let broker_handle = broker_actor.start().await;
    runtime
        .ipc_expose("message_broker", broker_handle.clone())
        .map_err(|e| anyhow::anyhow!("Failed to expose the message broker over IPC: {e}"))?;

    // The listener binds before `start_ipc_listener_*` returns, so the socket
    // is there to connect to from this point on.
    info!("IPC socket ready: {}", socket_path.display());

    // Start HTTP API server for direct topology queries
    // This allows handlers to query topology without going through pub/sub
    let api_port = config.engine.api_port;
    if config.engine.api_enabled() {
        let pm_for_http = process_manager.clone();
        let allowed_hosts = Arc::new(config.allowed_api_hosts());
        let described = Arc::clone(&allowed_hosts);
        // The one task the engine gives to Tokio: axum's connection tasks are
        // Tokio's, and the server task lives beside them.
        tokio::spawn(async move {
            let app = Router::new()
                .route(
                    "/api/topology",
                    get(move || {
                        let pm = pm_for_http.clone();
                        async move {
                            // Same pure mapping the pub/sub answer uses, so the two
                            // transports always report the same topology.
                            let payload = build_topology_payload(std::process::id(), pm.list_all());

                            info!(
                                "HTTP /api/topology: {} primitive(s)",
                                payload.primitives.len()
                            );

                            Json(payload)
                        }
                    }),
                )
                // The API has no authentication, so it answers only to host
                // names it knows to be its own. Without this a page on any
                // domain can rebind that domain to 127.0.0.1 and read the
                // whole topology from the browser.
                .layer(axum::middleware::from_fn(move |request, next| {
                    guard_host(Arc::clone(&allowed_hosts), request, next)
                }));

            let bind_addr = format!("127.0.0.1:{api_port}");
            match TcpListener::bind(&bind_addr).await {
                Ok(listener) => {
                    info!("HTTP API server listening on http://{}", bind_addr);
                    info!(
                        "HTTP API answers to: {}",
                        describe_allowed_hosts(&described)
                    );
                    if let Err(e) = axum::serve(listener, app).await {
                        error!("HTTP API server error: {}", e);
                    }
                }
                Err(e) => {
                    warn!(
                        "Failed to bind HTTP API server to {}: {}. Set api_port to a different value in [engine] config, or set api_port = 0 to disable the HTTP API.",
                        bind_addr, e
                    );
                }
            }
        });
    } else {
        info!("HTTP API server disabled (api_port = 0)");
    }

    // Collect enabled primitives
    let enabled_sinks: Vec<_> = config.sinks.iter().filter(|s| s.enabled).collect();
    let enabled_handlers: Vec<_> = config.handlers.iter().filter(|h| h.enabled).collect();
    let enabled_sources: Vec<_> = config.sources.iter().filter(|s| s.enabled).collect();

    let total_primitives = enabled_sinks.len() + enabled_handlers.len() + enabled_sources.len();
    info!("Starting {} primitive(s)...", total_primitives);

    // Startup waits for each tier to reach the engine before starting the next.
    let mut startup_readiness = StartupReadiness {
        timeout: config.engine.startup_ready_timeout(),
        signals: Some(startup_signals),
    };

    // Start all registered processes in order: Sinks → Handlers → Sources
    // Each primitive is started by its actor in after_start, which broadcasts system.started.*
    if total_primitives > 0
        && let Err(e) = process_manager
            .start_all(
                &mut runtime,
                &enabled_sinks,
                &enabled_handlers,
                &enabled_sources,
                &mut startup_readiness,
            )
            .await
    {
        error!("Failed to start some processes: {}", e);
    }

    info!("Engine ready - socket: {}", socket_path.display());

    // Wait for Ctrl+C or SIGTERM
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sigint = signal(SignalKind::interrupt())?;

        tokio::select! {
            _ = sigterm.recv() => {
                info!("Received SIGTERM");
            }
            _ = sigint.recv() => {
                info!("Received SIGINT (Ctrl+C)");
            }
        }
    }

    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c()
            .await
            .context("Failed to listen for Ctrl+C")?;
    }

    info!("Shutdown signal received...");

    // Broadcast system.shutdown.requested before teardown begins.
    // This gives primitives a window to clean up (close connections,
    // kill background processes, flush buffers) before the drain starts.
    // Unlike system.shutdown, the SDK does NOT intercept this — it reaches
    // user code like any normal message.
    let broker = runtime.broker();
    let requested_event = IpcSystemEvent {
        inner: EmergentMessage::new("system.shutdown.requested")
            .with_source("emergent-engine")
            .with_payload(serde_json::json!({})),
    };
    broker.broadcast(requested_event).await;
    info!("Broadcast system.shutdown.requested");

    // Graceful shutdown with coordinated drain protocol
    // Sources → Handlers → Sinks (each tier drains before the next)
    process_manager
        .graceful_shutdown(&broker, ShutdownTimings::from_engine(&config.engine))
        .await;

    // Cancels the next pass and waits for one in flight.
    if let Some(retention) = retention
        && let Err(e) = retention.stop().await
    {
        warn!("Stopping event retention failed: {e}");
    }

    // Every worker has stopped. What they had not finished is not their fault.
    match event_store.sqlite.release_deliveries() {
        Ok(0) => {}
        Ok(count) => info!("{count} unfinished event(s) will be redelivered at the next start"),
        Err(e) => warn!("Failed to release unfinished deliveries: {e}"),
    }

    // Waits for a checkpoint in flight, so the flush below finds the lock free.
    if let Err(e) = wal_checkpointer.stop().await {
        warn!("Stopping the event store checkpointer failed: {e}");
    }

    // No new IPC work. Finish queued reports before flushing either store.
    listener_handle
        .shutdown_gracefully_with_timeout(Duration::from_millis(100))
        .await;
    let _ = stop_reporting.send(());
    reporter.await.context("Rejection reporter failed")?;

    // Flush event stores
    info!("Flushing event stores...");
    if let Err(e) = event_store.flush() {
        error!("Failed to flush event stores: {}", e);
    }

    // Shutdown the runtime
    runtime.shutdown_all().await?;

    info!("Emergent Engine shutdown complete.");

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acton_test::prelude::acton_test;
    use std::os::unix::net::UnixListener as StdUnixListener;
    use tempfile::TempDir;

    #[test]
    fn sqlite_is_writable_without_a_duplicate_log() -> Result<()> {
        let dir = TempDir::new()?;
        let mut config = EmergentConfig::default();
        config.event_store.sqlite_path = dir.path().join("nested/events.db");
        config.event_store.json_log_dir = dir.path().join("logs");
        config.event_store.json_log = false;
        let store = init_event_stores(&config)?;
        assert!(store.json_log.is_none());
        store.store(&EmergentMessage::new("test.message"))?;
        store.flush()?;
        assert_eq!(store.sqlite.count()?, 1);
        assert!(!config.event_store.json_log_dir.exists());
        Ok(())
    }

    #[test]
    fn a_failed_log_append_does_not_suppress_the_sqlite_write() -> Result<()> {
        let dir = TempDir::new()?;
        let mut config = EmergentConfig::default();
        config.event_store.sqlite_path = dir.path().join("events.db");
        config.event_store.json_log_dir = dir.path().join("logs");
        let store = init_event_stores(&config)?;
        std::fs::remove_dir(&config.event_store.json_log_dir)?;
        store.store(&EmergentMessage::new("test.message"))?;
        assert_eq!(store.sqlite.count()?, 1);
        std::fs::create_dir(&config.event_store.json_log_dir)?;
        store.store(&EmergentMessage::new("test.message"))?;
        store.flush()?;
        assert_eq!(store.sqlite.count()?, 2);
        assert_eq!(
            std::fs::read_dir(&config.event_store.json_log_dir)?.count(),
            1
        );
        Ok(())
    }

    #[test]
    fn failed_evidence_write_preserves_the_alert_without_a_broken_link() -> Result<()> {
        use emergent_engine::declarations::{EnforcementMode, Operation, Verdict};
        use emergent_engine::messages::{CorrelationId, MessageId};

        let dir = TempDir::new()?;
        let mut config = EmergentConfig::default();
        config.event_store.sqlite_path = dir.path().join("events.db");
        config.event_store.json_log = false;
        let store = init_event_stores(&config)?;
        rusqlite::Connection::open(&config.event_store.sqlite_path)?.execute_batch(
            "CREATE TRIGGER fail_report BEFORE INSERT ON events
             WHEN NEW.message_type = 'system.error.agent'
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )?;
        let mut report = RejectionReport::new(
            Verdict::Undeclared,
            "agent",
            Operation::Publish,
            "action.observed",
            EnforcementMode::Strict,
        );
        report.rejected_message_id = Some(MessageId::new());
        report.rejected_correlation_id = Some(CorrelationId::new());
        report.rejected_causation_id = Some(MessageId::new().into());
        let pair = report.events()?;
        assert!(pair.report().causation_id.is_some());
        let alert = store
            .record_rejection(pair)
            .context("missing rejection alert")?;
        assert_eq!(store.sqlite.count()?, 0);
        assert_eq!(alert.causation_id, None);
        assert_eq!(alert.correlation_id, report.rejected_correlation_id);
        assert_eq!(alert.payload, serde_json::to_value(report)?);
        Ok(())
    }

    #[test]
    fn retention_retries_backlogs_and_errors_before_the_next_regular_pass() {
        let interval = Duration::from_secs(60);
        let mut report = retention::PruneReport::default();
        assert_eq!(next_pass(&report, interval), interval);
        report.more = true;
        assert_eq!(next_pass(&report, interval), Duration::from_millis(50));
        report.errors.push(String::from("busy"));
        assert_eq!(next_pass(&report, interval), Duration::from_millis(50));
        report.more = false;
        assert_eq!(next_pass(&report, interval), Duration::from_secs(5));
        assert_eq!(
            next_pass(&report, Duration::from_millis(10)),
            Duration::from_millis(10)
        );
    }

    #[test]
    fn ipc_idle_override_keeps_default_admission_deadline() {
        let config = preflight::apply_engine_ipc_overrides(
            IpcConfig::default(),
            Some(Path::new("engine.sock")),
            None,
        );
        assert_eq!(config.read_timeout(), None);
        assert_eq!(
            config.admission_timeout(),
            Some(std::time::Duration::from_secs(60))
        );
    }

    #[test]
    fn ipc_overrides_preserve_resolved_settings_and_optional_capacity() {
        let mut resolved = IpcConfig::default();
        resolved.timeouts.admission = 175;
        resolved.timeouts.read = 25;
        resolved.timeouts.subscription_read = 350;
        resolved.timeouts.write = 450;
        resolved.limits.max_connections = 77;
        let socket = Path::new("engine.sock");
        let config = preflight::apply_engine_ipc_overrides(resolved.clone(), Some(socket), None);
        assert_eq!(config.socket.path.as_deref(), Some(socket));
        assert_eq!(config.read_timeout(), None);
        assert_eq!(config.timeouts.admission, 175);
        assert_eq!(config.timeouts.subscription_read, 350);
        assert_eq!(config.timeouts.write, 450);
        assert_eq!(config.limits.max_connections, 77);
        let overridden = preflight::apply_engine_ipc_overrides(resolved, Some(socket), Some(123));
        assert_eq!(overridden.limits.max_connections, 123);
    }

    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    struct IdlePublishProbe {
        sequence: usize,
    }

    #[acton_test]
    async fn ipc_publish_only_source_delivers_after_resolved_idle_deadline() -> Result<()> {
        use acton_reactive::ipc::{IpcClient, IpcEnvelope};
        use std::time::Duration;

        let dir = TempDir::new()?;
        let socket = dir.path().join("idle.sock");
        let mut resolved = IpcConfig::default();
        resolved.timeouts.read = 25;
        let config = preflight::apply_engine_ipc_overrides(resolved, Some(&socket), None);
        let mut runtime = ActonApp::launch_async().await;
        runtime
            .ipc_registry()
            .register::<IdlePublishProbe>("IdlePublishProbe");
        let (seen_tx, mut seen_rx) = mpsc::unbounded_channel();
        let mut actor = runtime.new_actor::<()>();
        actor.act_on::<IdlePublishProbe>(move |_, context| {
            let _ = seen_tx.send(context.message().sequence);
            Reply::ready()
        });
        runtime.ipc_expose("probe", actor.start().await)?;
        let listener = runtime.start_ipc_listener_with_config(config).await?;
        let client = IpcClient::connect(&socket).await?;
        for sequence in 0..2 {
            client
                .send(IpcEnvelope::new(
                    "probe",
                    "IdlePublishProbe",
                    serde_json::json!({ "sequence": sequence }),
                ))
                .await?;
            let observed = runtime::time::timeout(Duration::from_secs(2), seen_rx.recv()).await?;
            assert_eq!(observed, Some(sequence));
            if sequence == 0 {
                // Deliberately remain idle longer than the loaded read deadline.
                runtime::time::sleep(Duration::from_millis(100)).await;
            }
        }
        listener.stop();
        runtime.shutdown_all().await?;
        Ok(())
    }

    #[acton_test]
    async fn stale_socket_check_no_file_is_ok() -> Result<()> {
        let dir = TempDir::new()?;
        let socket_path = dir.path().join("nonexistent.sock");

        check_and_cleanup_stale_socket(&socket_path).await?;
        Ok(())
    }

    #[acton_test]
    async fn stale_socket_check_removes_stale_file() -> Result<()> {
        let dir = TempDir::new()?;
        let socket_path = dir.path().join("stale.sock");

        // Create a socket, then drop the listener so it becomes stale
        {
            let _listener = StdUnixListener::bind(&socket_path)?;
        }
        assert!(socket_path.exists());

        check_and_cleanup_stale_socket(&socket_path).await?;
        assert!(
            !socket_path.exists(),
            "stale socket should have been removed"
        );
        Ok(())
    }

    #[acton_test]
    async fn stale_socket_check_errors_when_listener_active() -> Result<()> {
        let dir = TempDir::new()?;
        let socket_path = dir.path().join("active.sock");

        // Keep the listener alive so the socket is not stale
        let _listener = StdUnixListener::bind(&socket_path)?;
        assert!(socket_path.exists());

        let result = check_and_cleanup_stale_socket(&socket_path).await;
        assert!(result.is_err());
        let err_msg = format!("{}", result.err().context("expected error")?);
        assert!(
            err_msg.contains("Another engine instance is already running"),
            "expected 'already running' error, got: {err_msg}"
        );
        Ok(())
    }

    #[acton_test]
    async fn stale_socket_check_removes_non_socket_file() -> Result<()> {
        let dir = TempDir::new()?;
        let socket_path = dir.path().join("not-a-socket.sock");

        // Create a regular file (not a socket) -- should be treated as stale
        std::fs::write(&socket_path, "not a socket")?;
        assert!(socket_path.exists());

        check_and_cleanup_stale_socket(&socket_path).await?;
        assert!(
            !socket_path.exists(),
            "non-socket file should have been removed"
        );
        Ok(())
    }
}
