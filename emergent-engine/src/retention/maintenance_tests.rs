//! Exercise the same pass the engine runs at startup and on the timer.
//! The injected UTC instant drives both pruning and segment rotation.

use super::*;
use crate::event_store::{EventStore, EventStoreError};
use crate::messages::{EmergentMessage, MessageId, Timestamp};
use rusqlite::Connection;
use std::fs;
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn std::error::Error>>;
const NOW: u64 = 1_800_000_000_000;

fn at(ms: u64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms as i64).unwrap_or_default()
}

fn sample(ms: u64) -> EmergentMessage {
    EmergentMessage::new_with_id_and_timestamp(
        "traffic.observed",
        MessageId::new(),
        Timestamp::from_millis(ms),
    )
    .with_source("source")
    .with_payload("café")
    .with_metadata("Δ")
}

fn policy(settings: &str) -> Result<EventStoreConfig, toml::de::Error> {
    toml::from_str(settings)
}

fn marker(reader: &Connection) -> rusqlite::Result<(u64, Option<u64>, Option<u64>)> {
    reader.query_row(
        "SELECT deleted_total, evicted_through_ms, last_success_ms FROM event_retention",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
}

#[test]
fn startup_and_periodic_passes_keep_boundary_and_mark_expired_replays_after_restart() -> TestResult
{
    let mut maintenance = Maintenance::default();
    let dir = tempdir()?;
    let db = dir.path().join("events.db");
    let config = policy("retention = '15m'\nprune_interval = '60s'")?;
    let boundary = NOW - 900_000;
    {
        let store = SqliteEventStore::new(&db)?;
        for ms in [NOW, boundary - 1, boundary, boundary + 60_000] {
            store.store(&sample(ms))?;
        }
        assert_eq!(
            maintenance
                .run(&store, None, &policy("retention_days = 0")?, at(NOW))
                .events_deleted,
            0
        );
        let first = maintenance.run(&store, None, &config, at(NOW));
        assert!(first.errors.is_empty(), "{first:?}");
        assert_eq!(first.events_deleted, 1);
        assert_eq!(store.query_by_time_range(boundary, NOW)?.len(), 3);
        let periodic = maintenance.run(&store, None, &config, at(NOW + 60_000));
        assert_eq!(periodic.events_deleted, 1);
    }
    let store = SqliteEventStore::new(&db)?;
    assert!(
        matches!(store.query_by_time_range(boundary, NOW), Err(EventStoreError::HistoryExpired{evicted_through_ms,..}) if evicted_through_ms == boundary)
    );
    assert_eq!(store.query_by_time_range(boundary + 1, NOW)?.len(), 2);
    assert_eq!(
        marker(&Connection::open(&db)?)?,
        (2, Some(boundary), Some(NOW + 60_000))
    );
    Ok(())
}

#[test]
fn size_only_counts_utf8_and_replacements_and_breaks_ties_by_insertion() -> TestResult {
    let mut maintenance = Maintenance::default();
    let store = SqliteEventStore::in_memory()?;
    let a = sample(10);
    let b = sample(10);
    let c = sample(11);
    let row_bytes = a.id.to_string().len()
        + "traffic.observed".len()
        + "source".len()
        + "\"café\"".len()
        + "\"Δ\"".len()
        + 8;
    let config = policy(&format!("max_size = '{}B'", 2 * row_bytes))?;
    // Backfill rows predating byte accounting. Newer timestamps arrived first.
    store.store(&c)?;
    store.store(&a)?;
    let first = maintenance.run(&store, None, &config, at(NOW));
    assert!(first.errors.is_empty(), "{first:?}");
    assert_eq!(first.retained_bytes, Some(2 * row_bytes as u64));
    assert_eq!(first.events_deleted, 0);
    store.store(&a.clone().with_payload("different length"))?;
    store.store(&a)?;
    store.store(&b)?;
    let second = maintenance.run(&store, None, &config, at(NOW + 1));
    assert!(second.storage_pressure);
    assert_eq!(second.events_deleted, 1);
    assert_eq!(second.retained_bytes, first.retained_bytes);
    assert!(matches!(
        store.query_by_time_range(10, 11),
        Err(EventStoreError::HistoryExpired { .. })
    ));
    assert_eq!(store.query_by_time_range(11, 11)?[0].id, c.id);
    assert!(
        store
            .query_by_type("traffic.observed")?
            .iter()
            .any(|msg| msg.id == b.id)
    );
    // A single oversized record is stored first, then evicted, with a marker.
    store.store(&sample(12).with_payload("x".repeat(4096)))?;
    assert_eq!(store.count()?, 3);
    let third = maintenance.run(&store, None, &config, at(NOW + 2));
    assert_eq!((third.events_deleted, third.retained_bytes), (3, Some(0)));
    assert!(matches!(
        store.query_by_time_range(12, 12),
        Err(EventStoreError::HistoryExpired { .. })
    ));
    Ok(())
}

#[test]
fn a_busy_writer_is_retried_and_a_reader_keeps_its_snapshot() -> TestResult {
    let mut maintenance = Maintenance::default();
    let dir = tempdir()?;
    let path = dir.path().join("events.db");
    let store = SqliteEventStore::new(&path)?;
    let config = policy("retention = '1s'\nmax_size = '1MiB'")?;
    store.store(&sample(NOW - 2000))?;
    let reader = Connection::open(&path)?;
    let other = Connection::open(&path)?;
    drop(store);
    other.execute_batch("BEGIN IMMEDIATE")?;
    let store = SqliteEventStore::new(&path)?;
    let failed = maintenance.run(&store, None, &config, at(NOW));
    assert!(
        failed.errors.iter().any(|e| e.contains("locked")),
        "{failed:?}"
    );
    other.execute_batch("ROLLBACK")?;
    reader.execute_batch("BEGIN")?;
    assert_eq!(marker(&reader)?, (0, None, None));
    let pass = maintenance.run(&store, None, &config, at(NOW + 1));
    assert!(pass.errors.is_empty(), "{pass:?}");
    assert_eq!(pass.events_deleted, 1);
    for i in 0..300 {
        store.store(&sample(NOW + i))?;
    }
    assert_eq!(marker(&reader)?, (0, None, None));
    assert_eq!(marker(&other)?, (1, Some(NOW - 2000), Some(NOW + 1)));
    assert_eq!(store.query_by_time_range(NOW, NOW + 299)?.len(), 300);
    let checkpoint = |c: &Connection| {
        c.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
            Ok((r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        })
    };
    let (frames, copied) = checkpoint(&other)?;
    assert!(frames > copied);
    reader.execute_batch("COMMIT")?;
    let (frames, copied) = checkpoint(&other)?;
    assert_eq!(frames, copied);
    assert_eq!(store.count()?, 300);
    Ok(())
}

#[test]
fn combined_policy_yields_between_passes_and_enforces_both_limits() -> TestResult {
    let mut maintenance = Maintenance::default();
    let store = SqliteEventStore::in_memory()?;
    let config = policy("retention = '1m'\nmax_size = '1KiB'")?;
    for i in 0..8_300 {
        store.store(&sample(i))?;
    }
    let first = maintenance.run(&store, None, &config, at(NOW));
    assert!(first.more);
    assert_eq!(first.events_deleted, 8192);
    for i in 0..50 {
        store.store(&sample(NOW + i))?;
    }
    let second = maintenance.run(&store, None, &config, at(NOW + 50));
    assert!(!second.more);
    assert!(second.retained_bytes.is_some_and(|n| n <= 1024));
    assert!((1..50).contains(&store.count()?));
    assert_eq!(store.query_by_time_range(NOW + 49, NOW + 50)?.len(), 1);
    let expired = maintenance.run(&store, None, &config, at(NOW + 60_050));
    assert!(!expired.storage_pressure);
    assert_eq!(expired.retained_bytes, Some(0));
    Ok(())
}

#[test]
fn failed_rotation_is_visible_and_preserves_the_active_writer_until_retry() -> TestResult {
    let mut maintenance = Maintenance::default();
    let dir = tempdir()?;
    let path = dir.path().join("events.db");
    let store = SqliteEventStore::new(&path)?;
    let log = JsonEventLog::new(dir.path())?;
    let config = policy("retention = '1s'")?;
    let collision = dir.path().join(
        at(NOW)
            .format("events-%Y-%m-%dT%H%M%S%.3fZ.jsonl")
            .to_string(),
    );
    fs::create_dir(&collision)?;
    log.store_at(&sample(NOW), at(NOW))?;
    let failed = maintenance.run(&store, Some(&log), &config, at(NOW));
    assert!(
        failed.errors.iter().any(|e| e.contains("rotation")),
        "{failed:?}"
    );
    assert_eq!(marker(&Connection::open(&path)?)?, (0, None, None));
    log.store_at(&sample(NOW + 1), at(NOW + 1))?;
    let retry = maintenance.run(&store, Some(&log), &config, at(NOW + 1));
    assert!(retry.errors.is_empty(), "{retry:?}");
    assert!(retry.log_bytes > 0);
    assert_eq!(marker(&Connection::open(&path)?)?.2, Some(NOW + 1));
    assert!(
        maintenance
            .run(&store, Some(&log), &config, at(NOW + 1001))
            .files_deleted
            .is_empty()
    );
    let expired = maintenance.run(&store, Some(&log), &config, at(NOW + 1002));
    assert_eq!(expired.files_deleted.len(), 1);
    assert!(collision.is_dir());
    Ok(())
}

#[test]
fn json_budget_includes_the_current_file_on_restart_and_ignores_unrelated_files() -> TestResult {
    let mut maintenance = Maintenance::default();
    let dir = tempdir()?;
    let store = SqliteEventStore::in_memory()?;
    let config = policy("max_size = '1MiB'\njson_log_max_size = '1KiB'")?;
    let unrelated = [
        "events-2026-3-1.jsonl",
        "events-not-a-day.jsonl",
        "timer.db",
        "events-2000-01-01.jsonl.bak",
    ];
    for name in unrelated {
        fs::write(dir.path().join(name), "keep")?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("timer.db", dir.path().join("events-2000-01-02.jsonl"))?;
    let active = JsonEventLog::new(dir.path())?;
    active.store_at(&sample(NOW).with_payload("x".repeat(2000)), at(NOW))?;
    active.flush()?;
    drop(active);
    let log = JsonEventLog::new(dir.path())?;
    let first = maintenance.run(&store, Some(&log), &config, at(NOW));
    assert!(first.errors.is_empty(), "{first:?}");
    assert_eq!(first.files_deleted.len(), 1);
    assert_eq!(first.log_bytes, 0);
    assert!(first.storage_pressure);
    for i in 1..16 {
        log.store_at(&sample(NOW + i), at(NOW + i))?;
        let pass = maintenance.run(&store, Some(&log), &config, at(NOW + i));
        assert!(pass.errors.is_empty(), "{pass:?}");
        assert!((1..=1024).contains(&pass.log_bytes));
    }
    for name in unrelated {
        assert_eq!(fs::read_to_string(dir.path().join(name))?, "keep");
    }
    #[cfg(unix)]
    assert!(dir.path().join("events-2000-01-02.jsonl").is_symlink());
    Ok(())
}

#[test]
fn sustained_traffic_reaches_a_plateau_across_rotations_and_a_restart() -> TestResult {
    for settings in [
        "retention = '200ms'",
        "max_size = '40KiB'\njson_log_max_size = '64KiB'",
        "retention = '200ms'\nmax_size = '40KiB'\njson_log_max_size = '64KiB'",
    ] {
        let config = policy(&format!("{settings}\nprune_interval = '100ms'"))?;
        let dir = tempdir()?;
        let db = dir.path().join("events.db");
        let mut peak_pages = 0;
        for generation in 0..2 {
            let store = SqliteEventStore::new(&db)?;
            let reader = Connection::open(&db)?;
            let log = JsonEventLog::new(dir.path().join("logs"))?;
            let mut maintenance = Maintenance::default();
            for cycle in 0..8 {
                let start = NOW + generation * 800 + cycle * 100;
                for ms in start..start + 100 {
                    let event = sample(ms).with_payload("x".repeat(200));
                    store.store(&event)?;
                    log.store_at(&event, at(ms))?;
                }
                let pass = maintenance.run(&store, Some(&log), &config, at(start + 100));
                assert!(pass.errors.is_empty() && !pass.more, "{pass:?}");
                let rows = store.count()?;
                let total_in = start - NOW + 100;
                assert_eq!(marker(&reader)?.0 + rows, total_in);
                assert_eq!(store.query_by_time_range(start + 99, start + 100)?.len(), 1);
                if let Some(budget) = config.max_size {
                    let bytes = pass.retained_bytes.ok_or("missing size counter")?;
                    assert!(bytes <= budget.get() && bytes > 0);
                    assert!(pass.log_bytes <= 65536);
                } else {
                    assert_eq!(rows, total_in.min(200));
                }
                let on_disk = fs::read_dir(log.directory())?.try_fold(0u64, |n, entry| {
                    std::io::Result::Ok(n + entry?.metadata()?.len())
                })?;
                assert_eq!(on_disk, pass.log_bytes);
                assert!((1..=3 * 65_536).contains(&on_disk));
                let pages =
                    reader.pragma_query_value(None, "page_count", |row| row.get::<_, u64>(0))?;
                if generation == 0 {
                    peak_pages = peak_pages.max(pages);
                } else {
                    // The second 800 writes reuse freed pages. Allow a few
                    // additional splits as the timestamp and ID indexes grow.
                    assert!(
                        pages <= peak_pages + 16,
                        "{settings}: {pages} vs {peak_pages}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn current_writes_and_recent_reads_survive_concurrent_pruning() -> TestResult {
    use std::sync::Barrier;
    let dir = tempdir()?;
    let path = dir.path().join("events.db");
    let store = SqliteEventStore::new(&path)?;
    let config = policy("retention = '1s'")?;
    for i in 0..2048 {
        store.store(&sample(i))?;
    }
    store.store(&sample(NOW))?;
    let barrier = Barrier::new(3);
    let reader = Connection::open(&path)?;
    std::thread::scope(|scope| -> TestResult {
        let writer = scope.spawn(|| -> Result<(), EventStoreError> {
            barrier.wait();
            for i in 1..=512 {
                store.store(&sample(NOW + i))?;
            }
            Ok(())
        });
        let maintenance = scope.spawn(|| {
            barrier.wait();
            Maintenance::default().run(&store, None, &config, at(NOW))
        });
        barrier.wait();
        let mut previous = 1;
        for _ in 0..128 {
            let current: u64 = reader.query_row(
                "SELECT count(*) FROM events WHERE timestamp_ms >= ?",
                [NOW],
                |row| row.get(0),
            )?;
            assert!(current >= previous);
            previous = current;
        }
        writer.join().map_err(|_| "publisher panicked")??;
        let pass = maintenance.join().map_err(|_| "pruner panicked")?;
        assert!(pass.errors.is_empty(), "{pass:?}");
        assert_eq!(pass.events_deleted, 2048);
        Ok(())
    })?;
    assert_eq!(store.count()?, 513);
    assert_eq!(store.query_by_time_range(NOW, NOW + 512)?.len(), 513);
    Ok(())
}

#[test]
fn log_pruning_limits_work_and_never_follows_a_replaced_segment() -> TestResult {
    let dir = tempdir()?;
    let log = JsonEventLog::new(dir.path())?;
    let store = SqliteEventStore::in_memory()?;
    let config = policy("retention = '1s'")?;
    let mut maintenance = Maintenance::default();
    let path = |ms| {
        dir.path().join(
            at(ms)
                .format("events-%Y-%m-%dT%H%M%S%.3fZ.jsonl")
                .to_string(),
        )
    };
    for i in 0..257 {
        fs::write(path(NOW + i), "old")?;
    }
    let first = maintenance.run(&store, Some(&log), &config, at(NOW + 3000));
    assert_eq!(first.files_deleted.len(), 256);
    assert!(first.more);
    let remaining = path(NOW + 256);
    fs::remove_file(&remaining)?;
    fs::create_dir(&remaining)?;
    let failed = maintenance.run(&store, Some(&log), &config, at(NOW + 3001));
    assert_eq!(failed.errors.len(), 1);
    assert!(remaining.is_dir());
    let recovered = maintenance.run(&store, Some(&log), &config, at(NOW + 3002));
    assert!(recovered.errors.is_empty() && !recovered.more);
    assert_eq!(recovered.log_bytes, 0);
    Ok(())
}
