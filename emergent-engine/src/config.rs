//! Configuration loading and management for the Emergent Engine.
//!
//! The configuration is stored in TOML format and defines:
//! - Engine settings (name, socket path, wire format)
//! - Event store settings (log directory, SQLite path, retention)
//! - Sources, Handlers, and Sinks to manage

use crate::declarations::{DeclarationTable, Declarations, EnforcementMode};
use crate::durable::DeliveryLimits;
use crate::ipc_identity::AuthenticationMode;
use crate::primitives::PrimitiveKind;
use crate::supervision::{
    RestartLimits, RestartPolicy, default_restart_backoff_ms, default_restart_max_backoff_ms,
    default_restart_max_retries, default_restart_window_ms, parse_restart_policy,
};
use emergent_client::types::PrimitiveName;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Configuration errors.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("Failed to read config file: {0}")]
    ReadError(#[from] std::io::Error),

    #[error("Failed to parse config: {0}")]
    ParseError(#[from] toml::de::Error),

    #[error("Invalid config: {0}")]
    ValidationError(String),

    #[error("Path does not exist: {0}")]
    PathNotFound(PathBuf),
}

/// Wire format named by the inert `[engine].wire_format` key.
///
/// The key is still accepted so configurations written for 0.10.10 and earlier
/// keep loading, but it selects nothing: IPC is always MessagePack.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WireFormat {
    /// JSON format (human-readable, useful for debugging)
    Json,
    /// MessagePack format (binary, more efficient)
    #[default]
    Messagepack,
}

impl WireFormat {
    /// Returns the TOML spelling of this wire format.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Messagepack => "messagepack",
        }
    }
}

impl std::fmt::Display for WireFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Build the startup warning for an inert `wire_format` key (pure function).
///
/// Returns `None` when the key is absent, which is the only configuration that
/// describes the engine accurately. Returns the warning text otherwise.
#[must_use]
pub fn wire_format_warning(wire_format: Option<WireFormat>) -> Option<String> {
    wire_format.map(|format| {
        format!(
            "[engine] wire_format = \"{format}\" has no effect: IPC is always MessagePack. Remove the key. For human-readable events, read the JSON event log."
        )
    })
}

/// Engine configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    /// Name of this engine instance.
    #[serde(default = "default_engine_name")]
    pub name: String,

    /// Socket path for IPC. Use "auto" for XDG-compliant default.
    #[serde(default = "default_socket_path")]
    pub socket_path: String,

    /// Wire format for IPC communication. Accepted but inert: IPC is always
    /// MessagePack, and setting the key only earns a warning at startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire_format: Option<WireFormat>,

    /// HTTP API port for topology queries. Set to 0 to disable.
    #[serde(default = "default_api_port")]
    pub api_port: u16,

    /// Maximum concurrent IPC connections the engine accepts.
    ///
    /// Leave the key out to keep whatever acton-reactive resolves, which is its
    /// own default unless the selected `ipc.toml` sets `[limits].max_connections`.
    /// Setting the key here overrides both, and the value is
    /// what the startup capacity check measures the topology against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<usize>,

    /// Per-connection IPC token refill rate. Omit to inherit Acton's rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests_per_second: Option<NonZeroU32>,

    /// Per-connection IPC token capacity. Omit to inherit Acton's burst size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_size: Option<NonZeroU32>,

    /// How long each shutdown phase waits for children to exit on the
    /// `system.shutdown` broadcast alone, before SIGTERM, in milliseconds.
    #[serde(default = "default_shutdown_drain_ms")]
    pub shutdown_drain_ms: u64,

    /// How long each shutdown phase waits after SIGTERM before escalating to
    /// SIGKILL, in milliseconds.
    #[serde(default = "default_shutdown_grace_ms")]
    pub shutdown_grace_ms: u64,

    /// How long startup waits for the primitives of one tier to reach the
    /// engine over IPC before starting the next tier, in milliseconds.
    ///
    /// The wait ends as soon as every primitive in the tier that declares
    /// `subscribes` has been heard from, so this only bites when one of them
    /// never connects. At the deadline the engine logs which ones it is still
    /// missing and carries on. `0` disables the wait, which is the fixed-sleep
    /// behaviour of 0.10.10 and earlier.
    #[serde(default = "default_startup_ready_timeout_ms")]
    pub startup_ready_timeout_ms: u64,
    /// Whether `publishes` declarations bind the primitives that made them.
    ///
    /// `"off"` (the default) keeps them advisory, which is how every engine up
    /// to 0.10.10 behaved. `"warn"` logs a primitive publishing a type it did
    /// not declare. `"strict"` also refuses the message. Turning this on can
    /// stop messages an existing topology depends on, so it stays opt-in; see
    /// `docs/configuration.md` for what it does and does not protect against.
    #[serde(default)]
    pub enforce_declarations: EnforcementMode,

    /// What the engine does about a connection from a process it did not spawn.
    ///
    /// The engine always works out who a peer is: declaration enforcement and
    /// startup readiness both need a name it can trust. This only decides
    /// whether a peer it could not tie to a primitive is let in at all.
    /// `"off"` (the default) admits it, as every engine up to 0.10.10 did.
    /// `"warn"` admits it and says so. `"strict"` refuses a peer from another
    /// user id, and still admits a same-user one, because the `emergent` CLI
    /// and a primitive run by hand are indistinguishable from an impostor at
    /// admission; see `docs/configuration.md`.
    #[serde(default)]
    pub authenticate_connections: AuthenticationMode,

    /// Managed handlers or sinks permitted to read their exact topic history.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replay_readers: Vec<String>,

    /// Host names the HTTP API answers to, beyond an IP literal and
    /// `localhost`.
    ///
    /// The API has no authentication, so it answers only to names it knows to
    /// be its own; anything else gets a 421. An IP literal and `localhost` are
    /// always its own, so this list is for a reverse proxy that forwards its
    /// own public name. See `docs/configuration.md`.
    #[serde(default)]
    pub api_allowed_hosts: Vec<String>,
}

fn default_engine_name() -> String {
    "emergent".to_string()
}

fn default_socket_path() -> String {
    "auto".to_string()
}

const fn default_api_port() -> u16 {
    8891
}

/// Default drain window: matches the 500 ms the engine historically slept
/// between broadcasting `system.shutdown` and sending SIGTERM.
const fn default_shutdown_drain_ms() -> u64 {
    500
}

/// Default grace window: matches the 2 s the engine historically slept after
/// SIGTERM, so the default shutdown is never less patient than before.
const fn default_shutdown_grace_ms() -> u64 {
    2_000
}

/// Default startup readiness deadline: long enough for a cold Python or Deno
/// primitive to get through its runtime start, short enough that one primitive
/// that never connects does not look like a hang.
const fn default_startup_ready_timeout_ms() -> u64 {
    5_000
}

impl EngineConfig {
    /// Returns whether the HTTP API server is enabled.
    #[must_use]
    pub fn api_enabled(&self) -> bool {
        self.api_port != 0
    }

    /// The drain window as a [`std::time::Duration`].
    #[must_use]
    pub const fn shutdown_drain(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.shutdown_drain_ms)
    }

    /// The post-SIGTERM grace window as a [`std::time::Duration`].
    #[must_use]
    pub const fn shutdown_grace(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.shutdown_grace_ms)
    }

    /// The startup readiness deadline as a [`std::time::Duration`].
    #[must_use]
    pub const fn startup_ready_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.startup_ready_timeout_ms)
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            name: default_engine_name(),
            socket_path: default_socket_path(),
            wire_format: None,
            api_port: default_api_port(),
            max_connections: None,
            requests_per_second: None,
            burst_size: None,
            shutdown_drain_ms: default_shutdown_drain_ms(),
            shutdown_grace_ms: default_shutdown_grace_ms(),
            startup_ready_timeout_ms: default_startup_ready_timeout_ms(),
            enforce_declarations: EnforcementMode::default(),
            authenticate_connections: AuthenticationMode::default(),
            replay_readers: Vec::new(),

            api_allowed_hosts: Vec::new(),
        }
    }
}

mod event_store;
pub use event_store::EventStoreConfig;

// Sentinel value indicating an XDG data directory.
const EVENT_STORE_SENTINEL_LOG_DIR: &str = "auto";
const EVENT_STORE_SENTINEL_SQLITE: &str = "auto";

/// Per-primitive supervision settings.
///
/// These keys are flattened into each `[[sources]]`, `[[handlers]]` and
/// `[[sinks]]` table, so a primitive's supervision story reads in one place
/// next to the rest of its definition.
///
/// `restart` is kept as a `String` here rather than a `RestartPolicy` so that
/// an unrecognised value produces a validation error naming the primitive and
/// the offending value, instead of serde's anonymous "unknown variant".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartConfig {
    /// Restart policy: `"never"` (default), `"on-failure"` or `"always"`.
    #[serde(default = "default_restart")]
    pub restart: String,

    /// Delay before the first restart attempt, in milliseconds.
    #[serde(default = "default_restart_backoff_ms")]
    pub restart_backoff_ms: u64,

    /// Ceiling for the doubling backoff, in milliseconds.
    #[serde(default = "default_restart_max_backoff_ms")]
    pub restart_max_backoff_ms: u64,

    /// Maximum restarts allowed inside `restart_window_ms`.
    #[serde(default = "default_restart_max_retries")]
    pub restart_max_retries: u32,

    /// Sliding window over which restarts are counted, in milliseconds.
    #[serde(default = "default_restart_window_ms")]
    pub restart_window_ms: u64,
}

fn default_restart() -> String {
    RestartPolicy::default().as_str().to_string()
}

impl Default for RestartConfig {
    fn default() -> Self {
        Self {
            restart: default_restart(),
            restart_backoff_ms: default_restart_backoff_ms(),
            restart_max_backoff_ms: default_restart_max_backoff_ms(),
            restart_max_retries: default_restart_max_retries(),
            restart_window_ms: default_restart_window_ms(),
        }
    }
}

impl RestartConfig {
    /// Parse the configured policy (pure function).
    ///
    /// Returns `None` when the value is not one of the documented spellings.
    #[must_use]
    pub fn policy(&self) -> Option<RestartPolicy> {
        parse_restart_policy(&self.restart)
    }

    /// The pacing limits described by this configuration (pure function).
    #[must_use]
    pub const fn limits(&self) -> RestartLimits {
        RestartLimits {
            backoff_ms: self.restart_backoff_ms,
            max_backoff_ms: self.restart_max_backoff_ms,
            max_retries: self.restart_max_retries,
            window_ms: self.restart_window_ms,
        }
    }
}

/// Default time a worker has to settle a delivery before it is redelivered.
///
/// A crashed worker is noticed when its connection closes, not by this
/// deadline, so it only has to be shorter than an operator's patience with a
/// hung one. Five minutes leaves room for a slow model call.
const DEFAULT_ACK_TIMEOUT_MS: u64 = 300_000;
const DEFAULT_MAX_DELIVERIES: u32 = 5;
const DEFAULT_RETRY_BACKOFF_MS: u64 = 1_000;

/// Durable delivery settings, flattened into `[[handlers]]` and `[[sinks]]`.
///
/// The tuning keys are optional so that one written without `durable = true`
/// can be reported instead of silently doing nothing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DurableConfig {
    /// Hold each event this primitive subscribes to until it acknowledges it.
    #[serde(default)]
    pub durable: bool,

    /// How long one delivery may go unsettled before it is redelivered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_ack_timeout_ms: Option<u64>,

    /// Deliveries of one event before it becomes a dead letter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_max_deliveries: Option<u32>,

    /// Wait before the first redelivery. It doubles on each further one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_retry_backoff_ms: Option<u64>,
}

impl DurableConfig {
    /// The delivery limits, with defaults filled in (pure function).
    #[must_use]
    pub fn limits(&self) -> DeliveryLimits {
        DeliveryLimits {
            ack_timeout_ms: self
                .durable_ack_timeout_ms
                .unwrap_or(DEFAULT_ACK_TIMEOUT_MS),
            max_deliveries: self
                .durable_max_deliveries
                .unwrap_or(DEFAULT_MAX_DELIVERIES),
            retry_backoff_ms: self
                .durable_retry_backoff_ms
                .unwrap_or(DEFAULT_RETRY_BACKOFF_MS),
        }
    }

    /// The first tuning key that is set (pure function).
    fn tuning_key(&self) -> Option<&'static str> {
        [
            (
                self.durable_ack_timeout_ms.is_some(),
                "durable_ack_timeout_ms",
            ),
            (
                self.durable_max_deliveries.is_some(),
                "durable_max_deliveries",
            ),
            (
                self.durable_retry_backoff_ms.is_some(),
                "durable_retry_backoff_ms",
            ),
        ]
        .into_iter()
        .find_map(|(set, key)| set.then_some(key))
    }
}

/// Configuration for a Source primitive.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceConfig {
    /// Unique name for this source.
    pub name: String,

    /// Path to the executable.
    pub path: PathBuf,

    /// Command-line arguments.
    #[serde(default)]
    pub args: Vec<String>,

    /// Whether this source is enabled.
    #[serde(default = "default_enabled")]
    pub enabled: bool,

    /// Message types this source publishes.
    #[serde(default)]
    pub publishes: Vec<String>,

    /// Environment variables to set.
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,

    /// Supervision settings (`restart`, `restart_backoff_ms`, ...).
    #[serde(flatten, default)]
    pub restart: RestartConfig,
}

/// Configuration for a Handler primitive.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandlerConfig {
    /// Unique name for this handler.
    pub name: String,

    /// Path to the executable.
    pub path: PathBuf,

    /// Command-line arguments.
    #[serde(default)]
    pub args: Vec<String>,

    /// Whether this handler is enabled.
    #[serde(default = "default_enabled")]
    pub enabled: bool,

    /// Message types this handler subscribes to.
    #[serde(default)]
    pub subscribes: Vec<String>,

    /// Message types this handler publishes.
    #[serde(default)]
    pub publishes: Vec<String>,

    /// Environment variables to set.
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,

    /// Automatically unwrap exec-source stdout payloads before delivery.
    ///
    /// When `true`, the SDK extracts and parses the `.stdout` field from
    /// exec-source's `{command, stdout, exit_code}` envelope, so handlers
    /// receive the raw data directly without needing a dedicated unwrap step.
    #[serde(default)]
    pub unwrap_stdout: bool,

    /// Supervision settings (`restart`, `restart_backoff_ms`, ...).
    #[serde(flatten, default)]
    pub restart: RestartConfig,

    /// Durable delivery settings (`durable`, `durable_ack_timeout_ms`, ...).
    #[serde(flatten, default)]
    pub durable: DurableConfig,
}

/// Configuration for a Sink primitive.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SinkConfig {
    /// Unique name for this sink.
    pub name: String,

    /// Path to the executable.
    pub path: PathBuf,

    /// Command-line arguments.
    #[serde(default)]
    pub args: Vec<String>,

    /// Whether this sink is enabled.
    #[serde(default = "default_enabled")]
    pub enabled: bool,

    /// Message types this sink subscribes to.
    #[serde(default)]
    pub subscribes: Vec<String>,

    /// Environment variables to set.
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,

    /// Automatically unwrap exec-source stdout payloads before delivery.
    ///
    /// When `true`, the SDK extracts and parses the `.stdout` field from
    /// exec-source's `{command, stdout, exit_code}` envelope, so sinks
    /// receive the raw data directly without needing a dedicated unwrap step.
    #[serde(default)]
    pub unwrap_stdout: bool,

    /// Supervision settings (`restart`, `restart_backoff_ms`, ...).
    #[serde(flatten, default)]
    pub restart: RestartConfig,

    /// Durable delivery settings (`durable`, `durable_ack_timeout_ms`, ...).
    #[serde(flatten, default)]
    pub durable: DurableConfig,
}

const fn default_enabled() -> bool {
    true
}

/// Expand tilde prefix in a path (pure function).
///
/// If the path starts with `~`, replaces it with the provided home directory.
/// Otherwise returns the path unchanged.
///
/// # Arguments
///
/// * `path` - The path to expand
/// * `home_dir` - The home directory to substitute for `~`
///
/// # Returns
///
/// A new `PathBuf` with tilde expanded, or the original path if no expansion needed.
fn expand_tilde(path: &Path, home_dir: Option<&Path>) -> PathBuf {
    let path_str = path.to_string_lossy();

    // Only expand if path starts with ~ and we have a home directory
    if !path_str.starts_with('~') {
        return path.to_path_buf();
    }

    let Some(home) = home_dir else {
        return path.to_path_buf();
    };

    // Handle exactly "~" or "~/..."
    if path_str == "~" {
        return home.to_path_buf();
    }

    if let Some(rest) = path_str.strip_prefix("~/") {
        return home.join(rest);
    }

    // Path starts with ~ but not ~/ (e.g., "~user/path") - don't expand
    path.to_path_buf()
}

/// Resolve a bare command name via PATH lookup (impure function).
///
/// - If the path contains a `/`, it's absolute or relative — return unchanged.
/// - If the path already exists as a file, return unchanged.
/// - Otherwise, attempt `which::which()` to find it on PATH.
///   Returns the resolved absolute path on success, or the original path on failure.
fn resolve_command_path(path: &Path) -> PathBuf {
    let path_str = path.to_string_lossy();

    // Contains a separator — it's absolute or relative, leave it alone
    if path_str.contains('/') {
        return path.to_path_buf();
    }

    // Already exists as a file at this path
    if path.exists() {
        return path.to_path_buf();
    }

    // Bare command name — try PATH lookup
    match which::which(path) {
        Ok(resolved) => {
            tracing::debug!(
                command = %path_str,
                resolved = %resolved.display(),
                "Resolved bare command via PATH"
            );
            resolved
        }
        Err(_) => path.to_path_buf(),
    }
}

/// Common interface for all primitive configurations.
///
/// This trait abstracts over `SourceConfig`, `HandlerConfig`, and `SinkConfig`
/// to enable generic validation and processing.
pub trait PrimitiveConfig {
    /// Returns the unique name of this primitive.
    fn name(&self) -> &str;

    /// Returns the path to the executable.
    fn path(&self) -> &Path;

    /// Returns whether this primitive is enabled.
    fn is_enabled(&self) -> bool;

    /// Returns this primitive's supervision settings.
    fn restart_config(&self) -> &RestartConfig;
}

impl PrimitiveConfig for SourceConfig {
    fn name(&self) -> &str {
        &self.name
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn restart_config(&self) -> &RestartConfig {
        &self.restart
    }
}

impl PrimitiveConfig for HandlerConfig {
    fn name(&self) -> &str {
        &self.name
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn restart_config(&self) -> &RestartConfig {
        &self.restart
    }
}

impl PrimitiveConfig for SinkConfig {
    fn name(&self) -> &str {
        &self.name
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn restart_config(&self) -> &RestartConfig {
        &self.restart
    }
}

/// What kind of problem a [`ConfigIssue`] reports.
///
/// Serialized in `snake_case`, which is the `code` field of
/// `emergent validate --json`, so a control plane can branch on it without
/// parsing the message. A new variant is an addition to that contract; renaming
/// one breaks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueCode {
    /// No configuration file was found at the given path or the default locations.
    ConfigNotFound,
    /// The file exists but could not be read.
    ReadError,
    /// The file is not valid TOML, or a value has the wrong type.
    ParseError,
    /// A table holds a key the schema does not define.
    UnknownField,
    /// A primitive name cannot form the last segment of a message type.
    InvalidName,
    /// Two primitives share a name.
    DuplicateName,
    /// A primitive's `restart` value is not a known policy.
    InvalidRestartPolicy,
    /// A subscription topic can never match a message type.
    InvalidSubscriptionTopic,
    /// An `[engine].api_allowed_hosts` entry is not a bare host name.
    InvalidApiAllowedHost,
    /// The agent trust policy or one of its name bindings is invalid.
    InvalidAgentIdentity,
    /// A replay reader is not an enabled, exact-topic subscriber.
    InvalidReplayReader,
    /// A durable subscription has no topics it can hold, or an unusable limit.
    InvalidDurableSubscription,
    /// A durable subscription is configured in a way that defeats its purpose.
    DurableSubscriptionIneffective,
    /// An enabled primitive's executable does not exist.
    PathNotFound,
    /// The IPC connection limit cannot host every enabled primitive.
    ConnectionCapacity,
    /// `[engine].wire_format` is set, and selects nothing.
    WireFormatIgnored,
}

impl IssueCode {
    /// The code as it appears in JSON output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConfigNotFound => "config_not_found",
            Self::ReadError => "read_error",
            Self::ParseError => "parse_error",
            Self::UnknownField => "unknown_field",
            Self::InvalidName => "invalid_name",
            Self::DuplicateName => "duplicate_name",
            Self::InvalidRestartPolicy => "invalid_restart_policy",
            Self::InvalidSubscriptionTopic => "invalid_subscription_topic",
            Self::InvalidApiAllowedHost => "invalid_api_allowed_host",
            Self::InvalidAgentIdentity => "invalid_agent_identity",
            Self::InvalidReplayReader => "invalid_replay_reader",
            Self::InvalidDurableSubscription => "invalid_durable_subscription",
            Self::DurableSubscriptionIneffective => "durable_subscription_ineffective",
            Self::PathNotFound => "path_not_found",
            Self::ConnectionCapacity => "connection_capacity",
            Self::WireFormatIgnored => "wire_format_ignored",
        }
    }
}

impl std::fmt::Display for IssueCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One problem found in a configuration.
///
/// Every check the engine runs before spawning anything reports through this
/// type, so startup and `emergent validate` cannot disagree about what is
/// wrong: startup refuses on the first error, `validate` lists them all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigIssue {
    /// What kind of problem this is.
    pub code: IssueCode,
    /// The sentence an operator reads.
    pub message: String,
    /// Where in the configuration the problem is, such as `sinks[2].path`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The missing executable, for a [`IssueCode::PathNotFound`] issue.
    #[serde(skip)]
    missing: Option<PathBuf>,
}

impl ConfigIssue {
    /// An issue with no location.
    #[must_use]
    pub fn new(code: IssueCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            path: None,
            missing: None,
        }
    }

    /// The same issue, located at `path` in the configuration.
    #[must_use]
    pub fn at(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// The error startup refuses with for this issue.
    ///
    /// A missing executable stays [`ConfigError::PathNotFound`] and everything
    /// else is [`ConfigError::ValidationError`] carrying the message, which is
    /// what `EmergentConfig::validate` returned before the checks reported
    /// issues.
    #[must_use]
    pub fn into_error(self) -> ConfigError {
        match self.missing {
            Some(path) => ConfigError::PathNotFound(path),
            None => ConfigError::ValidationError(self.message),
        }
    }
}

/// Whether validation checks that each enabled primitive's `path` exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PathCheck {
    /// Check the filesystem, as startup does.
    #[default]
    Check,
    /// Skip it, for a host that validates configs whose primitives live elsewhere.
    Skip,
}

/// The first issue as an error, or `Ok` when there is none (pure function).
fn first_error(issues: Vec<ConfigIssue>) -> Result<(), ConfigError> {
    issues
        .into_iter()
        .next()
        .map_or(Ok(()), |issue| Err(issue.into_error()))
}

/// Every configured primitive with its table and index, in declaration order.
fn located_primitives(config: &EmergentConfig) -> Vec<(String, &dyn PrimitiveConfig)> {
    let sources = config
        .sources
        .iter()
        .enumerate()
        .map(|(i, p)| (format!("sources[{i}]"), p as &dyn PrimitiveConfig));
    let handlers = config
        .handlers
        .iter()
        .enumerate()
        .map(|(i, p)| (format!("handlers[{i}]"), p as &dyn PrimitiveConfig));
    let sinks = config
        .sinks
        .iter()
        .enumerate()
        .map(|(i, p)| (format!("sinks[{i}]"), p as &dyn PrimitiveConfig));
    sources.chain(handlers).chain(sinks).collect()
}

/// Report every name used more than once, at each repeat (pure function).
fn duplicate_name_issues(primitives: &[(String, &dyn PrimitiveConfig)]) -> Vec<ConfigIssue> {
    let mut names = std::collections::HashSet::new();
    primitives
        .iter()
        .filter(|(_, p)| !names.insert(p.name()))
        .map(|(at, p)| {
            ConfigIssue::new(
                IssueCode::DuplicateName,
                format!("Duplicate name: {}", p.name()),
            )
            .at(format!("{at}.name"))
        })
        .collect()
}

/// Report every primitive that names an unknown restart policy (pure function).
///
/// The message names both the primitive and the offending value so a typo in a
/// large config is findable without bisecting the file.
fn restart_policy_issues(primitives: &[(String, &dyn PrimitiveConfig)]) -> Vec<ConfigIssue> {
    primitives
        .iter()
        .filter(|(_, p)| p.restart_config().policy().is_none())
        .map(|(at, p)| {
            ConfigIssue::new(
                IssueCode::InvalidRestartPolicy,
                format!(
                    "Invalid restart policy for primitive '{}': '{}' (expected one of {})",
                    p.name(),
                    p.restart_config().restart,
                    RestartPolicy::variants().join(", ")
                ),
            )
            .at(format!("{at}.restart"))
        })
        .collect()
}

/// Validate that a primitive name can form a message type segment (pure function).
///
/// The engine publishes `system.started.<name>`, `system.stopped.<name>` and
/// `system.error.<name>` for every primitive it manages. The last segment is the
/// configured name, so a name the SDK would reject as a `PrimitiveName` produces
/// a message type the SDK also rejects. The rule lives in the SDK, this reuses it
/// rather than restating it, and reports it before anything is spawned.
///
/// # Errors
///
/// Returns [`ConfigError::ValidationError`] naming the primitive and the rule.
fn validate_primitive_name(name: &str) -> Result<(), ConfigError> {
    PrimitiveName::new(name).map(|_| ()).map_err(|e| {
        ConfigError::ValidationError(format!(
            "{e}. A primitive name becomes the last segment of its \
             system.started.<name> event, so it must start with a lowercase letter and \
             use only lowercase letters, digits, hyphens, or underscores, at most {max} \
             characters",
            max = PrimitiveName::MAX_LENGTH
        ))
    })
}

/// Report every primitive whose name cannot form a message type (pure function).
fn name_issues(primitives: &[(String, &dyn PrimitiveConfig)]) -> Vec<ConfigIssue> {
    primitives
        .iter()
        .filter_map(|(at, p)| {
            validate_primitive_name(p.name()).err().map(|e| {
                let message = match e {
                    ConfigError::ValidationError(message) => message,
                    other => other.to_string(),
                };
                ConfigIssue::new(IssueCode::InvalidName, message).at(format!("{at}.name"))
            })
        })
        .collect()
}

/// Report every subscription topic that can never match (pure function).
///
/// Delegates the rule to the SDK so the engine and every primitive agree on
/// what a wildcard means: a single terminal `*`, or no `*` at all.
fn subscription_topic_issues(
    at: &str,
    name: &str,
    kind: &str,
    subscribes: &[String],
) -> Vec<ConfigIssue> {
    subscribes
        .iter()
        .enumerate()
        .filter_map(|(i, topic)| {
            emergent_client::classify_topic(topic).err().map(|e| {
                ConfigIssue::new(
                    IssueCode::InvalidSubscriptionTopic,
                    format!("{kind} '{name}' subscribes to an invalid topic: {e}"),
                )
                .at(format!("{at}.subscribes[{i}]"))
            })
        })
        .collect()
}

/// Report every enabled primitive whose executable is missing (impure function).
fn missing_path_issues(primitives: &[(String, &dyn PrimitiveConfig)]) -> Vec<ConfigIssue> {
    primitives
        .iter()
        .filter(|(_, p)| p.is_enabled() && !p.path().exists())
        .map(|(at, p)| ConfigIssue {
            code: IssueCode::PathNotFound,
            message: format!(
                "Path does not exist: {} (primitive '{}')",
                p.path().display(),
                p.name()
            ),
            path: Some(format!("{at}.path")),
            missing: Some(p.path().to_path_buf()),
        })
        .collect()
}

/// IPC connections the engine reserves on top of the one that every enabled
/// primitive holds.
///
/// Each enabled primitive connects once at startup and keeps that single
/// connection for the life of its process: publishing reuses the connection's
/// writer rather than opening another. The reserve covers the connections that
/// exist beyond that steady state:
///
/// - 1 for a restart. A primitive configured with `[sources.restart]` (or its
///   handler and sink counterparts) is replaced by a fresh process, and the
///   exited process's connection is not guaranteed to be reaped before the
///   replacement connects, so a restarting primitive can hold two for a moment.
/// - 3 for transient observers. `system.request.topology` and
///   `system.request.subscriptions` are answered over the same Unix socket, so
///   every CLI query and every topology-viewer refresh holds a connection for
///   the length of the request.
pub const RESERVED_IPC_CONNECTIONS: usize = 4;

/// The connection budget a topology of this size needs (pure function).
#[must_use]
pub const fn required_ipc_connections(enabled_primitives: usize) -> usize {
    enabled_primitives.saturating_add(RESERVED_IPC_CONNECTIONS)
}

/// Decide whether an effective connection limit can host a topology (pure function).
///
/// `max_connections` is the limit acton-reactive actually resolved, so it
/// already accounts for `[engine].max_connections`, for
/// the selected `ipc.toml`, and for Acton's own default. Returns an
/// error naming both numbers and the key to raise when the limit is too low.
///
/// # Errors
///
/// Returns [`ConfigError::ValidationError`] when `max_connections` is below
/// [`required_ipc_connections`] for this many primitives.
pub fn check_connection_capacity(
    enabled_primitives: usize,
    max_connections: usize,
) -> Result<(), ConfigError> {
    let required = required_ipc_connections(enabled_primitives);
    if max_connections >= required {
        return Ok(());
    }
    Err(ConfigError::ValidationError(format!(
        "IPC connection limit of {max_connections} is too low for {enabled_primitives} enabled \
         primitive(s). Each enabled primitive holds one connection for the life of its process, \
         and the engine reserves {RESERVED_IPC_CONNECTIONS} more for a restarting primitive and \
         for CLI or topology-viewer queries, so this topology needs at least {required} \
         connections. Raise [engine].max_connections to {required} or more."
    )))
}

/// Complete Emergent configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmergentConfig {
    /// Engine settings.
    #[serde(default)]
    pub engine: EngineConfig,

    /// Trusted roots and identities that require proof on each connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_identity: Option<crate::agent_identity::AgentIdentityConfig>,

    /// Event store settings.
    #[serde(default)]
    pub event_store: EventStoreConfig,

    /// Source definitions.
    #[serde(default, rename = "sources")]
    pub sources: Vec<SourceConfig>,

    /// Handler definitions.
    #[serde(default, rename = "handlers")]
    pub handlers: Vec<HandlerConfig>,

    /// Sink definitions.
    #[serde(default, rename = "sinks")]
    pub sinks: Vec<SinkConfig>,
}

impl EmergentConfig {
    /// Load configuration from a file.
    ///
    /// Paths in primitive configurations are expanded to resolve `~` to the
    /// user's home directory before validation.
    ///
    /// # Errors
    ///
    /// Returns the read or parse error, or the first issue
    /// [`Self::validate`] finds.
    pub fn load<P: AsRef<Path>>(path: P) -> Result<Self, ConfigError> {
        let config = Self::read(path)?;
        config.validate()?;
        Ok(config)
    }

    /// Load configuration from a TOML string.
    ///
    /// Paths in primitive configurations are expanded to resolve `~` to the
    /// user's home directory before validation.
    ///
    /// # Errors
    ///
    /// Returns the parse error, or the first issue [`Self::validate`] finds.
    pub fn parse(content: &str) -> Result<Self, ConfigError> {
        let config = Self::parse_unchecked(content)?;
        config.validate()?;
        Ok(config)
    }

    /// Read and resolve a configuration file without validating it.
    ///
    /// The schema still applies, so an unknown key is an error here. What is
    /// left out is [`Self::issues`], for a caller that wants every problem
    /// rather than the first: startup and `emergent validate` both read
    /// through this and then run the same checks.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::ReadError`] or [`ConfigError::ParseError`].
    pub fn read<P: AsRef<Path>>(path: P) -> Result<Self, ConfigError> {
        let content = std::fs::read_to_string(path)?;
        Self::parse_unchecked(&content)
    }

    /// Parse and resolve a TOML string without validating it.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::ParseError`] for invalid TOML or an unknown key.
    pub fn parse_unchecked(content: &str) -> Result<Self, ConfigError> {
        let mut config: EmergentConfig = toml::from_str(content)?;
        config.expand_paths();
        config.resolve_path_commands();
        config.resolve_event_store();
        Ok(config)
    }

    /// Expand tilde (`~`) in all primitive paths using the provided home directory (pure function).
    ///
    /// This creates a new configuration with all source, handler, and sink paths
    /// expanded. Useful for testing with a controlled home directory.
    #[must_use]
    pub fn with_expanded_paths(&self, home_dir: Option<&Path>) -> Self {
        let mut config = self.clone();
        for source in &mut config.sources {
            source.path = expand_tilde(&source.path, home_dir);
        }
        for handler in &mut config.handlers {
            handler.path = expand_tilde(&handler.path, home_dir);
        }
        for sink in &mut config.sinks {
            sink.path = expand_tilde(&sink.path, home_dir);
        }
        config
    }

    /// Expand tilde (`~`) in all primitive paths using the system home directory.
    ///
    /// Modifies the configuration in place, replacing `~` prefixes in source,
    /// handler, and sink paths with the user's actual home directory.
    pub fn expand_paths(&mut self) {
        let home = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf());
        let home_ref = home.as_deref();
        for source in &mut self.sources {
            source.path = expand_tilde(&source.path, home_ref);
        }
        for handler in &mut self.handlers {
            handler.path = expand_tilde(&handler.path, home_ref);
        }
        for sink in &mut self.sinks {
            sink.path = expand_tilde(&sink.path, home_ref);
        }
    }

    /// Resolve bare command names in all primitive paths via PATH lookup.
    ///
    /// For each source, handler, and sink, if the path is a bare command name
    /// (no `/` separator), attempts to resolve it to an absolute path using
    /// the system PATH. This allows configs to use `path = "uv"` instead of
    /// `path = "/usr/bin/uv"`.
    pub fn resolve_path_commands(&mut self) {
        for source in &mut self.sources {
            source.path = resolve_command_path(&source.path);
        }
        for handler in &mut self.handlers {
            handler.path = resolve_command_path(&handler.path);
        }
        for sink in &mut self.sinks {
            sink.path = resolve_command_path(&sink.path);
        }
    }

    /// Validate the configuration structure (pure function).
    ///
    /// Checks for duplicate names across all primitives without performing I/O.
    /// This is suitable for testing configuration validity without filesystem access.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::ValidationError`] for the first repeated name.
    pub fn validate_unique_names(&self) -> Result<(), ConfigError> {
        first_error(duplicate_name_issues(&located_primitives(self)))
    }

    /// Validate every primitive's `restart` value (pure function).
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::ValidationError`] for the first unknown policy.
    pub fn validate_restart_policies(&self) -> Result<(), ConfigError> {
        first_error(restart_policy_issues(&located_primitives(self)))
    }

    /// Validate that every primitive name can form a message type (pure function).
    ///
    /// Disabled primitives are checked too: the name is a structural property of
    /// the config, so enabling a primitive later must never be what breaks it.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::ValidationError`] for the first unusable name.
    pub fn validate_names(&self) -> Result<(), ConfigError> {
        first_error(name_issues(&located_primitives(self)))
    }

    /// Validate that all enabled primitive paths exist (impure function).
    ///
    /// Performs filesystem checks to verify executable paths exist.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::PathNotFound`] for the first missing executable.
    pub fn validate_paths(&self) -> Result<(), ConfigError> {
        first_error(missing_path_issues(&located_primitives(self)))
    }

    /// Validate every configured subscription topic (pure function).
    ///
    /// A topic is either a literal message type or a prefix selector ending in
    /// a single `*`. A `*` anywhere else, such as `system.*.error`, can never
    /// match a published message type, so the engine refuses the topology
    /// rather than starting a primitive that would sit idle forever.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::ValidationError`] naming the primitive and the
    /// topic that cannot match.
    pub fn validate_subscription_topics(&self) -> Result<(), ConfigError> {
        first_error(self.subscription_topic_issues())
    }

    /// Every subscription topic that can never match (pure function).
    fn subscription_topic_issues(&self) -> Vec<ConfigIssue> {
        let handlers = self.handlers.iter().enumerate().flat_map(|(i, h)| {
            subscription_topic_issues(&format!("handlers[{i}]"), &h.name, "handler", &h.subscribes)
        });
        let sinks = self.sinks.iter().enumerate().flat_map(|(i, s)| {
            subscription_topic_issues(&format!("sinks[{i}]"), &s.name, "sink", &s.subscribes)
        });
        handlers.chain(sinks).collect()
    }

    /// Every handler and sink as (location, name, subscribes, durable, restart).
    fn consumers(
        &self,
    ) -> impl Iterator<Item = (String, &str, &[String], &DurableConfig, &RestartConfig)> {
        let handlers = self.handlers.iter().enumerate().map(|(i, h)| {
            (
                format!("handlers[{i}]"),
                h.name.as_str(),
                h.subscribes.as_slice(),
                &h.durable,
                &h.restart,
            )
        });
        let sinks = self.sinks.iter().enumerate().map(|(i, s)| {
            (
                format!("sinks[{i}]"),
                s.name.as_str(),
                s.subscribes.as_slice(),
                &s.durable,
                &s.restart,
            )
        });
        handlers.chain(sinks)
    }

    /// Every durable subscription the engine could not honour (pure function).
    fn durable_issues(&self) -> Vec<ConfigIssue> {
        let mut issues = Vec::new();
        for (at, name, subscribes, durable, _) in self.consumers() {
            if !durable.durable {
                continue;
            }
            let mut report = |key: &str, reason: String| {
                issues.push(
                    ConfigIssue::new(
                        IssueCode::InvalidDurableSubscription,
                        format!("Durable primitive '{name}' {reason}"),
                    )
                    .at(format!("{at}.{key}")),
                );
            };
            if subscribes.is_empty() {
                report("subscribes", "must subscribe to at least one topic".into());
            }
            for (i, topic) in subscribes.iter().enumerate() {
                if !crate::durable::can_be_durable(topic) {
                    report(
                        &format!("subscribes[{i}]"),
                        format!(
                            "cannot hold '{topic}': only application topics and \
                             system.dead.* can be durable. Subscribe to it from another primitive"
                        ),
                    );
                }
            }
            let limits = durable.limits();
            if limits.ack_timeout_ms == 0 {
                report(
                    "durable_ack_timeout_ms",
                    "needs durable_ack_timeout_ms of at least 1".into(),
                );
            }
            if limits.max_deliveries == 0 {
                report(
                    "durable_max_deliveries",
                    "needs durable_max_deliveries of at least 1".into(),
                );
            }
        }
        issues
    }

    /// Durable settings that load but do not do what they look like (pure
    /// function). Startup logs these and carries on.
    #[must_use]
    pub fn durable_warnings(&self) -> Vec<ConfigIssue> {
        self.consumers()
            .filter_map(|(at, name, _, durable, restart)| {
                let (key, message) = if !durable.durable {
                    let key = durable.tuning_key()?;
                    (
                        key,
                        format!("'{name}' sets {key} without durable = true, so it has no effect"),
                    )
                } else if restart.policy() == Some(RestartPolicy::Never) {
                    (
                        "restart",
                        format!(
                            "Durable primitive '{name}' has restart = \"never\": if it crashes, \
                             its events wait until the engine is next started. Set \
                             restart = \"on-failure\" to have them redelivered"
                        ),
                    )
                } else {
                    return None;
                };
                Some(
                    ConfigIssue::new(IssueCode::DurableSubscriptionIneffective, message)
                        .at(format!("{at}.{key}")),
                )
            })
            .collect()
    }

    /// The durable subscriptions of the enabled handlers and sinks.
    #[must_use]
    pub fn durable_subscriptions(&self) -> Vec<crate::durable::Subscription> {
        let handlers = self
            .enabled_handlers()
            .map(|h| (&h.name, &h.subscribes, &h.durable));
        let sinks = self
            .enabled_sinks()
            .map(|s| (&s.name, &s.subscribes, &s.durable));
        handlers
            .chain(sinks)
            .filter(|(_, _, durable)| durable.durable)
            .map(|(name, topics, durable)| crate::durable::Subscription {
                name: name.clone(),
                topics: topics.clone(),
                limits: durable.limits(),
            })
            .collect()
    }

    /// Every `[engine].api_allowed_hosts` problem, one per bad entry, in list
    /// order (pure function).
    fn allowed_host_issues(&self) -> Vec<ConfigIssue> {
        self.engine
            .api_allowed_hosts
            .iter()
            .enumerate()
            .filter_map(|(i, value)| {
                crate::api_host::parse_allowed_host(value)
                    .err()
                    .map(|message| {
                        ConfigIssue::new(IssueCode::InvalidApiAllowedHost, message)
                            .at(format!("engine.api_allowed_hosts[{i}]"))
                    })
            })
            .collect()
    }

    /// Every problem the configuration has on its own, in the order startup
    /// reports them.
    ///
    /// These are the rules that need nothing but the file: names, duplicate
    /// names, restart policies, subscription topics, `api_allowed_hosts`, and,
    /// unless `paths` is [`PathCheck::Skip`], that each enabled primitive's
    /// executable exists. The connection-capacity check also needs the limit
    /// acton-reactive resolves, so it lives in [`crate::preflight`], which is
    /// what startup and `emergent validate` both call.
    #[must_use]
    pub fn issues(&self, paths: PathCheck) -> Vec<ConfigIssue> {
        let primitives = located_primitives(self);
        let mut issues = name_issues(&primitives);
        issues.extend(duplicate_name_issues(&primitives));
        issues.extend(restart_policy_issues(&primitives));
        issues.extend(self.subscription_topic_issues());
        issues.extend(self.durable_issues());
        issues.extend(self.allowed_host_issues());
        if let Err(issue) = self.replay_policy() {
            issues.push(issue);
        }
        if let Err(issue) = self.agent_policy() {
            issues.push(issue);
        }
        if paths == PathCheck::Check {
            issues.extend(missing_path_issues(&primitives));
        }
        issues
    }

    /// Validate the configuration (combines structure and path validation).
    ///
    /// This is a convenience method that runs both pure validation (name rules,
    /// duplicate names, restart policies and subscription topics) and impure
    /// validation (path existence checks), and returns the first issue
    /// [`Self::issues`] finds.
    ///
    /// # Errors
    ///
    /// Returns the first issue as a [`ConfigError`].
    pub fn validate(&self) -> Result<(), ConfigError> {
        first_error(self.issues(PathCheck::Check))
    }

    /// Check that every `[engine].api_allowed_hosts` entry is a host name.
    ///
    /// The decision is [`crate::api_host::parse_allowed_hosts`]; this only
    /// turns its message into a [`ConfigError`], so a typo is a load error
    /// naming the value rather than a name that is listed and never matches.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::ValidationError`] naming the first bad value.
    pub fn validate_allowed_hosts(&self) -> Result<(), ConfigError> {
        first_error(self.allowed_host_issues())
    }

    /// The `api_allowed_hosts` list in the spelling a browser sends.
    ///
    /// Validation has already run by the time the API starts, so a value that
    /// cannot be parsed here cannot exist; an empty list is the right answer
    /// for it either way, since it only ever widens what is answered.
    #[must_use]
    pub fn allowed_api_hosts(&self) -> Vec<String> {
        crate::api_host::parse_allowed_hosts(&self.engine.api_allowed_hosts).unwrap_or_default()
    }

    /// Resolve event store paths to XDG data directory if set to "auto" (pure function).
    ///
    /// Replaces sentinel defaults with `{data_dir}/{engine_name}/logs` and
    /// `{data_dir}/{engine_name}/events.db`. Explicit paths are left unchanged.
    #[must_use]
    pub fn with_resolved_event_store(&self, data_dir: Option<&Path>) -> Self {
        let mut config = self.clone();
        config.resolve_event_store_paths(data_dir);
        config
    }

    /// Resolve event store paths in place.
    ///
    /// If `json_log_dir` or `sqlite_path` is the sentinel value "auto",
    /// replaces it with an XDG-compliant path under the data directory
    /// namespaced by engine name.
    pub fn resolve_event_store_paths(&mut self, data_dir: Option<&Path>) {
        if self.event_store.json_log_dir == Path::new(EVENT_STORE_SENTINEL_LOG_DIR) {
            if let Some(dir) = data_dir {
                self.event_store.json_log_dir = dir.join(&self.engine.name).join("logs");
            } else {
                self.event_store.json_log_dir = PathBuf::from("./logs");
            }
        }
        if self.event_store.sqlite_path == Path::new(EVENT_STORE_SENTINEL_SQLITE) {
            if let Some(dir) = data_dir {
                self.event_store.sqlite_path = dir.join(&self.engine.name).join("events.db");
            } else {
                self.event_store.sqlite_path = PathBuf::from("./events.db");
            }
        }
    }

    /// Resolve event store paths using system XDG directories.
    ///
    /// Uses `~/.local/share/emergent/{engine_name}/` as the base directory.
    pub fn resolve_event_store(&mut self) {
        let data_dir = directories::ProjectDirs::from("ai", "govcraft", "emergent")
            .map(|dirs| dirs.data_dir().to_path_buf());
        self.resolve_event_store_paths(data_dir.as_deref());
    }

    /// Resolve the socket path given an optional runtime directory (pure function).
    ///
    /// If `socket_path` is "auto", uses the provided runtime directory or falls back to `/tmp`.
    /// Otherwise, returns the configured socket path directly.
    ///
    /// This is useful for testing and deterministic path resolution.
    #[must_use]
    pub fn resolve_socket_path(&self, runtime_dir: Option<&Path>) -> PathBuf {
        if self.engine.socket_path == "auto" {
            if let Some(dir) = runtime_dir {
                dir.join(format!("{}.sock", self.engine.name))
            } else {
                PathBuf::from(format!("/tmp/{}.sock", self.engine.name))
            }
        } else {
            PathBuf::from(&self.engine.socket_path)
        }
    }

    /// Get the resolved socket path using system directories.
    ///
    /// Uses XDG runtime directory if available, otherwise falls back to `/tmp`.
    #[must_use]
    pub fn socket_path(&self) -> PathBuf {
        let runtime_dir = directories::BaseDirs::new()
            .and_then(|dirs| dirs.runtime_dir().map(|p| p.to_path_buf()));
        self.resolve_socket_path(runtime_dir.as_deref())
    }

    /// Get enabled sources.
    pub fn enabled_sources(&self) -> impl Iterator<Item = &SourceConfig> {
        self.sources.iter().filter(|s| s.enabled)
    }

    /// Get enabled handlers.
    pub fn enabled_handlers(&self) -> impl Iterator<Item = &HandlerConfig> {
        self.handlers.iter().filter(|h| h.enabled)
    }

    /// Get enabled sinks.
    pub fn enabled_sinks(&self) -> impl Iterator<Item = &SinkConfig> {
        self.sinks.iter().filter(|s| s.enabled)
    }

    /// How many primitives will be spawned, and so how many IPC connections
    /// the topology holds in its steady state (pure function).
    #[must_use]
    pub fn enabled_primitive_count(&self) -> usize {
        self.enabled_sources().count()
            + self.enabled_handlers().count()
            + self.enabled_sinks().count()
    }

    /// Check this topology against the connection limit acton-reactive resolved.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::ValidationError`] when the limit cannot host the
    /// enabled primitives plus [`RESERVED_IPC_CONNECTIONS`].
    pub fn check_connection_capacity(&self, max_connections: usize) -> Result<(), ConfigError> {
        check_connection_capacity(self.enabled_primitive_count(), max_connections)
    }

    /// Build the declaration lookup the broker consults on every publish.
    ///
    /// Every configured primitive is included, enabled or not, because what is
    /// enforced is the declaration rather than whether the engine started the
    /// process. A duplicate name is impossible here: [`Self::validate`] rejects
    /// one before this is ever called.
    #[must_use]
    pub fn declaration_table(&self) -> DeclarationTable {
        let sources = self.sources.iter().map(|s| {
            (
                s.name.clone(),
                Declarations::new(PrimitiveKind::Source, &s.publishes, &[]),
            )
        });
        let handlers = self.handlers.iter().map(|h| {
            (
                h.name.clone(),
                Declarations::new(PrimitiveKind::Handler, &h.publishes, &h.subscribes),
            )
        });
        let sinks = self.sinks.iter().map(|s| {
            (
                s.name.clone(),
                Declarations::new(PrimitiveKind::Sink, &[], &s.subscribes),
            )
        });

        DeclarationTable::new(
            self.engine.enforce_declarations,
            sources.chain(handlers).chain(sinks),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declarations::{Operation, Verdict};

    #[test]
    fn connection_capacity_covers_every_primitive_plus_the_reserve() {
        // (enabled primitives, effective limit, expected to pass)
        let cases = [
            (0_usize, 0_usize, false),
            (0, RESERVED_IPC_CONNECTIONS - 1, false),
            (0, RESERVED_IPC_CONNECTIONS, true),
            (1, RESERVED_IPC_CONNECTIONS, false),
            (6, 3, false),
            (6, 9, false),
            (6, 10, true),
            (6, 1024, true),
            (100, 100, false),
            (100, 104, true),
            (1020, 1024, true),
            (1021, 1024, false),
        ];

        for (primitives, limit, expected_ok) in cases {
            let result = check_connection_capacity(primitives, limit);
            assert_eq!(
                result.is_ok(),
                expected_ok,
                "{primitives} primitive(s) under a limit of {limit} should be ok={expected_ok}, got {result:?}"
            );
        }
    }

    #[test]
    fn required_connections_is_the_primitive_count_plus_the_reserve() {
        assert_eq!(required_ipc_connections(0), RESERVED_IPC_CONNECTIONS);
        assert_eq!(required_ipc_connections(6), 6 + RESERVED_IPC_CONNECTIONS);
        // Saturating, so an absurd count cannot wrap into a passing budget.
        assert_eq!(required_ipc_connections(usize::MAX), usize::MAX);
        assert!(check_connection_capacity(usize::MAX, usize::MAX - 1).is_err());
    }

    #[test]
    fn a_capacity_failure_names_both_numbers_and_the_key_to_raise() {
        let Err(err) = check_connection_capacity(6, 3) else {
            panic!("a limit of 3 cannot host 6 primitives");
        };
        let message = err.to_string();
        assert!(message.contains('3'), "{message}");
        assert!(message.contains('6'), "{message}");
        assert!(message.contains("10"), "{message}");
        assert!(message.contains("[engine].max_connections"), "{message}");
    }

    #[test]
    fn enforce_declarations_defaults_to_off_and_parses_every_mode()
    -> Result<(), Box<dyn std::error::Error>> {
        let config = EmergentConfig::parse(
            r#"
[engine]
name = "test"
"#,
        )?;
        assert_eq!(config.engine.enforce_declarations, EnforcementMode::Off);

        for (spelling, expected) in [
            ("off", EnforcementMode::Off),
            ("warn", EnforcementMode::Warn),
            ("strict", EnforcementMode::Strict),
        ] {
            let config = EmergentConfig::parse(&format!(
                r#"
[engine]
name = "test"
enforce_declarations = "{spelling}"
"#
            ))?;
            assert_eq!(config.engine.enforce_declarations, expected, "{spelling}");
        }
        Ok(())
    }

    #[test]
    fn an_unknown_enforcement_mode_is_a_load_error() {
        let Err(err) = EmergentConfig::parse(
            r#"
[engine]
enforce_declarations = "paranoid"
"#,
        ) else {
            panic!("'paranoid' is not a mode");
        };
        let message = err.to_string();
        assert!(message.contains("enforce_declarations"), "{message}");
    }

    #[test]
    fn api_allowed_hosts_defaults_to_empty_and_keeps_what_it_is_given()
    -> Result<(), Box<dyn std::error::Error>> {
        let config = EmergentConfig::parse(
            r#"
[engine]
name = "test"
"#,
        )?;
        assert!(config.engine.api_allowed_hosts.is_empty());
        assert!(config.validate_allowed_hosts().is_ok());
        assert!(config.allowed_api_hosts().is_empty());

        let config = EmergentConfig::parse(
            r#"
[engine]
name = "test"
api_allowed_hosts = ["App.Example.", "viewer.internal"]
"#,
        )?;
        assert!(config.validate_allowed_hosts().is_ok());
        // Stored the way a browser sends it, so that it can match.
        assert_eq!(
            config.allowed_api_hosts(),
            vec!["app.example".to_owned(), "viewer.internal".to_owned()]
        );
        Ok(())
    }

    #[test]
    fn an_api_allowed_host_that_is_not_a_host_name_is_a_load_error() {
        // A value with a scheme, a port or a wildcard would be listed and
        // never match anything, so it fails the load rather than sit there
        // looking like it works.
        for value in ["https://app.example", "app.example:8080", "*.app.example"] {
            let Err(err) = EmergentConfig::parse(&format!(
                r#"
[engine]
name = "test"
api_allowed_hosts = ["{value}"]
"#
            )) else {
                panic!("{value} is not a host name");
            };
            let message = err.to_string();
            assert!(message.contains(value), "{message}");
            assert!(message.contains("api_allowed_hosts"), "{message}");
        }
    }

    #[test]
    fn every_bad_api_allowed_host_is_its_own_issue_at_its_index() -> Result<(), ConfigError> {
        let config: EmergentConfig = toml::from_str(
            r#"
[engine]
name = "test"
api_allowed_hosts = ["https://a.example", "ok.example", "https://b.example"]
"#,
        )
        .map_err(|e| ConfigError::ValidationError(e.to_string()))?;
        let issues = config.issues(PathCheck::Skip);
        let found: Vec<_> = issues
            .iter()
            .map(|i| (i.code, i.path.clone().unwrap_or_default()))
            .collect();
        assert_eq!(
            found,
            vec![
                (
                    IssueCode::InvalidApiAllowedHost,
                    "engine.api_allowed_hosts[0]".to_string()
                ),
                (
                    IssueCode::InvalidApiAllowedHost,
                    "engine.api_allowed_hosts[2]".to_string()
                ),
            ]
        );
        assert!(issues[0].message.contains("https://a.example"));
        assert!(issues[1].message.contains("https://b.example"));

        // Startup still refuses on the first bad entry alone.
        let Err(err) = config.validate_allowed_hosts() else {
            panic!("two bad hosts should fail validation");
        };
        let message = err.to_string();
        assert!(message.contains("https://a.example"), "{message}");
        assert!(!message.contains("https://b.example"), "{message}");
        Ok(())
    }

    #[test]
    fn the_declaration_table_carries_every_configured_primitive()
    -> Result<(), Box<dyn std::error::Error>> {
        let config = EmergentConfig::parse(
            r#"
[engine]
enforce_declarations = "strict"

[[sources]]
name = "timer"
path = "/bin/sh"
publishes = ["timer.tick"]

[[handlers]]
name = "filter"
path = "/bin/sh"
subscribes = ["timer.tick"]
publishes = ["timer.filtered"]

[[sinks]]
name = "console"
path = "/bin/sh"
enabled = false
subscribes = ["timer.filtered"]
"#,
        )?;

        let table = config.declaration_table();
        assert_eq!(table.mode(), EnforcementMode::Strict);
        // The disabled sink is present too: the declaration is what binds.
        assert_eq!(table.len(), 3);

        assert_eq!(
            table
                .check(Some("timer"), Operation::Publish, "timer.tick")
                .verdict,
            Verdict::Declared
        );
        assert_eq!(
            table
                .check(Some("timer"), Operation::Publish, "timer.tock")
                .verdict,
            Verdict::Undeclared
        );
        assert_eq!(
            table
                .check(Some("console"), Operation::Publish, "timer.filtered")
                .verdict,
            Verdict::KindCannot
        );
        assert_eq!(
            table
                .check(Some("filter"), Operation::Subscribe, "timer.tick")
                .verdict,
            Verdict::Declared
        );
        Ok(())
    }

    #[test]
    fn max_connections_is_optional_and_absent_by_default() -> Result<(), Box<dyn std::error::Error>>
    {
        let config = EmergentConfig::parse(
            r#"
[engine]
name = "test"
"#,
        )?;
        assert_eq!(config.engine.max_connections, None);

        let config = EmergentConfig::parse(
            r#"
[engine]
name = "test"
max_connections = 32
"#,
        )?;
        assert_eq!(config.engine.max_connections, Some(32));
        Ok(())
    }

    #[test]
    fn ipc_rate_limits_require_positive_u32_values() -> Result<(), ConfigError> {
        let defaults = EmergentConfig::parse("[engine]")?.engine;
        assert_eq!(defaults.requests_per_second, None);
        assert_eq!(defaults.burst_size, None);

        for key in ["requests_per_second", "burst_size"] {
            for invalid in ["0", "-1", "4294967296", "2.5"] {
                let text = format!("[engine]\n{key} = {invalid}");
                assert!(
                    matches!(
                        EmergentConfig::parse(&text),
                        Err(ConfigError::ParseError(_))
                    ),
                    "{text}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_topology_is_checked_against_the_effective_limit() -> Result<(), Box<dyn std::error::Error>>
    {
        let toml = r#"
[engine]
name = "test"

[[sources]]
name = "timer"
path = "/bin/true"
publishes = ["tick"]

[[handlers]]
name = "filter"
path = "/bin/true"
subscribes = ["tick"]
publishes = ["tick.out"]

[[sinks]]
name = "console"
path = "/bin/true"
subscribes = ["tick.out"]

[[sinks]]
name = "disabled-console"
path = "/bin/true"
enabled = false
subscribes = ["tick.out"]
"#;
        let config = EmergentConfig::parse(toml)?;

        // The disabled sink spawns no process, so it holds no connection.
        assert_eq!(config.enabled_primitive_count(), 3);

        assert!(config.check_connection_capacity(3).is_err());
        assert!(config.check_connection_capacity(6).is_err());
        assert!(config.check_connection_capacity(7).is_ok());
        Ok(())
    }

    #[test]
    fn a_terminal_wildcard_topic_is_accepted() -> Result<(), Box<dyn std::error::Error>> {
        let toml = r#"
[engine]
name = "test"

[[sinks]]
name = "watchdog"
path = "/bin/true"
subscribes = ["system.started.*", "tick.out", "*"]
"#;
        let config = EmergentConfig::parse(toml)?;
        config.validate_subscription_topics()?;
        Ok(())
    }

    #[test]
    fn a_mid_string_wildcard_topic_fails_the_config() {
        let toml = r#"
[engine]
name = "test"

[[sinks]]
name = "watchdog"
path = "/bin/true"
subscribes = ["system.*.error"]
"#;
        let Err(error) = EmergentConfig::parse(toml) else {
            panic!("a topic that can never match must not load");
        };
        let message = error.to_string();
        assert!(message.contains("watchdog"), "got: {message}");
        assert!(message.contains("system.*.error"), "got: {message}");
    }

    #[test]
    fn a_mid_string_wildcard_on_a_handler_fails_the_config() {
        let toml = r#"
[engine]
name = "test"

[[handlers]]
name = "router"
path = "/bin/true"
subscribes = ["*.tick"]
publishes = ["out"]
"#;
        let Err(error) = EmergentConfig::parse(toml) else {
            panic!("a topic that can never match must not load");
        };
        let message = error.to_string();
        assert!(message.contains("router"), "got: {message}");
        assert!(message.contains("*.tick"), "got: {message}");
    }

    #[test]
    fn test_parse_minimal_config() -> Result<(), Box<dyn std::error::Error>> {
        let toml = r#"
[engine]
name = "test"
"#;
        let config = EmergentConfig::parse(toml)?;
        assert_eq!(config.engine.name, "test");
        assert_eq!(config.engine.wire_format, None);
        Ok(())
    }

    #[test]
    fn test_parse_full_config() -> Result<(), Box<dyn std::error::Error>> {
        let toml = r#"
[engine]
name = "emergent"
socket_path = "auto"
wire_format = "messagepack"
api_port = 9000

[event_store]
json_log_dir = "./logs"
sqlite_path = "./events.db"
retention_days = 30

[[sources]]
name = "timer"
path = "/bin/true"
args = ["--interval", "5s"]
enabled = true
publishes = ["timer.tick"]

[[handlers]]
name = "filter"
path = "/bin/true"
enabled = true
subscribes = ["timer.tick"]
publishes = ["timer.filtered"]

[[sinks]]
name = "logger"
path = "/bin/true"
enabled = true
subscribes = ["timer.filtered"]
"#;

        let config = EmergentConfig::parse(toml)?;
        assert_eq!(config.engine.api_port, 9000);
        assert_eq!(config.sources.len(), 1);
        assert_eq!(config.handlers.len(), 1);
        assert_eq!(config.sinks.len(), 1);
        assert_eq!(config.sources[0].name, "timer");
        assert_eq!(config.handlers[0].subscribes, vec!["timer.tick"]);
        assert_eq!(config.sinks[0].subscribes, vec!["timer.filtered"]);
        Ok(())
    }

    #[test]
    fn test_wire_format_parsing() -> Result<(), Box<dyn std::error::Error>> {
        let json_config = r#"
[engine]
wire_format = "json"
"#;
        let config = EmergentConfig::parse(json_config)?;
        assert_eq!(config.engine.wire_format, Some(WireFormat::Json));

        let msgpack_config = r#"
[engine]
wire_format = "messagepack"
"#;
        let config = EmergentConfig::parse(msgpack_config)?;
        assert_eq!(config.engine.wire_format, Some(WireFormat::Messagepack));
        Ok(())
    }

    #[test]
    fn wire_format_warning_is_silent_when_the_key_is_absent() {
        assert_eq!(wire_format_warning(None), None);
    }

    #[test]
    fn wire_format_warning_names_the_setting_and_the_real_format() {
        let json = wire_format_warning(Some(WireFormat::Json)).unwrap_or_default();
        assert!(json.contains("wire_format = \"json\""), "got: {json}");
        assert!(json.contains("no effect"), "got: {json}");
        assert!(json.contains("MessagePack"), "got: {json}");

        let msgpack = wire_format_warning(Some(WireFormat::Messagepack)).unwrap_or_default();
        assert!(
            msgpack.contains("wire_format = \"messagepack\""),
            "got: {msgpack}"
        );
    }

    #[test]
    fn unknown_engine_key_is_a_load_error_naming_the_key() {
        let toml = r#"
[engine]
name = "test"
not_a_real_key = true
"#;
        let Err(error) = EmergentConfig::parse(toml) else {
            panic!("expected an unknown key to fail the load");
        };
        let message = error.to_string();
        assert!(message.contains("not_a_real_key"), "got: {message}");
    }

    #[test]
    fn unknown_event_store_key_is_a_load_error() {
        let toml = r#"
[event_store]
retension_days = 7
"#;
        let Err(error) = EmergentConfig::parse(toml) else {
            panic!("expected a misspelled retention key to fail the load");
        };
        let message = error.to_string();
        assert!(message.contains("retension_days"), "got: {message}");
        assert!(message.contains("retention_days"), "got: {message}");
    }

    #[test]
    fn restart_keys_load_under_the_strict_schema() -> Result<(), ConfigError> {
        let toml = r#"
[[handlers]]
name = "filter"
path = "/bin/true"
subscribes = ["timer.tick"]
restart = "on-failure"
restart_backoff_ms = 250
restart_max_retries = 7
"#;
        let config = EmergentConfig::parse(toml)?;
        let restart = &config.handlers[0].restart;
        assert_eq!(restart.restart, "on-failure");
        assert_eq!(restart.restart_backoff_ms, 250);
        assert_eq!(restart.restart_max_retries, 7);
        Ok(())
    }

    #[test]
    fn misspelled_restart_key_is_a_load_error() {
        for table in ["sources", "handlers", "sinks"] {
            let toml = format!(
                r#"
[[{table}]]
name = "p"
path = "/bin/true"
restart = "always"
restart_backof_ms = 250
"#
            );
            let Err(error) = EmergentConfig::parse(&toml) else {
                panic!("expected a misspelled restart key to fail the load in [[{table}]]");
            };
            let message = error.to_string();
            assert!(message.contains("restart_backof_ms"), "got: {message}");
        }
    }

    #[test]
    fn unknown_primitive_key_is_a_load_error() {
        let toml = r#"
[[handlers]]
name = "filter"
path = "/bin/true"
subscribe = ["timer.tick"]
"#;
        let Err(error) = EmergentConfig::parse(toml) else {
            panic!("expected a singular subscribe key to fail the load");
        };
        let message = error.to_string();
        assert!(message.contains("subscribe"), "got: {message}");
    }

    #[test]
    fn unknown_top_level_table_is_a_load_error() {
        let toml = r#"
[engines]
name = "test"
"#;
        let Err(error) = EmergentConfig::parse(toml) else {
            panic!("expected an unknown top-level table to fail the load");
        };
        let message = error.to_string();
        assert!(message.contains("engines"), "got: {message}");
    }

    #[test]
    fn test_validate_unique_names_success() {
        let config = EmergentConfig {
            sources: vec![SourceConfig {
                name: "source1".to_string(),
                path: PathBuf::from("/bin/true"),
                args: vec![],
                enabled: true,
                publishes: vec![],
                env: std::collections::HashMap::new(),
                restart: RestartConfig::default(),
            }],
            handlers: vec![HandlerConfig {
                name: "handler1".to_string(),
                path: PathBuf::from("/bin/true"),
                args: vec![],
                enabled: true,
                subscribes: vec![],
                publishes: vec![],
                env: std::collections::HashMap::new(),
                unwrap_stdout: false,
                restart: RestartConfig::default(),
                durable: DurableConfig::default(),
            }],
            sinks: vec![SinkConfig {
                name: "sink1".to_string(),
                path: PathBuf::from("/bin/true"),
                args: vec![],
                enabled: true,
                subscribes: vec![],
                env: std::collections::HashMap::new(),
                unwrap_stdout: false,
                restart: RestartConfig::default(),
                durable: DurableConfig::default(),
            }],
            ..Default::default()
        };

        // Pure validation should pass with unique names
        assert!(config.validate_unique_names().is_ok());
    }

    #[test]
    fn test_validate_unique_names_duplicate_source() {
        let config = EmergentConfig {
            sources: vec![
                SourceConfig {
                    name: "duplicate".to_string(),
                    path: PathBuf::from("/bin/true"),
                    args: vec![],
                    enabled: true,
                    publishes: vec![],
                    env: std::collections::HashMap::new(),
                    restart: RestartConfig::default(),
                },
                SourceConfig {
                    name: "duplicate".to_string(),
                    path: PathBuf::from("/bin/true"),
                    args: vec![],
                    enabled: true,
                    publishes: vec![],
                    env: std::collections::HashMap::new(),
                    restart: RestartConfig::default(),
                },
            ],
            ..Default::default()
        };

        let Err(err) = config.validate_unique_names() else {
            panic!("expected duplicate name validation to fail");
        };
        assert!(err.to_string().contains("Duplicate name: duplicate"));
    }

    #[test]
    fn test_validate_unique_names_cross_kind_duplicate() {
        let config = EmergentConfig {
            sources: vec![SourceConfig {
                name: "shared_name".to_string(),
                path: PathBuf::from("/bin/true"),
                args: vec![],
                enabled: true,
                publishes: vec![],
                env: std::collections::HashMap::new(),
                restart: RestartConfig::default(),
            }],
            sinks: vec![SinkConfig {
                name: "shared_name".to_string(),
                path: PathBuf::from("/bin/true"),
                args: vec![],
                enabled: true,
                subscribes: vec![],
                env: std::collections::HashMap::new(),
                unwrap_stdout: false,
                restart: RestartConfig::default(),
                durable: DurableConfig::default(),
            }],
            ..Default::default()
        };

        // Cross-kind duplicates should also fail
        let result = config.validate_unique_names();
        assert!(result.is_err());
    }

    #[test]
    fn test_resolve_socket_path_explicit() {
        let config = EmergentConfig {
            engine: EngineConfig {
                name: "test-engine".to_string(),
                socket_path: "/custom/path.sock".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };

        // Explicit path ignores runtime_dir
        let path = config.resolve_socket_path(Some(Path::new("/run/user/1000")));
        assert_eq!(path, PathBuf::from("/custom/path.sock"));

        // Explicit path also works with None
        let path = config.resolve_socket_path(None);
        assert_eq!(path, PathBuf::from("/custom/path.sock"));
    }

    #[test]
    fn test_resolve_socket_path_auto_with_runtime_dir() {
        let config = EmergentConfig {
            engine: EngineConfig {
                name: "my-engine".to_string(),
                socket_path: "auto".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };

        // With runtime directory provided
        let path = config.resolve_socket_path(Some(Path::new("/run/user/1000")));
        assert_eq!(path, PathBuf::from("/run/user/1000/my-engine.sock"));
    }

    #[test]
    fn test_resolve_socket_path_auto_fallback() {
        let config = EmergentConfig {
            engine: EngineConfig {
                name: "fallback-engine".to_string(),
                socket_path: "auto".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };

        // Without runtime directory, falls back to /tmp
        let path = config.resolve_socket_path(None);
        assert_eq!(path, PathBuf::from("/tmp/fallback-engine.sock"));
    }

    #[test]
    fn test_primitive_config_trait() {
        let source = SourceConfig {
            name: "my-source".to_string(),
            path: PathBuf::from("/usr/bin/source"),
            args: vec![],
            enabled: true,
            publishes: vec![],
            env: std::collections::HashMap::new(),
            restart: RestartConfig::default(),
        };

        // Test trait implementation
        assert_eq!(source.name(), "my-source");
        assert_eq!(source.path(), Path::new("/usr/bin/source"));
        assert!(source.is_enabled());
    }

    #[test]
    fn test_expand_tilde_home_only() {
        let home = Path::new("/home/user");
        let result = expand_tilde(Path::new("~"), Some(home));
        assert_eq!(result, PathBuf::from("/home/user"));
    }

    #[test]
    fn test_expand_tilde_home_subpath() {
        let home = Path::new("/home/user");
        let result = expand_tilde(Path::new("~/bin/app"), Some(home));
        assert_eq!(result, PathBuf::from("/home/user/bin/app"));
    }

    #[test]
    fn test_expand_tilde_absolute_unchanged() {
        let home = Path::new("/home/user");
        let result = expand_tilde(Path::new("/absolute/path"), Some(home));
        assert_eq!(result, PathBuf::from("/absolute/path"));
    }

    #[test]
    fn test_expand_tilde_relative_unchanged() {
        let home = Path::new("/home/user");
        let result = expand_tilde(Path::new("relative/path"), Some(home));
        assert_eq!(result, PathBuf::from("relative/path"));
    }

    #[test]
    fn test_expand_tilde_no_home_dir() {
        let result = expand_tilde(Path::new("~/bin/app"), None);
        assert_eq!(result, PathBuf::from("~/bin/app"));
    }

    #[test]
    fn test_expand_tilde_user_format_unchanged() {
        // ~username/path format is not expanded (would require passwd lookup)
        let home = Path::new("/home/user");
        let result = expand_tilde(Path::new("~other/bin/app"), Some(home));
        assert_eq!(result, PathBuf::from("~other/bin/app"));
    }

    #[test]
    fn test_expand_tilde_in_middle_unchanged() {
        let home = Path::new("/home/user");
        let result = expand_tilde(Path::new("foo/~/bar"), Some(home));
        assert_eq!(result, PathBuf::from("foo/~/bar"));
    }

    #[test]
    fn test_with_expanded_paths() {
        let home = Path::new("/home/testuser");
        let config = EmergentConfig {
            sources: vec![SourceConfig {
                name: "src1".to_string(),
                path: PathBuf::from("~/bin/source"),
                args: vec![],
                enabled: true,
                publishes: vec![],
                env: std::collections::HashMap::new(),
                restart: RestartConfig::default(),
            }],
            handlers: vec![HandlerConfig {
                name: "handler1".to_string(),
                path: PathBuf::from("~/.local/bin/handler"),
                args: vec![],
                enabled: true,
                subscribes: vec![],
                publishes: vec![],
                env: std::collections::HashMap::new(),
                unwrap_stdout: false,
                restart: RestartConfig::default(),
                durable: DurableConfig::default(),
            }],
            sinks: vec![SinkConfig {
                name: "sink1".to_string(),
                path: PathBuf::from("/absolute/sink"),
                args: vec![],
                enabled: true,
                subscribes: vec![],
                env: std::collections::HashMap::new(),
                unwrap_stdout: false,
                restart: RestartConfig::default(),
                durable: DurableConfig::default(),
            }],
            ..Default::default()
        };

        let expanded = config.with_expanded_paths(Some(home));

        assert_eq!(
            expanded.sources[0].path,
            PathBuf::from("/home/testuser/bin/source")
        );
        assert_eq!(
            expanded.handlers[0].path,
            PathBuf::from("/home/testuser/.local/bin/handler")
        );
        // Absolute path should remain unchanged
        assert_eq!(expanded.sinks[0].path, PathBuf::from("/absolute/sink"));
    }

    #[test]
    fn test_parse_expands_tilde_paths() {
        // This test verifies that parse() expands tildes
        // We can't easily verify the actual expansion without mocking,
        // but we can verify the path doesn't stay as ~/... when a home exists
        let toml = r#"
[engine]
name = "test"

[[sources]]
name = "src"
path = "/bin/true"
enabled = true
"#;
        // This should parse without error (path exists)
        let result = EmergentConfig::parse(toml);
        assert!(result.is_ok());
    }

    #[test]
    fn test_resolve_command_path_absolute_unchanged() {
        let path = Path::new("/usr/bin/something");
        let result = resolve_command_path(path);
        assert_eq!(result, PathBuf::from("/usr/bin/something"));
    }

    #[test]
    fn test_resolve_command_path_relative_unchanged() {
        let path = Path::new("./target/release/timer");
        let result = resolve_command_path(path);
        assert_eq!(result, PathBuf::from("./target/release/timer"));
    }

    #[test]
    fn test_resolve_command_path_bare_resolves() {
        // "true" is a standard Unix command that should be on PATH
        let result = resolve_command_path(Path::new("true"));
        assert!(
            result.is_absolute(),
            "Expected absolute path, got: {result:?}"
        );
    }

    #[test]
    fn test_resolve_command_path_bare_not_found() {
        let path = Path::new("nonexistent_xyz_12345");
        let result = resolve_command_path(path);
        assert_eq!(result, PathBuf::from("nonexistent_xyz_12345"));
    }

    #[test]
    fn test_default_api_port() -> Result<(), Box<dyn std::error::Error>> {
        let toml = r#"
[engine]
name = "test"
"#;
        let config = EmergentConfig::parse(toml)?;
        assert_eq!(config.engine.api_port, 8891);
        assert!(config.engine.api_enabled());
        Ok(())
    }

    #[test]
    fn test_custom_api_port() -> Result<(), Box<dyn std::error::Error>> {
        let toml = r#"
[engine]
name = "test"
api_port = 9000
"#;
        let config = EmergentConfig::parse(toml)?;
        assert_eq!(config.engine.api_port, 9000);
        assert!(config.engine.api_enabled());
        Ok(())
    }

    #[test]
    fn test_api_port_disabled() -> Result<(), Box<dyn std::error::Error>> {
        let toml = r#"
[engine]
name = "test"
api_port = 0
"#;
        let config = EmergentConfig::parse(toml)?;
        assert_eq!(config.engine.api_port, 0);
        assert!(!config.engine.api_enabled());
        Ok(())
    }

    fn sink_named(name: &str) -> SinkConfig {
        SinkConfig {
            name: name.to_string(),
            path: PathBuf::from("/bin/true"),
            args: vec![],
            enabled: true,
            subscribes: vec![],
            env: std::collections::HashMap::new(),
            unwrap_stdout: false,
            restart: RestartConfig::default(),
            durable: DurableConfig::default(),
        }
    }

    #[test]
    fn valid_primitive_names_are_accepted() {
        for name in [
            "timer",
            "my_handler",
            "email-handler",
            "filter123",
            &"a".repeat(PrimitiveName::MAX_LENGTH),
        ] {
            assert!(
                validate_primitive_name(name).is_ok(),
                "expected '{name}' to be accepted"
            );
        }
    }

    #[test]
    fn invalid_primitive_names_are_rejected() {
        for name in [
            "Bad Name",
            "Timer",
            "inValid",
            "1timer",
            "has.dot",
            "has space",
            "",
            &"a".repeat(PrimitiveName::MAX_LENGTH + 1),
        ] {
            assert!(
                validate_primitive_name(name).is_err(),
                "expected '{name}' to be rejected"
            );
        }
    }

    #[test]
    fn every_accepted_name_forms_a_valid_system_event_type() {
        for name in ["timer", "my_handler", "email-handler", "filter123"] {
            assert!(validate_primitive_name(name).is_ok());
            assert!(
                emergent_client::types::MessageType::new(format!("system.started.{name}")).is_ok(),
                "'{name}' passed config validation but cannot form a message type"
            );
        }
    }

    #[test]
    fn name_error_reports_the_primitive_and_the_rule() {
        let Err(err) = validate_primitive_name("Bad Name") else {
            panic!("expected 'Bad Name' to be rejected");
        };
        let message = err.to_string();
        assert!(message.contains("Bad Name"), "message was: {message}");
        assert!(
            message.contains("lowercase letter"),
            "message was: {message}"
        );
    }

    #[test]
    fn validate_names_checks_sources_handlers_and_sinks() {
        let mut config = EmergentConfig {
            sinks: vec![sink_named("good")],
            ..Default::default()
        };
        assert!(config.validate_names().is_ok());

        config.sinks.push(sink_named("Bad Name"));
        assert!(config.validate_names().is_err());
    }

    #[test]
    fn validate_names_checks_disabled_primitives_too() {
        let mut sink = sink_named("Bad Name");
        sink.enabled = false;
        let config = EmergentConfig {
            sinks: vec![sink],
            ..Default::default()
        };
        assert!(config.validate_names().is_err());
    }

    #[test]
    fn parse_rejects_the_reproduction_config_from_issue_42() {
        let toml = r#"
[engine]
name = "badname-test"

[[sinks]]
name = "Bad Name"
path = "/bin/true"
subscribes = ["tick.out"]
"#;
        let Err(err) = EmergentConfig::parse(toml) else {
            panic!("expected the invalid sink name to fail config parsing");
        };
        let message = err.to_string();
        assert!(message.contains("Bad Name"), "message was: {message}");
    }
}

#[cfg(test)]
mod restart_config_tests {
    use super::*;
    use std::time::Duration;

    const BASE: &str = r#"
[[handlers]]
name = "h1"
path = "/bin/sh"
subscribes = ["a"]
publishes = ["b"]
"#;

    fn parse_no_io(content: &str) -> Result<EmergentConfig, ConfigError> {
        let config: EmergentConfig = toml::from_str(content)?;
        config.validate_unique_names()?;
        config.validate_restart_policies()?;
        Ok(config)
    }

    #[test]
    fn restart_defaults_to_never() -> Result<(), ConfigError> {
        let config = parse_no_io(BASE)?;
        let handler = config
            .handlers
            .first()
            .ok_or_else(|| ConfigError::ValidationError("expected one handler".to_string()))?;
        assert_eq!(handler.restart.restart, "never");
        assert_eq!(handler.restart.policy(), Some(RestartPolicy::Never));
        assert_eq!(handler.restart.limits(), RestartLimits::default());
        Ok(())
    }

    #[test]
    fn restart_keys_are_read_from_the_primitive_table() -> Result<(), ConfigError> {
        let content = format!(
            "{BASE}restart = \"on-failure\"\nrestart_backoff_ms = 100\nrestart_max_backoff_ms = 900\nrestart_max_retries = 2\nrestart_window_ms = 7000\n"
        );
        let config = parse_no_io(&content)?;
        let handler = config
            .handlers
            .first()
            .ok_or_else(|| ConfigError::ValidationError("expected one handler".to_string()))?;
        assert_eq!(handler.restart.policy(), Some(RestartPolicy::OnFailure));
        assert_eq!(
            handler.restart.limits(),
            RestartLimits {
                backoff_ms: 100,
                max_backoff_ms: 900,
                max_retries: 2,
                window_ms: 7000,
            }
        );
        Ok(())
    }

    #[test]
    fn unknown_restart_value_names_the_primitive_and_the_value() {
        let content = format!("{BASE}restart = \"sometimes\"\n");
        let Err(err) = parse_no_io(&content) else {
            panic!("expected a validation error");
        };
        let msg = err.to_string();
        assert!(
            msg.contains("h1"),
            "message should name the primitive: {msg}"
        );
        assert!(
            msg.contains("sometimes"),
            "message should name the bad value: {msg}"
        );
        assert!(
            msg.contains("on-failure"),
            "message should list valid values: {msg}"
        );
    }

    #[test]
    fn restart_applies_to_sources_and_sinks_too() -> Result<(), ConfigError> {
        let content = r#"
[[sources]]
name = "s1"
path = "/bin/sh"
publishes = ["a"]
restart = "always"

[[sinks]]
name = "k1"
path = "/bin/sh"
subscribes = ["a"]
restart = "on-failure"
restart_max_retries = 9
"#;
        let config = parse_no_io(content)?;
        let source = config
            .sources
            .first()
            .ok_or_else(|| ConfigError::ValidationError("expected a source".to_string()))?;
        let sink = config
            .sinks
            .first()
            .ok_or_else(|| ConfigError::ValidationError("expected a sink".to_string()))?;
        assert_eq!(source.restart.policy(), Some(RestartPolicy::Always));
        assert_eq!(sink.restart.policy(), Some(RestartPolicy::OnFailure));
        assert_eq!(sink.restart.limits().max_retries, 9);
        Ok(())
    }

    #[test]
    fn engine_shutdown_timings_default_to_the_historical_waits() {
        let engine = EngineConfig::default();
        assert_eq!(engine.shutdown_drain_ms, 500);
        assert_eq!(engine.shutdown_grace_ms, 2_000);
        assert_eq!(
            engine.shutdown_drain(),
            std::time::Duration::from_millis(500)
        );
        assert_eq!(engine.shutdown_grace(), std::time::Duration::from_secs(2));
    }

    #[test]
    fn engine_shutdown_timings_are_configurable() -> Result<(), ConfigError> {
        let config = parse_no_io("[engine]\nshutdown_drain_ms = 50\nshutdown_grace_ms = 250\n")?;
        assert_eq!(config.engine.shutdown_drain_ms, 50);
        assert_eq!(config.engine.shutdown_grace_ms, 250);
        Ok(())
    }

    #[test]
    fn the_startup_readiness_deadline_defaults_and_is_configurable() -> Result<(), ConfigError> {
        let engine = EngineConfig::default();
        assert_eq!(engine.startup_ready_timeout_ms, 5_000);
        assert_eq!(engine.startup_ready_timeout(), Duration::from_secs(5));

        let config = parse_no_io("[engine]\nstartup_ready_timeout_ms = 1500\n")?;
        assert_eq!(config.engine.startup_ready_timeout_ms, 1_500);
        assert_eq!(
            config.engine.startup_ready_timeout(),
            Duration::from_millis(1_500)
        );

        // 0 asks for no wait at all.
        let none = parse_no_io("[engine]\nstartup_ready_timeout_ms = 0\n")?;
        assert_eq!(none.engine.startup_ready_timeout(), Duration::ZERO);
        Ok(())
    }

    /// `[engine]` denies unknown fields, so a typo must name the key and the
    /// table rather than being silently ignored.
    #[test]
    fn a_misspelled_startup_deadline_is_a_load_error() {
        let err = parse_no_io("[engine]\nstartup_ready_timeout = 1500\n");
        let Err(err) = err else {
            panic!("a misspelled [engine] key loaded without error");
        };
        let message = err.to_string();
        assert!(message.contains("startup_ready_timeout"), "{message}");
    }

    // -- durable subscriptions ----------------------------------------------

    fn durable_sink(keys: &str) -> String {
        format!(
            "[[sinks]]\nname = \"w\"\npath = \"/bin/sh\"\nrestart = \"on-failure\"\n\
             durable = true\n{keys}\n"
        )
    }

    #[test]
    fn durable_limits_default_and_are_configurable() -> Result<(), ConfigError> {
        let config = EmergentConfig::parse_unchecked(&durable_sink("subscribes = [\"a.*\"]"))?;
        let subscriptions = config.durable_subscriptions();
        assert_eq!(subscriptions.len(), 1);
        assert_eq!(subscriptions[0].name, "w");
        assert_eq!(subscriptions[0].limits.ack_timeout_ms, 300_000);
        assert_eq!(subscriptions[0].limits.max_deliveries, 5);
        assert_eq!(subscriptions[0].limits.retry_backoff_ms, 1_000);

        let config = EmergentConfig::parse_unchecked(&durable_sink(
            "subscribes = [\"a\"]\ndurable_ack_timeout_ms = 7\n\
             durable_max_deliveries = 2\ndurable_retry_backoff_ms = 0",
        ))?;
        let limits = config.durable_subscriptions()[0].limits;
        assert_eq!(limits.ack_timeout_ms, 7);
        assert_eq!(limits.max_deliveries, 2);
        assert_eq!(limits.retry_backoff_ms, 0);
        assert!(config.issues(PathCheck::Skip).is_empty());
        assert!(config.durable_warnings().is_empty());
        Ok(())
    }

    #[test]
    fn a_disabled_durable_primitive_holds_nothing() -> Result<(), ConfigError> {
        let config = EmergentConfig::parse_unchecked(&durable_sink(
            "subscribes = [\"a\"]\nenabled = false",
        ))?;
        assert!(config.durable_subscriptions().is_empty());
        Ok(())
    }

    #[test]
    fn unusable_durable_settings_are_errors_at_their_key() -> Result<(), ConfigError> {
        for (keys, path) in [
            ("subscribes = []", "sinks[0].subscribes"),
            (
                "subscribes = [\"a\", \"system.error.*\"]",
                "sinks[0].subscribes[1]",
            ),
            (
                "subscribes = [\"a\"]\ndurable_ack_timeout_ms = 0",
                "sinks[0].durable_ack_timeout_ms",
            ),
            (
                "subscribes = [\"a\"]\ndurable_max_deliveries = 0",
                "sinks[0].durable_max_deliveries",
            ),
        ] {
            let issues =
                EmergentConfig::parse_unchecked(&durable_sink(keys))?.issues(PathCheck::Skip);
            assert_eq!(issues.len(), 1, "{keys}: {issues:?}");
            assert_eq!(issues[0].code, IssueCode::InvalidDurableSubscription);
            assert_eq!(issues[0].path.as_deref(), Some(path));
        }
        for topic in ["*", "a.*", "system.dead.*", "system.dead.other"] {
            let keys = format!("subscribes = [\"{topic}\"]");
            let issues =
                EmergentConfig::parse_unchecked(&durable_sink(&keys))?.issues(PathCheck::Skip);
            assert!(issues.is_empty(), "{topic}: {issues:?}");
        }
        Ok(())
    }

    #[test]
    fn durable_settings_that_do_nothing_are_warned_about() -> Result<(), ConfigError> {
        for (keys, path) in [
            ("durable = true", "handlers[0].restart"),
            (
                "durable_max_deliveries = 3",
                "handlers[0].durable_max_deliveries",
            ),
        ] {
            let config = EmergentConfig::parse_unchecked(&format!(
                "[[handlers]]\nname = \"w\"\npath = \"/bin/sh\"\nsubscribes = [\"a\"]\n{keys}\n"
            ))?;
            assert!(config.issues(PathCheck::Skip).is_empty());
            let warnings = config.durable_warnings();
            assert_eq!(warnings.len(), 1, "{keys}");
            assert_eq!(warnings[0].code, IssueCode::DurableSubscriptionIneffective);
            assert_eq!(warnings[0].path.as_deref(), Some(path));
        }
        Ok(())
    }

    /// The durable keys are flattened into the table, which must not weaken
    /// its refusal of unknown keys. A source has no events to hold.
    #[test]
    fn misplaced_or_misspelled_durable_keys_are_load_errors() {
        for content in [
            durable_sink("subscribes = [\"a\"]\ndurable_max_delivery = 3"),
            "[[sources]]\nname = \"s\"\npath = \"/bin/sh\"\ndurable = true\n".to_string(),
        ] {
            assert!(
                EmergentConfig::parse_unchecked(&content).is_err(),
                "loaded: {content}"
            );
        }
    }
}
