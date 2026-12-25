//! The engine owns its log directory. Discover existing segments at startup
//! and on UTC date changes, then index each rotation as it happens. Regular
//! passes need only look at the oldest closed files, even at short intervals.

use super::{PruneReport, parse_log_file_date};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Default, Debug, Clone)]
pub(super) struct Inventory {
    scanned: Option<(PathBuf, NaiveDate)>,
    files: BTreeMap<(i64, PathBuf), u64>,
    bytes: u64,
}

fn closed_at(name: &str, now: DateTime<Utc>) -> Option<i64> {
    if let Some(day) = parse_log_file_date(name) {
        if day >= now.date_naive() {
            return None;
        }
        return Some(
            day.and_hms_milli_opt(23, 59, 59, 999)?
                .and_utc()
                .timestamp_millis(),
        );
    }
    const FORMAT: &str = "events-%Y-%m-%dT%H%M%S%.3fZ.jsonl";
    let timestamp = NaiveDateTime::parse_from_str(name, FORMAT).ok()?;
    (timestamp.format(FORMAT).to_string() == name).then_some(timestamp.and_utc().timestamp_millis())
}

impl Inventory {
    fn scan(dir: &Path, now: DateTime<Utc>) -> io::Result<Self> {
        let mut inventory = Self::default();
        let entries = match fs::read_dir(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(inventory),
            result => result?,
        };
        for entry in entries {
            let entry = entry?;
            let Some(end_ms) = entry
                .file_name()
                .to_str()
                .and_then(|name| closed_at(name, now))
            else {
                continue;
            };
            let meta = entry.metadata()?;
            if meta.is_file() {
                inventory.insert(end_ms, entry.path(), meta.len());
            }
        }
        inventory.scanned = Some((dir.to_path_buf(), now.date_naive()));
        Ok(inventory)
    }

    fn insert(&mut self, end_ms: i64, path: PathBuf, bytes: u64) {
        let old = self.files.insert((end_ms, path), bytes).unwrap_or(0);
        self.bytes = self.bytes - old + bytes;
    }

    pub(super) fn prune(
        &mut self,
        dir: &Path,
        now: DateTime<Utc>,
        sealed: Option<(PathBuf, u64)>,
        cutoff: Option<u64>,
        budget: Option<u64>,
        report: &mut PruneReport,
    ) {
        if self
            .scanned
            .as_ref()
            .is_none_or(|(path, day)| dir != path || now.date_naive() != *day)
        {
            match Self::scan(dir, now) {
                Ok(inventory) => *self = inventory,
                Err(error) => {
                    self.scanned = None;
                    report
                        .errors
                        .push(format!("Reading {} failed: {error}", dir.display()));
                    return;
                }
            }
        } else if let Some((path, bytes)) = sealed {
            self.insert(now.timestamp_millis(), path, bytes);
        }

        let mut remaining = 256;
        while let Some(((end_ms, path), &bytes)) = self.files.first_key_value() {
            let over = budget.is_some_and(|limit| self.bytes > limit);
            report.storage_pressure |= over;
            if !over && !cutoff.is_some_and(|time| i128::from(*end_ms) < i128::from(time)) {
                break;
            }
            if remaining == 0 {
                report.more = true;
                break;
            }
            remaining -= 1;
            match remove_segment(path) {
                Ok(()) => report.files_deleted.push(path.clone()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    report
                        .errors
                        .push(format!("Deleting {} failed: {error}", path.display()));
                    // Never discard newer logs to compensate for a failed deletion.
                    self.scanned = None;
                    break;
                }
            }
            self.bytes -= bytes;
            self.files.pop_first();
        }
        report.log_bytes = self.bytes;
    }
}

fn remove_segment(path: &Path) -> io::Result<()> {
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other("event log is no longer a regular file"));
    }
    fs::remove_file(path)
}
