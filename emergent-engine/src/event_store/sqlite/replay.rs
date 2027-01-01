//! A durable insertion index separate from the legacy events schema. Sequence
//! allocation, retention markers and the event itself commit atomically.
//! Nothing is built until an operator enables the first replay reader.

use super::{Connection, EventStoreError, SqliteEventStore, params, row_to_message};
use crate::{
    agent_identity::{VerifiedSource, attributed_message},
    messages::MessageType,
    replay::Query,
};
use mti::prelude::*;
use rusqlite::{OpenFlags, TransactionBehavior};
use serde_json::{Value, json};
use std::{io, sync::Mutex};

// Limit ordinary batches rather than constructing 64 full-size publishes in
// memory. A larger event gets its own frame, reserving room for the private
// reply envelope and the page's fixed-size fields.
pub(super) const PAGE_BYTES: usize = 2 * 1024 * 1024;
pub(super) const SINGLE_EVENT_BYTES: usize = acton_reactive::ipc::protocol::MAX_FRAME_SIZE - 4096;

// Persistent encoding. Zero is deliberately the fail-closed default for
// pre-migration rows and any write without a matching admitted identity.
const AGENT: u8 = 1;
const PROCESS: u8 = 2;

pub(super) fn record_origin(
    conn: &Connection,
    id: &str,
    proof: VerifiedSource,
) -> rusqlite::Result<()> {
    let code = match proof {
        VerifiedSource::Agent => AGENT,
        VerifiedSource::Process => PROCESS,
    };
    let updated = conn
        .prepare_cached("UPDATE replay_positions SET attributed=? WHERE id=?")?
        .execute(params![code, id])?;
    if updated != 1 {
        return Err(rusqlite::Error::StatementChangedRows(updated));
    }
    Ok(())
}

pub(super) fn indexed(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='replay_store')",
        [],
        |row| row.get(0),
    )
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // The transaction includes the one-time backfill. Never rewrite historical
    // payloads, break existing indexes/triggers or trust pre-migration metadata.
    tx.execute_batch(
        "CREATE TABLE replay_store (
             singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
             store_id TEXT NOT NULL
         );
         CREATE TABLE replay_positions (
             sequence INTEGER PRIMARY KEY AUTOINCREMENT,
             id TEXT NOT NULL UNIQUE,
             message_type TEXT NOT NULL,
             correlation_id TEXT,
             attributed INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE replay_watermarks (
             message_type TEXT PRIMARY KEY,
             evicted_through INTEGER NOT NULL DEFAULT 0
         );
         INSERT INTO replay_positions(id, message_type, correlation_id)
             SELECT id, message_type, correlation_id FROM events ORDER BY rowid;
         CREATE INDEX replay_topic ON replay_positions(message_type);
         CREATE INDEX replay_trace ON replay_positions(message_type, correlation_id);

         CREATE TRIGGER replay_insert AFTER INSERT ON events BEGIN
             INSERT INTO replay_positions(id, message_type, correlation_id)
                 VALUES (NEW.id, NEW.message_type, NEW.correlation_id);
         END;

         CREATE TRIGGER replay_delete AFTER DELETE ON events BEGIN
             UPDATE replay_watermarks
             SET evicted_through = max(evicted_through,
                 (SELECT sequence FROM replay_positions WHERE id = OLD.id))
             WHERE message_type = OLD.message_type;
             DELETE FROM replay_positions WHERE id = OLD.id;
         END;",
    )?;
    tx.execute(
        "INSERT INTO replay_store(singleton,store_id) VALUES (1,?)",
        ["store".create_type_id::<V7>().to_string()],
    )?;
    tx.commit()
}

/// One WAL reader for all grants, independent of the writer's connection.
pub(crate) struct Reader(Mutex<Connection>);

impl Reader {
    pub(crate) fn open<'a>(
        store: &mut SqliteEventStore,
        topics: impl Iterator<Item = &'a MessageType>,
    ) -> Result<Self, EventStoreError> {
        let conn = store
            .conn
            .get_mut()
            .map_err(|e| EventStoreError::LockPoisoned(e.to_string()))?;
        if !store.replay_indexed {
            migrate(conn)?;
            store.replay_indexed = true;
        }
        // Bound watermark cardinality by operator-configured topics. Keep
        // former grants' markers so re-enabling a reader cannot hide a gap.
        // A deferred transaction remains read-only on an ordinary reopen,
        // even when another connection is holding the WAL write lock.
        let tx = conn.transaction()?;
        for topic in topics {
            let exists: bool = tx
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM replay_watermarks WHERE message_type = ?)",
                )?
                .query_row([topic.as_str()], |row| row.get(0))?;
            if !exists {
                tx.execute(
                    "INSERT INTO replay_watermarks(message_type) VALUES (?)",
                    [topic.as_str()],
                )?;
            }
        }
        tx.commit()?;
        let path = conn
            .path()
            .filter(|p| !p.is_empty())
            .ok_or(EventStoreError::NotInitialized)?;
        let reader = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Self(Mutex::new(reader)))
    }

    pub(crate) fn page(&self, query: &Query) -> Result<Value, EventStoreError> {
        let mut reader = self
            .0
            .lock()
            .map_err(|e| EventStoreError::LockPoisoned(e.to_string()))?;
        let snapshot = reader.transaction()?;
        let (store_id, head): (String, u64) = snapshot.query_row(
            "SELECT store_id, coalesce((SELECT seq FROM sqlite_sequence WHERE name='replay_positions'),0)
             FROM replay_store WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut evicted = 0_u64;
        let mut positions = Vec::new();
        for topic in &query.topics {
            let watermark = snapshot
                .prepare_cached(
                    "SELECT evicted_through FROM replay_watermarks WHERE message_type=?",
                )?
                .query_row([topic.as_str()], |row| row.get(0))?;
            evicted = evicted.max(watermark);
            collect_positions(&snapshot, topic, query, &mut positions)?;
        }
        // Merging bounded per-topic scans avoids a sort over the entire store
        // for multiple topics. Only decode rows destined for this page.
        positions.sort_unstable();
        let events = decode_page(&snapshot, &positions, query.limit)?;
        let more = positions.len() > events.len();
        let mut page = json!({
            "store_id":store_id, "head":head, "evicted_through":evicted, "more":more
        });
        page["events"] = Value::Array(events);
        Ok(page)
    }
}

fn collect_positions(
    conn: &Connection,
    topic: &MessageType,
    query: &Query,
    positions: &mut Vec<u64>,
) -> rusqlite::Result<()> {
    // SQLite appends rowid (our sequence) to both indexes. Each scan seeks
    // directly to the next position, even for a very sparse correlation.
    let after = query.after.unwrap_or(0);
    let take = query.limit + 1;
    let mut stmt;
    let mut rows;
    if let Some(id) = &query.id {
        stmt = conn.prepare_cached(
            "SELECT sequence FROM replay_positions WHERE id=? AND message_type=?",
        )?;
        rows = stmt.query(params![id.to_string(), topic.as_str()])?;
    } else if let Some(correlation) = &query.correlation_id {
        stmt = conn.prepare_cached(
            "SELECT sequence FROM replay_positions
             WHERE message_type=? AND correlation_id=? AND sequence>? ORDER BY sequence LIMIT ?",
        )?;
        rows = stmt.query(params![
            topic.as_str(),
            correlation.to_string(),
            after,
            take
        ])?;
    } else if query.after.is_some() {
        stmt = conn.prepare_cached(
            "SELECT sequence FROM replay_positions
             WHERE message_type=? AND sequence>? ORDER BY sequence LIMIT ?",
        )?;
        rows = stmt.query(params![topic.as_str(), after, take])?;
    } else {
        // Bootstrap only. The snapshot watermark is the next exclusive cursor.
        return Ok(());
    }
    while let Some(row) = rows.next()? {
        positions.push(row.get(0)?);
    }
    Ok(())
}

fn decode_page(
    conn: &Connection,
    positions: &[u64],
    limit: usize,
) -> Result<Vec<Value>, EventStoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT e.id, e.message_type, e.source, e.correlation_id, e.causation_id,
                e.timestamp_ms, e.payload_json, e.metadata_json, p.attributed
         FROM replay_positions p JOIN events e ON e.id=p.id AND e.message_type=p.message_type
         WHERE p.sequence=?",
    )?;
    let mut events = Vec::new();
    let mut budget = PAGE_BYTES;
    for sequence in positions.iter().take(limit) {
        let event = stmt.query_row([sequence], |row| {
            let message = row_to_message(row)?;
            // Older writers could persist a caller's verified_agent claim.
            // A managed process can confirm its name without proving an
            // Agent URI. Keep those two assertions separate on replay.
            let origin: u8 = row.get(8)?;
            let message = if origin == AGENT {
                std::borrow::Cow::Borrowed(&message)
            } else {
                attributed_message(&message, None)
            };
            Ok(json!({
                "sequence":sequence,
                "source_verified":matches!(origin, PROCESS | AGENT),
                "message":message
            }))
        })?;
        let bytes = rmp_serde::to_vec_named(&event)
            .map_err(io::Error::other)?
            .len();
        if bytes > budget {
            if events.is_empty() {
                if bytes > SINGLE_EVENT_BYTES
                    || serde_json::to_vec(&event)?.len() > SINGLE_EVENT_BYTES
                {
                    return Err(io::Error::other("event exceeds replay frame budget").into());
                }
                events.push(event);
            }
            break;
        }
        budget -= bytes;
        events.push(event);
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_store::EventStore;
    use crate::messages::{CorrelationId, EmergentMessage, Timestamp};

    const A: &str = "triage.confident";
    const B: &str = "authorization.granted";

    fn readable(store: &mut SqliteEventStore) -> anyhow::Result<Reader> {
        let topics = [MessageType::new(A)?, MessageType::new(B)?];
        Ok(Reader::open(store, topics.iter())?)
    }

    fn page(reader: &Reader, params: Value) -> anyhow::Result<Value> {
        Ok(reader.page(&serde_json::from_value(params)?)?)
    }

    fn event(topic: &str, timestamp: u64) -> EmergentMessage {
        let mut message = EmergentMessage::new(topic).with_source("decision");
        message.timestamp_ms = Timestamp::from_millis(timestamp);
        message
    }

    #[test]
    fn migration_preserves_legacy_rows_but_never_trusts_claimed_provenance() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("events.db");
        let correlation = CorrelationId::new();
        let first = event(A, 300)
            .with_correlation_id(correlation.clone())
            .with_metadata(json!({"verified_agent":{"uri":"stale"},"trace":4}))
            .with_payload(json!({"text":"kept"}));
        let hidden = event("mail.received", 100).with_correlation_id(correlation.clone());
        let last = event(B, 100)
            .with_correlation_id(correlation.clone())
            .with_causation_id(&first.id);
        let mut store = SqliteEventStore::new(&path)?;
        for msg in [&first, &hidden, &last] {
            store.store(msg)?;
        }
        assert!(!store.replay_indexed);
        let reader = readable(&mut store)?;
        let head = page(&reader, json!({"topics":[A,B]}))?;
        assert_eq!(head["head"], 3);
        assert_eq!(head["events"], json!([]));
        assert_eq!(head["more"], false);
        assert_eq!(head["evicted_through"], 0);
        assert!(
            head["store_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("store_") && id.len() == 32)
        );
        let trace = page(
            &reader,
            json!({"topics":[B,A],"correlation_id":correlation,"limit":1}),
        )?;
        assert_eq!(trace["more"], true);
        assert_eq!(trace["events"][0]["sequence"], 1);
        assert_eq!(trace["events"][0]["source_verified"], false);
        let row = &trace["events"][0]["message"];
        assert_eq!(row["id"], first.id.to_string());
        assert_eq!(row["metadata"], json!({"trace":4}));
        assert_eq!(row["payload"], first.payload);
        let tail = page(
            &reader,
            json!({"topics":[B,A],"correlation_id":correlation,"after":1}),
        )?;
        assert_eq!(tail["more"], false);
        assert_eq!(
            tail["events"],
            json!([{"sequence":3,"source_verified":false,"message":last}])
        );
        let lookup = page(&reader, json!({"topics":[A,B],"id":last.id}))?;
        assert_eq!(lookup, tail);
        assert_eq!(
            page(&reader, json!({"topics":[A,B],"id":hidden.id}))?["events"],
            json!([])
        );
        assert_eq!(
            page(&reader, json!({"topics":[A],"id":last.id}))?["events"],
            json!([])
        );
        assert_eq!(
            page(
                &reader,
                json!({"topics":[A],"correlation_id":CorrelationId::new()})
            )?["events"],
            json!([])
        );
        assert_eq!(store.query_by_type(A)?[0].metadata, first.metadata);
        assert_eq!(store.count()?, 3);
        // Direct imports and older writers on an upgraded store cannot mint
        // an attribution either, even though they run after the migration.
        store.store(&event(A, 400).with_metadata(json!({"verified_agent":{"uri":"stale"}})))?;
        let new = page(&reader, json!({"topics":[A],"after":3}))?;
        assert!(new["events"][0]["message"].get("metadata").is_none());
        Ok(())
    }

    #[test]
    fn commit_order_survives_replacement_pruning_restart_and_vacuum() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("events.db");
        let mut store = SqliteEventStore::new(&path)?;
        let reader = readable(&mut store)?;
        let initial = page(&reader, json!({"topics":[A,B]}))?;
        assert_eq!(initial["head"], 0);
        let a = event(A, 400);
        let b = event(B, 100);
        store.store(&a)?;
        store.store(&b)?;
        store.store(&a)?;
        let mixed = page(&reader, json!({"topics":[A,B],"after":0}))?;
        assert_eq!(mixed["evicted_through"], 1);
        assert_eq!(
            mixed["events"],
            json!([{"sequence":2,"source_verified":false,"message":b},{"sequence":3,"source_verified":false,"message":a}])
        );
        assert_eq!(page(&reader, json!({"topics":[B]}))?["evicted_through"], 0);
        assert_eq!(store.delete_before(200)?, 1);
        assert_eq!(page(&reader, json!({"topics":[A]}))?["evicted_through"], 1);
        assert_eq!(
            page(&reader, json!({"topics":[A,B]}))?["evicted_through"],
            2
        );
        // Existing trigger accounting and replacement must compose with replay.
        let accounting = store.prune_batch(None, Some(100000))?;
        store.store(&a)?;
        assert_eq!(
            store.prune_batch(None, Some(100000))?.retained_bytes,
            accounting.retained_bytes
        );
        assert_eq!(store.prune_batch(None, Some(1))?.deleted, 1);
        assert_eq!(store.count()?, 0);
        drop(reader);
        drop(store);
        let db = Connection::open(&path)?;
        db.execute_batch("VACUUM; BEGIN IMMEDIATE")?;
        let mut store = SqliteEventStore::new(&path)?;
        let reader = readable(&mut store)?;
        // A pending insert and its trigger-assigned sequence are visible to
        // neither the reader nor its checkpoint until they commit together.
        db.execute("INSERT INTO events(id, message_type, source, timestamp_ms, payload_json) VALUES (?, ?, 'decision', 3, 'null')",
            params![crate::messages::MessageId::new().to_string(), A])?;
        let empty = page(&reader, json!({"topics":[A,B],"after":2}))?;
        assert_eq!(empty["head"], 4);
        assert_eq!(empty["store_id"], initial["store_id"]);
        assert_eq!(empty["evicted_through"], 4);
        assert_eq!(empty["events"], json!([]));
        db.execute_batch("ROLLBACK")?;
        let later = event(A, 1);
        store.store(&later)?;
        let resumed = page(&reader, json!({"topics":[A],"after":4}))?;
        assert_eq!(resumed["head"], 5);
        assert_eq!(
            resumed["events"],
            json!([{"sequence":5,"source_verified":false,"message":later}])
        );
        let mut replacement = SqliteEventStore::new(dir.path().join("new.db"))?;
        let new = page(&readable(&mut replacement)?, json!({"topics":[A]}))?;
        assert_ne!(new["store_id"], initial["store_id"]);
        Ok(())
    }

    #[test]
    fn a_byte_limited_page_stops_before_the_next_event_without_skipping_it() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = SqliteEventStore::new(dir.path().join("events.db"))?;
        let reader = readable(&mut store)?;
        for i in 1..=3 {
            store.store(&event(A, i).with_payload("x".repeat(PAGE_BYTES / 3)))?;
        }
        let first = page(&reader, json!({"topics":[A],"after":0}))?;
        assert_eq!(first["events"].as_array().map(Vec::len), Some(2));
        assert_eq!(first["more"], true);
        let last = page(&reader, json!({"topics":[A],"after":2}))?;
        assert_eq!(last["events"][0]["sequence"], 3);
        assert_eq!(last["more"], false);
        store.store(&event(A, 4).with_payload("x".repeat(PAGE_BYTES)))?;
        store.store(&event(A, 5))?;
        let large = page(&reader, json!({"topics":[A],"after":3}))?;
        assert_eq!(large["more"], true);
        assert_eq!(large["events"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            large["events"][0]["message"]["payload"]
                .as_str()
                .map(str::len),
            Some(PAGE_BYTES)
        );
        assert_eq!(
            page(&reader, json!({"topics":[A],"after":4}))?["events"][0]["sequence"],
            5
        );
        store.store(&event(A, 6).with_payload("x".repeat(SINGLE_EVENT_BYTES)))?;
        assert!(page(&reader, json!({"topics":[A],"after":5})).is_err());
        Ok(())
    }
}
