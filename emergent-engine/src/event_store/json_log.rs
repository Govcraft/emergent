//! JSON log file event storage.
//!
//! Provides append-only JSON lines format logging for human-readable
//! event streams and debugging.

use super::{EventStore, EventStoreError};
use crate::declarations::RejectionEvents;
use crate::messages::EmergentMessage;
use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// A single log entry in the JSON log file.
#[derive(Serialize)]
struct LogEntry<'a> {
    /// ISO 8601 timestamp.
    timestamp: String,
    /// The message being logged.
    message: &'a EmergentMessage,
}

/// JSON event log storage.
///
/// Writes events to JSON lines format files, one event per line.
/// Creates new log files based on date for rotation.
pub struct JsonEventLog {
    /// Directory for log files.
    log_dir: PathBuf,
    // The date and writer change together. A rotation can never unlink a
    // file that a producer still has open.
    writer: Mutex<Option<Active>>,
}

struct Active {
    day: NaiveDate,
    file: BufWriter<File>,
}

impl JsonEventLog {
    /// Create a new JSON event log.
    ///
    /// # Errors
    ///
    /// Returns an error if the log directory cannot be created.
    pub fn new<P: AsRef<Path>>(log_dir: P) -> Result<Self, EventStoreError> {
        let log_dir = log_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&log_dir)?;

        Ok(Self {
            log_dir,
            writer: Mutex::new(None),
        })
    }

    fn writer(&self) -> Result<MutexGuard<'_, Option<Active>>, EventStoreError> {
        self.writer
            .lock()
            .map_err(|e| EventStoreError::LockPoisoned(format!("writer lock: {e}")))
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.log_dir
    }

    fn daily_path(&self, day: NaiveDate) -> PathBuf {
        self.log_dir.join(format!("events-{day}.jsonl"))
    }

    /// Seal the active segment while holding the writer lock. Include a
    /// previous process's current-day file on the first pass after a restart.
    /// On failure leave the writer intact and retry on the next pass.
    pub(crate) fn rotate(
        &self,
        now: DateTime<Utc>,
        segmented: bool,
    ) -> Result<Option<(PathBuf, u64)>, EventStoreError> {
        let mut writer = self.writer()?;
        if !segmented {
            // An idle daily writer can still point at a previous UTC day.
            // Close it before pruning is allowed to inspect that file.
            if let Some(active) = writer.as_mut()
                && active.day < now.date_naive()
            {
                active.file.flush()?;
                *writer = None;
            }
            return Ok(None);
        }
        let day = if let Some(active) = writer.as_mut() {
            active.file.flush()?;
            active.day
        } else {
            now.date_naive()
        };
        let path = self.daily_path(day);
        let metadata = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && writer.is_none() => {
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        if !metadata.is_file() {
            return Err(std::io::Error::other("active event log must be a regular file").into());
        }
        let closed = self
            .log_dir
            .join(now.format("events-%Y-%m-%dT%H%M%S%.3fZ.jsonl").to_string());
        // A repeated clock tick must never overwrite an earlier segment.
        match closed.symlink_metadata() {
            Ok(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    closed.display().to_string(),
                )
                .into());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        std::fs::rename(&path, &closed)?;
        *writer = None;
        Ok(Some((closed, metadata.len())))
    }

    #[cfg(test)]
    pub(crate) fn store_at(
        &self,
        message: &EmergentMessage,
        now: DateTime<Utc>,
    ) -> Result<(), EventStoreError> {
        self.store_with_clock([message], || now)
    }

    /// Append the redacted evidence under one writer lock so rotation and
    /// other writers cannot separate the attempt and the report.
    ///
    /// # Errors
    /// Returns any serialization or write error. JSONL writes are best effort.
    pub fn store_rejection(&self, events: &RejectionEvents) -> Result<(), EventStoreError> {
        self.store_with_clock(events.records(), Utc::now)
    }

    fn store_with_clock<'a>(
        &self,
        messages: impl IntoIterator<Item = &'a EmergentMessage>,
        clock: impl FnOnce() -> DateTime<Utc>,
    ) -> Result<(), EventStoreError> {
        let mut writer = self.writer()?;
        let now = clock();

        let day = now.date_naive();
        if writer.as_ref().is_none_or(|active| active.day != day) {
            if let Some(active) = writer.as_mut() {
                active.file.flush()?;
            }
            let mut options = OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(nix::libc::O_NOFOLLOW);
            }
            let file = options.open(self.daily_path(day))?;
            *writer = Some(Active {
                day,
                file: BufWriter::new(file),
            });
        }
        let active = writer.as_mut().ok_or(EventStoreError::NotInitialized)?;
        for message in messages {
            let timestamp = DateTime::from_timestamp_millis(
                i64::try_from(message.timestamp_ms.as_millis()).unwrap_or(i64::MAX),
            )
            .unwrap_or(now);
            let entry = LogEntry {
                timestamp: timestamp.to_rfc3339(),
                message,
            };
            serde_json::to_writer(&mut active.file, &entry)?;
            writeln!(active.file)?;
        }
        Ok(())
    }
}

impl EventStore for JsonEventLog {
    fn store(&self, message: &EmergentMessage) -> Result<(), EventStoreError> {
        self.store_with_clock([message], Utc::now)
    }

    fn flush(&self) -> Result<(), EventStoreError> {
        if let Some(active) = self.writer()?.as_mut() {
            active.file.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn test_json_log_write() -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = TempDir::new()?;
        let log = JsonEventLog::new(temp_dir.path())?;

        let message = EmergentMessage::new("test.event")
            .with_source("test")
            .with_payload(json!({"key": "value"}));

        log.store(&message)?;
        log.flush()?;

        // Verify file was created
        let entries: Vec<_> = std::fs::read_dir(temp_dir.path())?.collect();
        assert_eq!(entries.len(), 1);
        Ok(())
    }
}
