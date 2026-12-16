//! Parse once, before opening either store. An omitted age with an explicit
//! SQLite budget means size-only. An omitted section keeps the legacy defaults.

use super::{EVENT_STORE_SENTINEL_LOG_DIR, EVENT_STORE_SENTINEL_SQLITE};
use serde::{Deserialize, Serialize};
use std::{num::NonZeroU64, path::PathBuf, time::Duration};

/// Event store paths and retention settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Settings", into = "Settings")]
pub struct EventStoreConfig {
    /// Directory for JSON log files.
    pub json_log_dir: PathBuf,
    /// SQLite database path.
    pub sqlite_path: PathBuf,
    /// Legacy whole-day window. Zero when using a duration or size alone.
    pub retention_days: u32,
    /// Explicit window, mutually exclusive with the legacy day count.
    pub retention: Option<Duration>,
    /// Target for the retained SQLite event fields, in bytes.
    pub max_size: Option<NonZeroU64>,
    /// Time between maintenance passes, if explicitly set.
    pub prune_interval: Option<Duration>,
    /// Enable the duplicate JSON Lines log.
    pub json_log: bool,
    /// Independent budget for JSON Lines. Defaults to the SQLite target.
    pub json_log_max_size: Option<NonZeroU64>,
}

const DAY: Duration = Duration::from_secs(86_400);

impl Default for EventStoreConfig {
    fn default() -> Self {
        Self {
            json_log_dir: EVENT_STORE_SENTINEL_LOG_DIR.into(),
            sqlite_path: EVENT_STORE_SENTINEL_SQLITE.into(),
            retention_days: 30,
            retention: None,
            max_size: None,
            prune_interval: None,
            json_log: true,
            json_log_max_size: None,
        }
    }
}

impl EventStoreConfig {
    /// Effective window, including the default 30 days.
    #[must_use]
    pub fn window(&self) -> Option<Duration> {
        self.retention
            .or_else(|| (self.retention_days != 0).then(|| DAY * self.retention_days))
    }

    /// Maintenance cadence, or none when pruning is disabled.
    #[must_use]
    pub fn interval(&self) -> Option<Duration> {
        if self.window().is_none() && self.max_size.is_none() {
            return None;
        }
        Some(self.prune_interval.unwrap_or_else(|| {
            if self.retention.is_some()
                || self.max_size.is_some()
                || self.json_log_max_size.is_some()
            {
                self.window().unwrap_or(DAY).min(Duration::from_secs(60))
            } else {
                DAY
            }
        }))
    }

    /// Size of the independent JSONL budget, if enabled.
    #[must_use]
    pub fn log_budget(&self) -> Option<u64> {
        if !self.json_log {
            return None;
        }
        self.json_log_max_size
            .or(self.max_size)
            .map(NonZeroU64::get)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    json_log_dir: Option<PathBuf>,
    sqlite_path: Option<PathBuf>,
    retention_days: Option<u32>,
    retention: Option<String>,
    max_size: Option<String>,
    prune_interval: Option<String>,
    json_log: Option<bool>,
    json_log_max_size: Option<String>,
}

#[derive(Debug, thiserror::Error)]
enum SettingsError {
    #[error("[event_store] {0}")]
    Conflict(&'static str),
    #[error("[event_store] {0} needs a positive whole number with ms, s, m, h or d")]
    Duration(&'static str),
    #[error("[event_store] {0} needs a positive whole number with B, KiB, MiB, GiB or TiB")]
    Size(&'static str),
}

fn quantity(value: &str, units: &[(&str, u64)]) -> Option<NonZeroU64> {
    let split = value.find(|ch: char| !ch.is_ascii_digit())?;
    let (number, unit) = value.split_at(split);
    let scale = units.iter().find(|(name, _)| *name == unit)?.1;
    let scaled = number.parse::<u64>().ok()?.checked_mul(scale)?;
    NonZeroU64::new(scaled).filter(|n| i64::try_from(n.get()).is_ok())
}

fn duration(field: &'static str, value: &str) -> Result<Duration, SettingsError> {
    let units = [
        ("ms", 1),
        ("s", 1_000),
        ("m", 60_000),
        ("h", 3_600_000),
        ("d", 86_400_000),
    ];
    quantity(value, &units)
        .map(|ms| Duration::from_millis(ms.get()))
        .ok_or(SettingsError::Duration(field))
}

fn bytes(field: &'static str, value: &str) -> Result<NonZeroU64, SettingsError> {
    quantity(
        value,
        &[
            ("B", 1),
            ("KiB", 1 << 10),
            ("MiB", 1 << 20),
            ("GiB", 1 << 30),
            ("TiB", 1 << 40),
        ],
    )
    .ok_or(SettingsError::Size(field))
}

impl TryFrom<Settings> for EventStoreConfig {
    type Error = SettingsError;

    fn try_from(input: Settings) -> Result<Self, SettingsError> {
        if input.retention_days.is_some() && input.retention.is_some() {
            return Err(SettingsError::Conflict(
                "choose either retention_days or retention",
            ));
        }
        if input.json_log == Some(false) && input.json_log_max_size.is_some() {
            return Err(SettingsError::Conflict(
                "json_log_max_size requires json_log = true",
            ));
        }
        if input.retention_days == Some(0)
            && (input.prune_interval.is_some()
                || input.max_size.is_some()
                || input.json_log_max_size.is_some())
        {
            return Err(SettingsError::Conflict(
                "retention_days = 0 disables pruning. Omit retention_days to set a size limit or interval",
            ));
        }
        let defaults = Self::default();
        let retention_days = input.retention_days.unwrap_or(
            if input.retention.is_some() || input.max_size.is_some() {
                0
            } else {
                defaults.retention_days
            },
        );
        Ok(Self {
            json_log_dir: input.json_log_dir.unwrap_or(defaults.json_log_dir),
            sqlite_path: input.sqlite_path.unwrap_or(defaults.sqlite_path),
            retention_days,
            retention: input
                .retention
                .map(|v| duration("retention", &v))
                .transpose()?,
            max_size: input.max_size.map(|v| bytes("max_size", &v)).transpose()?,
            prune_interval: input
                .prune_interval
                .map(|v| duration("prune_interval", &v))
                .transpose()?,
            json_log: input.json_log.unwrap_or(true),
            json_log_max_size: input
                .json_log_max_size
                .map(|v| bytes("json_log_max_size", &v))
                .transpose()?,
        })
    }
}

impl From<EventStoreConfig> for Settings {
    fn from(config: EventStoreConfig) -> Self {
        Self {
            json_log_dir: Some(config.json_log_dir),
            sqlite_path: Some(config.sqlite_path),
            retention_days: (config.retention.is_none()
                && (config.retention_days != 0 || config.max_size.is_none()))
            .then_some(config.retention_days),
            retention: config.retention.map(|v| format!("{}ms", v.as_millis())),
            max_size: config.max_size.map(|v| format!("{v}B")),
            prune_interval: config
                .prune_interval
                .map(|v| format!("{}ms", v.as_millis())),
            json_log: Some(config.json_log),
            json_log_max_size: config.json_log_max_size.map(|v| format!("{v}B")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_explicit_policies_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        for (text, window, interval, budget) in [
            ("", Some(30 * DAY), Some(DAY), None),
            ("retention_days = 0", None, None, None),
            ("retention_days = 7", Some(7 * DAY), Some(DAY), None),
            (
                "retention_days = 1\nmax_size = '8KiB'\njson_log = false",
                Some(DAY),
                Some(Duration::from_secs(60)),
                None,
            ),
            (
                "json_log_max_size = '1MiB'",
                Some(30 * DAY),
                Some(Duration::from_secs(60)),
                Some(1 << 20),
            ),
            (
                "max_size = '1GiB'",
                None,
                Some(Duration::from_secs(60)),
                Some(1 << 30),
            ),
            (
                "retention = '15m'\nprune_interval = '5s'\nmax_size = '5MiB'\njson_log_max_size = '2KiB'",
                Some(Duration::from_secs(900)),
                Some(Duration::from_secs(5)),
                Some(2048),
            ),
            (
                "retention = '10ms'",
                Some(Duration::from_millis(10)),
                Some(Duration::from_millis(10)),
                None,
            ),
        ] {
            let policy: EventStoreConfig = toml::from_str(text)?;
            assert_eq!(
                (policy.window(), policy.interval(), policy.log_budget()),
                (window, interval, budget)
            );
            assert_eq!(
                toml::from_str::<EventStoreConfig>(&toml::to_string(&policy)?)?,
                policy
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_ambiguous_or_invalid_limits() {
        for text in [
            "retention_days = 30\nretention = '1h'",
            "retention_days = 0\nmax_size = '1GiB'",
            "retention_days = 0\nprune_interval = '5s'",
            "retention = '0m'",
            "retention = '5'",
            "retention = '-1h'",
            "retention = '1.2d'",
            "prune_interval = '0s'",
            "max_size = '1GB'",
            "max_size = '0B'",
            "max_size = '18446744073709551615TiB'",
            "json_log = false\njson_log_max_size = '1MiB'",
            "json_log_max_size = 'unlimited'",
        ] {
            assert!(toml::from_str::<EventStoreConfig>(text).is_err(), "{text}");
        }
    }
}
