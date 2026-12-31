//! The rows behind durable subscriptions.
//!
//! One row per subscriber and event, written in the transaction that stores
//! the event and deleted by its acknowledgement. The row carries its own copy
//! of the message, so retention can prune history freely without taking an
//! event that somebody is still owed.

use super::{Connection, EventStoreError, INSERT_FRESH, SqliteEventStore, columns, params};
use crate::durable::{
    Changes, DeliveryId, DeliveryLimits, Leased, Outcome, Settlement, Subscription, clip_reason,
    dead_letter,
};
use crate::messages::EmergentMessage;
use rusqlite::{OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::io;

// Persistent encoding of a row's state. The queries below spell out 0 and 1.
// State 1 is a delivery somebody holds, and `due_ms` is when it is taken back.
/// Can be handed out once `due_ms` has passed.
const READY: u8 = 0;
/// Belongs to no subscription in the current config.
const PARKED: u8 = 2;

/// Stop adding to a batch once it is this large.
const BATCH_BYTES: usize = super::replay::PAGE_BYTES;
/// Largest original message copied into its dead letter.
const DEAD_LETTER_BYTES: usize = 8 * 1024 * 1024;

/// What startup found waiting for one subscriber name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backlog {
    /// The primitive's name.
    pub name: String,
    /// Events that will be delivered.
    pub waiting: u64,
    /// Events the current config no longer delivers. They are kept.
    pub parked: u64,
}

/// What a pass over the deadlines found.
#[derive(Debug, Default)]
pub(crate) struct Swept {
    pub changes: Changes,
    /// Sequences taken back from a subscriber that ran out of time.
    pub expired: Vec<i64>,
    /// Subscribers with something ready to be handed out.
    pub ready: Vec<String>,
}

/// One held event, read back to decide what becomes of a failed attempt.
struct Attempt {
    sequence: i64,
    subscription: String,
    envelope: String,
    attempts: u32,
}

fn limits_of(subscriptions: &[Subscription], name: &str) -> Option<DeliveryLimits> {
    subscriptions
        .iter()
        .find(|s| s.name == name)
        .map(|s| s.limits)
}

/// Hold `message` for every subscription that covers it.
///
/// A publisher that retries with the same message ID while the first copy is
/// still waiting does not queue it twice.
pub(super) fn enqueue(
    conn: &Connection,
    subscriptions: &[Subscription],
    message: &EmergentMessage,
) -> Result<(), EventStoreError> {
    let mut envelope = None;
    for subscription in subscriptions {
        if !subscription.covers(message.message_type.as_str()) {
            continue;
        }
        let envelope = match &envelope {
            Some(text) => text,
            None => envelope.insert(serde_json::to_string(message)?),
        };
        conn.prepare_cached(
            "INSERT INTO durable_deliveries(subscription, event_id, message_type, envelope)
             VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
        )?
        .execute(params![
            subscription.name,
            message.id.to_string(),
            message.message_type.as_str(),
            envelope
        ])?;
    }
    Ok(())
}

/// Decide what becomes of an event whose latest delivery failed.
fn fail(
    conn: &Connection,
    subscriptions: &[Subscription],
    attempt: &Attempt,
    reason: &str,
    now_ms: u64,
    changes: &mut Changes,
) -> Result<(), EventStoreError> {
    let Some(limits) = limits_of(subscriptions, &attempt.subscription) else {
        return Ok(());
    };
    if attempt.attempts >= limits.max_deliveries {
        return bury(conn, subscriptions, attempt, reason, changes);
    }
    let due = now_ms.saturating_add(limits.backoff_ms(attempt.attempts));
    conn.prepare_cached(
        "UPDATE durable_deliveries SET state = ?, due_ms = ?, last_error = ? WHERE sequence = ?",
    )?
    .execute(params![
        READY,
        sql_ms(due),
        clip_reason(reason),
        attempt.sequence
    ])?;
    changes.wake_by(due);
    Ok(())
}

/// Swap an event nobody could process for a `system.dead.<name>` event.
fn bury(
    conn: &Connection,
    subscriptions: &[Subscription],
    attempt: &Attempt,
    reason: &str,
    changes: &mut Changes,
) -> Result<(), EventStoreError> {
    let original = serde_json::from_str(&attempt.envelope)?;
    let letter = dead_letter(
        &attempt.subscription,
        &original,
        attempt.envelope.len() <= DEAD_LETTER_BYTES,
        attempt.attempts,
        clip_reason(reason),
    )?;
    conn.prepare_cached(INSERT_FRESH)?
        .execute(columns(&letter.id.to_string(), &letter)?)?;
    enqueue(conn, subscriptions, &letter)?;
    forget(conn, attempt.sequence)?;
    changes.dead.push(letter);
    Ok(())
}

fn forget(conn: &Connection, sequence: i64) -> rusqlite::Result<()> {
    conn.prepare_cached("DELETE FROM durable_deliveries WHERE sequence = ?")?
        .execute([sequence])?;
    Ok(())
}

/// SQLite integers are signed.
fn sql_ms(at: u64) -> i64 {
    i64::try_from(at).unwrap_or(i64::MAX)
}

fn attempt_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<Attempt> {
    Ok(Attempt {
        sequence: row.get(0)?,
        subscription: row.get(1)?,
        envelope: row.get(2)?,
        attempts: row.get(3)?,
    })
}

const ATTEMPT: &str =
    "SELECT sequence, subscription, envelope, attempts FROM durable_deliveries WHERE state = 1";

fn settle(
    conn: &Connection,
    subscriptions: &[Subscription],
    name: &str,
    settlement: &Settlement,
    now_ms: u64,
    changes: &mut Changes,
) -> Result<(), EventStoreError> {
    let DeliveryId { sequence, attempt } = settlement.delivery;
    // The attempt number is the fence. It has moved on if the event was
    // handed out again, and the row is gone if somebody else finished it.
    let held: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM durable_deliveries
             WHERE sequence = ? AND subscription = ? AND attempts = ? AND state = 1)",
        )?
        .query_row(params![sequence, name, attempt], |row| row.get(0))?;
    if !held {
        changes.stale.push(settlement.delivery);
        return Ok(());
    }
    match settlement.outcome {
        Outcome::Ack => forget(conn, sequence)?,
        Outcome::Release => {
            conn.prepare_cached(
                "UPDATE durable_deliveries SET state = 0, attempts = attempts - 1, due_ms = 0
                 WHERE sequence = ?",
            )?
            .execute([sequence])?;
        }
        Outcome::Extend => {
            if let Some(limits) = limits_of(subscriptions, name) {
                let due = now_ms.saturating_add(limits.ack_timeout_ms);
                conn.prepare_cached("UPDATE durable_deliveries SET due_ms = ? WHERE sequence = ?")?
                    .execute(params![sql_ms(due), sequence])?;
                changes.wake_by(due);
            }
        }
        Outcome::Nack => {
            let row = conn
                .prepare_cached(&format!("{ATTEMPT} AND sequence = ?"))?
                .query_row([sequence], attempt_from)?;
            let reason = settlement.error.as_deref().unwrap_or("rejected by worker");
            fail(conn, subscriptions, &row, reason, now_ms, changes)?;
        }
    }
    Ok(())
}

/// Hand out up to `max` ready events, oldest first.
fn lease(
    conn: &Connection,
    subscriptions: &[Subscription],
    name: &str,
    max: usize,
    now_ms: u64,
    changes: &mut Changes,
) -> Result<(), EventStoreError> {
    let Some(limits) = limits_of(subscriptions, name) else {
        return Ok(());
    };
    let due = now_ms.saturating_add(limits.ack_timeout_ms);
    let mut next = conn.prepare_cached(
        "SELECT sequence, subscription, envelope, attempts FROM durable_deliveries
         WHERE subscription = ? AND state = 0 AND due_ms <= ? ORDER BY sequence LIMIT 1",
    )?;
    let mut take = conn.prepare_cached(
        "UPDATE durable_deliveries SET state = 1, attempts = ?, due_ms = ? WHERE sequence = ?",
    )?;
    let mut bytes = 0;
    while changes.leased.len() < max {
        let Some(mut row) = next
            .query_row(params![name, sql_ms(now_ms)], attempt_from)
            .optional()?
        else {
            break;
        };
        // The last permitted attempt ended with the engine itself, or the
        // limit has been lowered since.
        if row.attempts >= limits.max_deliveries {
            let reason = "the engine stopped before it was acknowledged";
            bury(conn, subscriptions, &row, reason, changes)?;
            continue;
        }
        let size = row.envelope.len();
        if bytes != 0 && bytes + size > BATCH_BYTES {
            break;
        }
        let message: Value = serde_json::from_str(&row.envelope)?;
        // MessagePack can be the longer encoding, for example of short floats.
        if size > BATCH_BYTES
            && rmp_serde::to_vec_named(&message)
                .map_err(io::Error::other)?
                .len()
                > super::replay::SINGLE_EVENT_BYTES
        {
            row.attempts += 1;
            bury(
                conn,
                subscriptions,
                &row,
                "too large to deliver in one frame",
                changes,
            )?;
            continue;
        }
        bytes += size;
        let attempt = row.attempts + 1;
        take.execute(params![attempt, sql_ms(due), row.sequence])?;
        changes.leased.push(Leased {
            id: DeliveryId {
                sequence: row.sequence,
                attempt,
            },
            message,
        });
        changes.wake_by(due);
    }
    Ok(())
}

impl SqliteEventStore {
    /// Start holding events for these subscriptions.
    ///
    /// Nothing is in flight at startup, so what an earlier engine had handed
    /// out is ready again. Events held for a subscription or topic that has
    /// left the config are parked: kept, and delivered if it comes back.
    ///
    /// # Errors
    ///
    /// Returns an error if the table cannot be created or read.
    pub fn enable_durable(
        &mut self,
        subscriptions: Vec<Subscription>,
    ) -> Result<Vec<Backlog>, EventStoreError> {
        let conn = self
            .conn
            .get_mut()
            .map_err(|e| EventStoreError::LockPoisoned(e.to_string()))?;
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'durable_deliveries')",
            [],
            |row| row.get(0),
        )?;
        if !exists && subscriptions.is_empty() {
            return Ok(Vec::new());
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS durable_deliveries (
                 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                 subscription TEXT NOT NULL,
                 event_id TEXT NOT NULL,
                 message_type TEXT NOT NULL,
                 state INTEGER NOT NULL DEFAULT 0,
                 attempts INTEGER NOT NULL DEFAULT 0,
                 due_ms INTEGER NOT NULL DEFAULT 0,
                 last_error TEXT,
                 envelope TEXT NOT NULL,
                 UNIQUE(subscription, event_id, message_type)
             );
             CREATE INDEX IF NOT EXISTS durable_next
                 ON durable_deliveries(subscription, state, sequence);
             CREATE INDEX IF NOT EXISTS durable_due ON durable_deliveries(state, due_ms);",
        )?;
        let held = tx
            .prepare(
                "SELECT subscription, message_type, COUNT(*) FROM durable_deliveries
                 GROUP BY subscription, message_type ORDER BY subscription",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<Vec<(String, String, u64)>, _>>()?;
        let mut backlogs: Vec<Backlog> = Vec::new();
        for (name, message_type, count) in held {
            let covered = subscriptions
                .iter()
                .any(|s| s.name == name && s.covers(&message_type));
            tx.execute(
                "UPDATE durable_deliveries
                 SET state = ?1, due_ms = CASE state WHEN 0 THEN due_ms ELSE 0 END
                 WHERE subscription = ?2 AND message_type = ?3 AND state != ?1",
                params![if covered { READY } else { PARKED }, name, message_type],
            )?;
            if backlogs.last().is_none_or(|b| b.name != name) {
                backlogs.push(Backlog {
                    name,
                    waiting: 0,
                    parked: 0,
                });
            }
            if let Some(backlog) = backlogs.last_mut() {
                if covered {
                    backlog.waiting += count;
                } else {
                    backlog.parked += count;
                }
            }
        }
        tx.commit()?;
        self.durable = subscriptions;
        Ok(backlogs)
    }

    fn deliveries<T>(
        &self,
        work: impl FnOnce(&Connection, &[Subscription]) -> Result<T, EventStoreError>,
    ) -> Result<T, EventStoreError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| EventStoreError::LockPoisoned(format!("conn lock: {e}")))?;
        let tx = conn.transaction()?;
        let value = work(&tx, &self.durable)?;
        tx.commit()?;
        Ok(value)
    }

    /// Fail abandoned deliveries, apply settlements, then hand out up to `max`
    /// events, all in one transaction.
    pub(crate) fn exchange_deliveries(
        &self,
        name: &str,
        abandoned: &[i64],
        settlements: &[Settlement],
        max: usize,
        now_ms: u64,
    ) -> Result<Changes, EventStoreError> {
        self.deliveries(|conn, subscriptions| {
            let mut changes = Changes::default();
            for sequence in abandoned {
                let row = conn
                    .prepare_cached(&format!("{ATTEMPT} AND sequence = ?"))?
                    .query_row([sequence], attempt_from)
                    .optional()?;
                if let Some(row) = row {
                    let reason = "the worker disconnected before acknowledging it";
                    fail(conn, subscriptions, &row, reason, now_ms, &mut changes)?;
                }
            }
            for settlement in settlements {
                settle(conn, subscriptions, name, settlement, now_ms, &mut changes)?;
            }
            lease(conn, subscriptions, name, max, now_ms, &mut changes)?;
            Ok(changes)
        })
    }

    /// Take back what is overdue and find the next deadline.
    pub(crate) fn sweep_deliveries(&self, now_ms: u64) -> Result<Swept, EventStoreError> {
        self.deliveries(|conn, subscriptions| {
            let mut swept = Swept::default();
            let overdue = conn
                .prepare_cached(&format!("{ATTEMPT} AND due_ms <= ?"))?
                .query_map([sql_ms(now_ms)], attempt_from)?
                .collect::<Result<Vec<_>, _>>()?;
            for row in overdue {
                fail(
                    conn,
                    subscriptions,
                    &row,
                    "not acknowledged within the ack timeout",
                    now_ms,
                    &mut swept.changes,
                )?;
                swept.expired.push(row.sequence);
            }
            swept.changes.wake_at = conn
                .prepare_cached(
                    "SELECT min(due_ms) FROM (
                         SELECT min(due_ms) AS due_ms FROM durable_deliveries WHERE state = 1
                         UNION ALL
                         SELECT min(due_ms) FROM durable_deliveries WHERE state = 0 AND due_ms > ?
                     )",
                )?
                .query_row([sql_ms(now_ms)], |row| row.get(0))?;
            for subscription in subscriptions {
                let ready: bool = conn
                    .prepare_cached(
                        "SELECT EXISTS(SELECT 1 FROM durable_deliveries
                         WHERE subscription = ? AND state = 0 AND due_ms <= ?)",
                    )?
                    .query_row(params![subscription.name, sql_ms(now_ms)], |row| row.get(0))?;
                if ready {
                    swept.ready.push(subscription.name.clone());
                }
            }
            Ok(swept)
        })
    }

    /// Take back everything still handed out, without counting an attempt.
    ///
    /// For an orderly shutdown, where the engine interrupted the work and the
    /// event is not to blame.
    ///
    /// # Errors
    ///
    /// Returns an error if the update fails.
    pub fn release_deliveries(&self) -> Result<usize, EventStoreError> {
        if self.durable.is_empty() {
            return Ok(0);
        }
        self.deliveries(|conn, _| {
            Ok(conn.execute(
                "UPDATE durable_deliveries SET state = 0, attempts = attempts - 1, due_ms = 0
                 WHERE state = 1",
                [],
            )?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_store::EventStore;

    fn worker(name: &str, topics: &[&str]) -> Subscription {
        Subscription {
            name: name.into(),
            topics: topics.iter().map(ToString::to_string).collect(),
            limits: DeliveryLimits {
                ack_timeout_ms: 1000,
                max_deliveries: 2,
                retry_backoff_ms: 100,
            },
        }
    }

    fn store(subscriptions: Vec<Subscription>) -> anyhow::Result<SqliteEventStore> {
        let mut store = SqliteEventStore::in_memory()?;
        store.enable_durable(subscriptions)?;
        Ok(store)
    }

    fn put(store: &SqliteEventStore, topic: &str) -> anyhow::Result<EmergentMessage> {
        let message = EmergentMessage::new(topic)
            .with_source("source")
            .with_payload(serde_json::json!({"n": 1}));
        store.store(&message)?;
        Ok(message)
    }

    fn take(store: &SqliteEventStore, name: &str, max: usize, now: u64) -> anyhow::Result<Changes> {
        Ok(store.exchange_deliveries(name, &[], &[], max, now)?)
    }

    fn say(
        store: &SqliteEventStore,
        name: &str,
        id: DeliveryId,
        outcome: Outcome,
        now: u64,
    ) -> anyhow::Result<Changes> {
        let settlement = Settlement {
            delivery: id,
            outcome,
            error: Some("boom".into()),
        };
        Ok(store.exchange_deliveries(name, &[], &[settlement], 0, now)?)
    }

    fn only(changes: &Changes) -> anyhow::Result<&Leased> {
        match changes.leased.as_slice() {
            [one] => Ok(one),
            other => anyhow::bail!("expected one delivery, got {other:?}"),
        }
    }

    fn held(store: &SqliteEventStore) -> anyhow::Result<u64> {
        let conn = store
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        Ok(conn.query_row("SELECT COUNT(*) FROM durable_deliveries", [], |r| r.get(0))?)
    }

    #[test]
    fn events_are_handed_out_in_order_and_forgotten_once_acknowledged() -> anyhow::Result<()> {
        let store = store(vec![worker("a", &["task.*"]), worker("b", &["task.one"])])?;
        let one = put(&store, "task.one")?;
        let two = put(&store, "task.two")?;
        put(&store, "other")?;
        assert_eq!(held(&store)?, 3);

        let batch = take(&store, "a", 8, 0)?;
        let ids: Vec<_> = batch.leased.iter().map(|l| &l.message["id"]).collect();
        assert_eq!(
            ids,
            [&serde_json::json!(one.id), &serde_json::json!(two.id)]
        );
        assert_eq!(batch.wake_at, Some(1000));
        // Nothing is handed out twice while it is outstanding.
        assert!(take(&store, "a", 8, 0)?.leased.is_empty());
        for leased in &batch.leased {
            assert!(
                say(&store, "a", leased.id, Outcome::Ack, 1)?
                    .stale
                    .is_empty()
            );
        }
        assert_eq!(held(&store)?, 1, "the other subscriber's copy stays");
        assert_eq!(
            only(&take(&store, "b", 8, 0)?)?.message["id"],
            serde_json::json!(one.id)
        );
        Ok(())
    }

    #[test]
    fn a_failed_delivery_backs_off_then_becomes_a_dead_letter() -> anyhow::Result<()> {
        let store = store(vec![
            worker("a", &["task"]),
            worker("undertaker", &["system.dead.*"]),
        ])?;
        let message = put(&store, "task")?;
        let first = only(&take(&store, "a", 1, 0)?)?.id;
        let failed = say(&store, "a", first, Outcome::Nack, 10)?;
        assert_eq!(failed.wake_at, Some(110));
        assert!(take(&store, "a", 1, 109)?.leased.is_empty());

        let second = only(&take(&store, "a", 1, 110)?)?.id;
        assert_eq!(second.attempt, 2);
        let failed = say(&store, "a", second, Outcome::Nack, 120)?;
        let [letter] = failed.dead.as_slice() else {
            anyhow::bail!("expected a dead letter");
        };
        assert_eq!(letter.message_type.as_str(), "system.dead.a");
        assert_eq!(letter.payload["deliveries"], 2);
        assert_eq!(letter.payload["reason"], "boom");
        assert_eq!(letter.payload["message"], serde_json::to_value(&message)?);
        assert_eq!(
            letter.causation_id.as_ref().map(ToString::to_string),
            Some(message.id.to_string())
        );
        assert_eq!(store.query_by_type("system.dead.a")?.len(), 1);
        // The letter is itself held for a durable subscriber.
        assert!(take(&store, "a", 1, 9999)?.leased.is_empty());
        assert_eq!(
            only(&take(&store, "undertaker", 1, 120)?)?.message["id"],
            serde_json::json!(letter.id)
        );
        Ok(())
    }

    #[test]
    fn a_late_worker_cannot_settle_an_event_that_was_handed_out_again() -> anyhow::Result<()> {
        let store = store(vec![worker("a", &["task"]), worker("b", &["task"])])?;
        put(&store, "task")?;
        let slow = only(&take(&store, "a", 1, 0)?)?.id;
        assert!(store.sweep_deliveries(999)?.expired.is_empty());
        let swept = store.sweep_deliveries(1000)?;
        assert_eq!(swept.expired, [slow.sequence]);
        assert_eq!(swept.changes.wake_at, Some(1100));
        let again = only(&take(&store, "a", 1, 1100)?)?.id;
        for outcome in [
            Outcome::Ack,
            Outcome::Nack,
            Outcome::Release,
            Outcome::Extend,
        ] {
            assert_eq!(say(&store, "a", slow, outcome, 1100)?.stale, [slow]);
            // Nor can another subscriber settle it.
            assert_eq!(say(&store, "b", again, outcome, 1100)?.stale, [again]);
        }
        assert!(
            say(&store, "a", again, Outcome::Ack, 1100)?
                .stale
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn extending_a_delivery_restarts_its_timeout() -> anyhow::Result<()> {
        let store = store(vec![worker("a", &["task"])])?;
        put(&store, "task")?;
        let id = only(&take(&store, "a", 1, 0)?)?.id;
        assert_eq!(
            say(&store, "a", id, Outcome::Extend, 900)?.wake_at,
            Some(1900)
        );
        assert!(store.sweep_deliveries(1899)?.expired.is_empty());
        assert_eq!(store.sweep_deliveries(1900)?.expired, [id.sequence]);
        Ok(())
    }

    #[test]
    fn interrupted_work_is_released_without_counting_an_attempt() -> anyhow::Result<()> {
        let store = store(vec![worker("a", &["task"])])?;
        put(&store, "task")?;
        for _ in 0..5 {
            let id = only(&take(&store, "a", 1, 0)?)?.id;
            assert_eq!(id.attempt, 1);
            say(&store, "a", id, Outcome::Release, 0)?;
        }
        assert_eq!(only(&take(&store, "a", 1, 0)?)?.id.attempt, 1);
        assert_eq!(store.release_deliveries()?, 1);
        assert_eq!(only(&take(&store, "a", 1, 0)?)?.id.attempt, 1);
        Ok(())
    }

    #[test]
    fn a_disconnected_worker_uses_up_an_attempt() -> anyhow::Result<()> {
        let store = store(vec![worker("a", &["task"])])?;
        put(&store, "task")?;
        for attempt in 1..=2 {
            let now = u64::from(attempt) * 1000;
            let id = only(&take(&store, "a", 1, now)?)?.id;
            assert_eq!(id.attempt, attempt);
            let changes = store.exchange_deliveries("a", &[id.sequence], &[], 1, now)?;
            assert_eq!(changes.dead.len(), usize::from(attempt == 2));
        }
        assert_eq!(held(&store)?, 0);
        Ok(())
    }

    #[test]
    fn a_publish_retried_with_its_id_is_queued_once_per_topic() -> anyhow::Result<()> {
        let store = store(vec![worker("a", &["*"])])?;
        let message = put(&store, "task")?;
        store.store(&message)?;
        assert_eq!(held(&store)?, 1);
        let mut renamed = message;
        renamed.message_type = crate::messages::MessageType::new("task.routed")?;
        store.store(&renamed)?;
        assert_eq!(held(&store)?, 2);
        Ok(())
    }

    #[test]
    fn held_events_outlive_retention_and_a_restart() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("events.db");
        let mut store = SqliteEventStore::new(&path)?;
        store.enable_durable(vec![worker("a", &["task", "gone"]), worker("b", &["task"])])?;
        put(&store, "task")?;
        put(&store, "gone")?;
        assert_eq!(take(&store, "a", 1, 0)?.leased.len(), 1);
        store.delete_before(u64::MAX >> 1)?;
        assert_eq!(store.count()?, 0);
        drop(store);

        // The engine died with a delivery outstanding, and came back without
        // `b` and without one of `a`'s topics.
        let mut store = SqliteEventStore::new(&path)?;
        let backlogs = store.enable_durable(vec![worker("a", &["task"])])?;
        assert_eq!(
            backlogs,
            [("a", 1, 1), ("b", 0, 1)].map(|(name, waiting, parked)| Backlog {
                name: name.into(),
                waiting,
                parked
            })
        );
        let batch = take(&store, "a", 8, 0)?;
        assert_eq!(only(&batch)?.id.attempt, 2, "the crash used up an attempt");
        drop(store);

        let mut store = SqliteEventStore::new(&path)?;
        let backlogs =
            store.enable_durable(vec![worker("a", &["task", "gone"]), worker("b", &["task"])])?;
        assert!(backlogs.iter().all(|b| b.parked == 0), "{backlogs:?}");
        assert_eq!(take(&store, "b", 8, 0)?.leased.len(), 1);
        Ok(())
    }

    #[test]
    fn a_failed_insert_stores_neither_the_event_nor_the_delivery() -> anyhow::Result<()> {
        let store = store(vec![worker("a", &["task"])])?;
        store
            .conn
            .lock()
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .execute_batch(
                "CREATE TRIGGER fail BEFORE INSERT ON durable_deliveries
                 BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )?;
        assert!(put(&store, "task").is_err());
        assert_eq!(store.count()?, 0);
        Ok(())
    }

    #[test]
    fn an_event_too_large_for_a_frame_is_reported_instead_of_blocking() -> anyhow::Result<()> {
        let store = store(vec![worker("a", &["task"])])?;
        let huge = EmergentMessage::new("task")
            .with_source("source")
            .with_payload(Value::String("x".repeat(17 * 1024 * 1024)));
        store.store(&huge)?;
        let small = put(&store, "task")?;
        let changes = take(&store, "a", 1, 0)?;
        assert_eq!(only(&changes)?.message["id"], serde_json::json!(small.id));
        assert_eq!(changes.dead.len(), 1);
        assert_eq!(changes.dead[0].payload["message"], Value::Null);
        Ok(())
    }
}
