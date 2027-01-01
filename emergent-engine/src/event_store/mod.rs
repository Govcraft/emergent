//! Event storage for logging and replay.
//!
//! The event store provides two storage backends:
//! - JSON log files for human-readable streaming logs
//! - SQLite database for structured storage and replay

pub mod json_log;
pub mod sqlite;

pub use json_log::JsonEventLog;
pub use sqlite::SqliteEventStore;
pub use sqlite::checkpoint::WalCheckpoint;
pub use sqlite::durable::Backlog;

use crate::messages::EmergentMessage;
use thiserror::Error;

/// Event store errors.
#[derive(Debug, Error)]
pub enum EventStoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// The requested start may overlap history evicted by retention.
    #[error(
        "History expired: request starts at {start_ms} ms, events evicted through {evicted_through_ms} ms"
    )]
    HistoryExpired {
        /// Requested inclusive start.
        start_ms: u64,
        /// Greatest timestamp removed by retention.
        evicted_through_ms: u64,
    },

    #[error("Event store not initialized")]
    NotInitialized,

    /// A new audit record collided, or an ordinary insert would replace evidence.
    #[error("Event ID collision with protected refusal evidence")]
    ProtectedId,

    #[error("Lock poisoned: {0}")]
    LockPoisoned(String),
}

/// Trait for event storage backends.
pub trait EventStore: Send + Sync {
    /// Store an event.
    fn store(&self, message: &EmergentMessage) -> Result<(), EventStoreError>;

    /// Flush any buffered data.
    fn flush(&self) -> Result<(), EventStoreError>;
}
