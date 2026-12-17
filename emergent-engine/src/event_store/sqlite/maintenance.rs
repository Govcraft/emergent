//! Indexed, oldest-first retention. One transaction holds the writer only
//! for the next prefix, so publishers can acquire it between batches.

use super::{Connection, EventStoreError, SqliteEventStore, params};
use rusqlite::TransactionBehavior;
use std::time::Duration;

const BATCH: u64 = 256;

pub(super) fn initialize(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS event_retention (
             singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
             evicted_through_ms INTEGER,
             deleted_total INTEGER NOT NULL DEFAULT 0,
             retained_bytes INTEGER CHECK(retained_bytes >= 0),
             last_success_ms INTEGER
         );",
    )?;
    // Reopening a migrated WAL database must work while another writer is
    // busy. Even INSERT OR IGNORE would take a write lock for an existing row.
    let initialized: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM event_retention WHERE singleton = 1)",
        [],
        |row| row.get(0),
    )?;
    if !initialized {
        conn.execute(
            "INSERT OR IGNORE INTO event_retention(singleton) VALUES(1)",
            [],
        )?;
    }
    Ok(())
}

/// Bytes of the seven text fields plus a fixed eight bytes for the timestamp.
/// SQLite's octet_length reads a column's encoded length without loading a
/// potentially large JSON value. Prefixes are SQL literals from this module.
fn row_size(prefix: &str) -> String {
    let mut expression = String::from("8");
    for field in [
        "id",
        "source",
        "message_type",
        "correlation_id",
        "causation_id",
        "payload_json",
        "metadata_json",
    ] {
        expression.push_str(&format!(" + coalesce(octet_length({prefix}{field}),0)"));
    }
    expression
}

/// On first enabling a size target, count existing data once. The engine is
/// the only writer and enables recursive triggers for INSERT OR REPLACE.
fn enable_accounting(conn: &Connection) -> rusqlite::Result<()> {
    let current = row_size("");
    let new = row_size("NEW.");
    let old = row_size("OLD.");
    conn.execute_batch(&format!(
        "UPDATE event_retention SET retained_bytes = (SELECT coalesce(sum({current}), 0) FROM events);
         CREATE TRIGGER IF NOT EXISTS event_bytes_insert AFTER INSERT ON events BEGIN
             UPDATE event_retention SET retained_bytes = retained_bytes + ({new});
         END;
         CREATE TRIGGER IF NOT EXISTS event_bytes_delete AFTER DELETE ON events BEGIN
             UPDATE event_retention SET retained_bytes = retained_bytes - ({old});
         END;
         CREATE TRIGGER IF NOT EXISTS event_bytes_update AFTER UPDATE ON events BEGIN
             UPDATE event_retention SET retained_bytes = retained_bytes - ({old}) + ({new});
         END;"
    ))
}

#[derive(Debug, Default)]
pub(crate) struct Batch {
    pub deleted: u64,
    pub retained_bytes: Option<u64>,
    pub more: bool,
    pub pressure: bool,
}

fn retained_bytes(conn: &Connection) -> rusqlite::Result<Option<u64>> {
    conn.query_row(
        "SELECT retained_bytes FROM event_retention WHERE singleton = 1",
        [],
        |row| row.get(0),
    )
}

/// The engine inserts an attempt immediately before its report with the same
/// timestamp. Inspect just the boundary where a byte or batch limit could
/// separate them. The normal age scan can still use the covering index.
fn starts_pair(conn: &Connection, rowid: i64) -> rusqlite::Result<bool> {
    conn.prepare_cached(
        "SELECT source = 'emergent-engine' AND message_type GLOB 'system.attempt.*'
           AND id = (SELECT causation_id FROM events AS next
                     WHERE next.timestamp_ms = events.timestamp_ms AND next.rowid > events.rowid
                     ORDER BY next.rowid LIMIT 1)
         FROM events WHERE rowid = ?",
    )?
    .query_row([rowid], |row| {
        Ok(row.get::<_, Option<bool>>(0)?.unwrap_or(false))
    })
}

/// Return the smallest complete old prefix satisfying both limits, or one batch.
fn prefix(
    conn: &Connection,
    cutoff: Option<u64>,
    excess: u64,
) -> rusqlite::Result<(u64, u64, bool)> {
    // With no size pressure the timestamp index alone answers this query.
    let size = if excess == 0 {
        String::from("0")
    } else {
        row_size("")
    };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT timestamp_ms, {size}, rowid FROM events ORDER BY timestamp_ms, rowid LIMIT ?"
    ))?;
    let mut rows = stmt.query([BATCH])?;
    let mut remaining = excess;
    let mut count = 0;
    let mut last = 0;
    let mut include_report = false;
    while let Some(row) = rows.next()? {
        let timestamp = row.get::<_, u64>(0)?;
        if !include_report && remaining == 0 && !cutoff.is_some_and(|bound| timestamp < bound) {
            break;
        }
        let next = remaining.saturating_sub(row.get(1)?);
        let full = count + 1 == BATCH;
        include_report = (full || (remaining != 0 && next == 0)) && starts_pair(conn, row.get(2)?)?;
        if full && include_report {
            // Leave both rows to the next transaction without exceeding BATCH.
            return Ok((count, last, true));
        }
        count += 1;
        last = timestamp;
        remaining = next;
    }
    Ok((count, last, count == BATCH))
}

impl SqliteEventStore {
    /// Maintenance yields immediately to another SQLite writer. Restore the
    /// connection's existing timeout before handing it back to ingestion.
    fn maintenance<T>(
        &self,
        work: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, EventStoreError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| EventStoreError::LockPoisoned(format!("conn lock: {e}")))?;
        let wait: u64 = conn.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
        conn.busy_timeout(Duration::ZERO)?;
        let result = (|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let value = work(&tx)?;
            tx.commit()?;
            Ok::<_, rusqlite::Error>(value)
        })();
        conn.busy_timeout(Duration::from_millis(wait))?;
        result.map_err(Into::into)
    }

    pub(crate) fn prune_batch(
        &self,
        cutoff: Option<u64>,
        budget: Option<u64>,
    ) -> Result<Batch, EventStoreError> {
        self.maintenance(|tx| {
            let mut bytes = retained_bytes(tx)?;
            if budget.is_some() && bytes.is_none() {
                enable_accounting(tx)?;
                bytes = retained_bytes(tx)?;
            }
            let excess = bytes
                .zip(budget)
                .map_or(0, |(used, target)| used.saturating_sub(target));
            let (count, last, more) = prefix(tx, cutoff, excess)?;
            if count != 0 {
                tx.execute(
                    "DELETE FROM events WHERE rowid IN
                         (SELECT rowid FROM events ORDER BY timestamp_ms, rowid LIMIT ?)",
                    [count],
                )?;
                tx.execute(
                    "UPDATE event_retention SET deleted_total = deleted_total + ?1,
                         evicted_through_ms = max(coalesce(evicted_through_ms, 0), ?2)
                     WHERE singleton = 1",
                    params![count, last],
                )?;
                bytes = retained_bytes(tx)?;
            }
            Ok(Batch {
                deleted: count,
                retained_bytes: bytes,
                more,
                pressure: excess > 0,
            })
        })
    }

    pub(crate) fn record_success(&self, now_ms: u64) -> Result<(), EventStoreError> {
        self.maintenance(|tx| {
            tx.execute(
                "UPDATE event_retention SET last_success_ms = ? WHERE singleton = 1",
                [now_ms],
            )?;
            Ok(())
        })
    }
}
