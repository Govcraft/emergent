//! Micro-benchmarks for the work the engine does once per published message.
//!
//! ```bash
//! cargo bench -p emergent-engine --bench hot_path
//! cargo bench -p emergent-engine --bench hot_path -- event_store
//! ```
//!
//! Each group isolates one step of the broker's path, so a change to that step
//! can be measured without a running engine: the SQLite insert, the JSON log
//! append, the wire and push encodings, and the declaration check. They give
//! mean cost per call. Tail latency and end-to-end throughput need the engine
//! itself under load; these do not show a checkpoint stall or a scheduler
//! hand-off.

use std::hint::black_box;
use std::sync::Arc;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use emergent_engine::declarations::{DeclarationTable, Declarations, EnforcementMode, Operation};
use emergent_engine::event_store::{EventStore, JsonEventLog, SqliteEventStore};
use emergent_engine::{EmergentMessage, PrimitiveKind};
use serde_json::json;

/// Payload sizes in bytes: a sensor reading and a small document.
const PAYLOADS: [usize; 2] = [64, 4096];

/// A benchmark has nothing to recover to, so a failed setup ends it.
fn must<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("benchmark setup failed: {error:?}"),
    }
}

/// A fresh message each call: the store takes a different path for an ID it
/// has seen before.
fn message(payload_bytes: usize) -> EmergentMessage {
    EmergentMessage::new("sensor.reading")
        .with_source("sensor")
        .with_payload(json!({
            "seq": 42,
            "unit": "celsius",
            "body": "x".repeat(payload_bytes),
        }))
}

fn event_store(c: &mut Criterion) {
    let mut group = c.benchmark_group("event_store");
    group.throughput(Throughput::Elements(1));

    for bytes in PAYLOADS {
        // No file and no log: what the insert costs SQLite itself.
        let memory = must(SqliteEventStore::in_memory());
        group.bench_with_input(
            BenchmarkId::new("sqlite_insert_in_memory", bytes),
            &bytes,
            |b, &bytes| {
                b.iter_batched(
                    || message(bytes),
                    |m| must(memory.store(black_box(&m))),
                    BatchSize::SmallInput,
                );
            },
        );

        // The engine's arrangement: WAL on disk, checkpoints run by somebody
        // other than the writer.
        let dir = must(tempfile::tempdir());
        let disk = Arc::new(must(SqliteEventStore::new(dir.path().join("events.db"))));
        // `true` asks for a checkpoint, `false` ends the thread. It holds the
        // store, so it cannot wait for the store's hook to hang up.
        let (due, requests) = std::sync::mpsc::channel::<bool>();
        let stop = due.clone();
        disk.on_checkpoint_due(move || {
            let _ = due.send(true);
        });
        let background = Arc::clone(&disk);
        let checkpointer = std::thread::spawn(move || {
            while requests.recv() == Ok(true) {
                let _ = background.checkpoint();
            }
        });
        group.bench_with_input(
            BenchmarkId::new("sqlite_insert_wal", bytes),
            &bytes,
            |b, &bytes| {
                b.iter_batched(
                    || message(bytes),
                    |m| must(disk.store(black_box(&m))),
                    BatchSize::SmallInput,
                );
            },
        );
        let _ = stop.send(false);
        let _ = checkpointer.join();

        let dir = must(tempfile::tempdir());
        let log = must(JsonEventLog::new(dir.path()));
        group.bench_with_input(
            BenchmarkId::new("json_log_append", bytes),
            &bytes,
            |b, &bytes| {
                b.iter_batched(
                    || message(bytes),
                    |m| must(log.store(black_box(&m))),
                    BatchSize::SmallInput,
                );
            },
        );
    }
    group.finish();
}

fn codec(c: &mut Criterion) {
    let mut group = c.benchmark_group("codec");
    group.throughput(Throughput::Elements(1));

    for bytes in PAYLOADS {
        let m = message(bytes);
        let wire = must(rmp_serde::to_vec_named(&m));
        let push = must(serde_json::to_value(&m));

        // A publish arrives as MessagePack and leaves as MessagePack.
        group.bench_with_input(BenchmarkId::new("msgpack_encode", bytes), &m, |b, m| {
            b.iter(|| must(rmp_serde::to_vec_named(black_box(m))));
        });
        group.bench_with_input(
            BenchmarkId::new("msgpack_decode", bytes),
            &wire,
            |b, wire| {
                b.iter(|| must(rmp_serde::from_slice::<EmergentMessage>(black_box(wire))));
            },
        );
        // In between, the broker builds the push notification's JSON tree and
        // the SDK's bridge reads the message back out of it.
        group.bench_with_input(BenchmarkId::new("to_push_payload", bytes), &m, |b, m| {
            b.iter(|| must(serde_json::to_value(black_box(m))));
        });
        group.bench_with_input(
            BenchmarkId::new("from_push_payload", bytes),
            &push,
            |b, push| {
                b.iter_batched(
                    || push.clone(),
                    |push| must(serde_json::from_value::<EmergentMessage>(black_box(push))),
                    BatchSize::SmallInput,
                );
            },
        );
    }
    group.finish();
}

fn declarations(c: &mut Criterion) {
    let mut group = c.benchmark_group("declarations");
    group.throughput(Throughput::Elements(1));

    let primitives = |count: usize| {
        (0..count).map(|i| {
            (
                format!("handler-{i}"),
                Declarations::new(
                    PrimitiveKind::Handler,
                    &[format!("stage{i}.out"), format!("stage{i}.audit.*")],
                    &[format!("stage{i}.in")],
                ),
            )
        })
    };
    let strict = DeclarationTable::new(EnforcementMode::Strict, primitives(64));
    let off = DeclarationTable::new(EnforcementMode::Off, primitives(64));

    group.bench_function("off", |b| {
        b.iter(|| {
            off.check(
                black_box(Some("handler-40")),
                Operation::Publish,
                black_box("stage40.out"),
            )
        });
    });
    group.bench_function("strict_exact_topic", |b| {
        b.iter(|| {
            strict.check(
                black_box(Some("handler-40")),
                Operation::Publish,
                black_box("stage40.out"),
            )
        });
    });
    group.bench_function("strict_wildcard_topic", |b| {
        b.iter(|| {
            strict.check(
                black_box(Some("handler-40")),
                Operation::Publish,
                black_box("stage40.audit.login"),
            )
        });
    });
    group.bench_function("strict_undeclared_topic", |b| {
        b.iter(|| {
            strict.check(
                black_box(Some("handler-40")),
                Operation::Publish,
                black_box("stage41.out"),
            )
        });
    });
    group.finish();
}

criterion_group!(benches, event_store, codec, declarations);
criterion_main!(benches);
