# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Build & Development Commands

```bash
# Build all workspace members
cargo build --release

# Check code (faster than build)
cargo check

# Run tests
cargo nextest run

# Run clippy lints
cargo clippy --all-targets

# Micro-benchmarks for the broker's per-message steps (criterion)
cargo bench -p emergent-engine --bench hot_path

# End-to-end load against a running engine: throughput, latency percentiles,
# engine CPU per message. The file's header has the config it needs
cargo run --release -p emergent-engine --example loadgen -- --socket /tmp/bench.sock --messages 20000

# Run the engine with example config
./target/release/emergent --config ./config/emergent.toml

# Run a single example primitive (for testing)
cargo run --release -p timer -- --interval 5000
cargo run --release -p filter -- --filter-every 5
cargo run --release -p console
cargo run --release -p log -- --output ./timer_events.log
cargo run --release -p exec

# Scaffold a new primitive (interactive or scripted)
emergent scaffold
emergent scaffold -t handler -n my_filter -l rust -S timer.tick -p timer.filtered

# Initialize a new config file
emergent init

# Check a config with the startup checks, without starting anything
emergent validate --config ./config/emergent.toml [--json] [--skip-path-check]

# Marketplace commands
emergent marketplace list
emergent marketplace install http-source
```

## Architecture Overview

Emergent is an **event-driven workflow engine** built on **acton-reactive** (a Rust actor framework). It implements a publish-subscribe pattern using three primitive types that communicate via Unix IPC sockets.

### Core Components

```
┌──────────────────────────────────────────────────────────────────────┐
│                        Emergent Engine                               │
│  ┌─────────────┐  ┌─────────────┐  ┌───────────────┐  ┌──────────┐  │
│  │  Process    │  │    IPC      │  │  Event Store  │  │ HTTP API │  │
│  │  Manager    │  │   Server    │  │ (JSON+SQLite) │  │ (Axum)   │  │
│  └─────────────┘  └─────────────┘  └───────────────┘  └──────────┘  │
└──────────────────────────────────────────────────────────────────────┘
        │                 │                                   │
        ▼                 ▼                                   ▼
   ┌─────────┐      ┌───────────┐      ┌────────┐     /api/topology
   │ Sources │      │ Handlers  │      │ Sinks  │
   └─────────┘      └───────────┘      └────────┘
```

### Startup & Shutdown Order

- **Startup**: Sinks → Handlers → Sources (consumers ready before producers)
- **Shutdown**: Sources (SIGTERM) → Handlers (`system.shutdown` broadcast) → Sinks (`system.shutdown` broadcast)

From 0.14.0 startup waits for each tier before starting the next: it
holds until every primitive in the tier that declares `subscribes` has reached
the engine over IPC, bounded by `[engine].startup_ready_timeout_ms` (default
5000). At the deadline the engine logs a WARN naming the primitives it never
heard from and carries on; a primitive that exits or fails during the wait
releases its tier; one with no `subscribes` is never waited on, so the source
tier does not wait. The decision is a pure function in
`emergent-engine/src/readiness.rs`. The signal is a subscribe the engine's IPC
policy authorized, reported through `PolicyObserver::on_subscribed`; the
connection is attributed to a primitive by walking the peer's pid up its process
ancestry to a live child of the engine, so a primitive connecting from a
grandchild process (`uv run`, `sh -c`) is named and releases its tier in
milliseconds instead of costing the deadline. On 0.10.10 and earlier the
engine slept a fixed 50 ms per primitive and started the next tier regardless,
so a slow-starting subscriber missed the first events (Govcraft/emergent#66).

### The Three Primitives

| Primitive | Capabilities | Purpose |
|-----------|-------------|---------|
| **Source** | Publish only | Ingress - emit events into the system |
| **Handler** | Subscribe + Publish | Transform - process and re-emit events |
| **Sink** | Subscribe only | Egress - consume events (logs, console, HTTP) |

### Workspace Structure

- **emergent-engine** (`emergent-engine/`): Core runtime, process manager, message broker, event store, scaffold, marketplace
- **emergent-client** (`sdks/rust/`): Rust SDK for building Sources, Handlers, and Sinks
- **sdks/ts**: TypeScript/Deno SDK
- **sdks/py**: Python SDK (uses `uv` for package management)
- **sdks/go**: Go SDK
- **sdks/csharp**: Govcraft.Emergent on .NET 10. `dotnet test sdks/csharp -c Release` tests the SDK. After building the debug engine, `python3 sdks/csharp/integration/check.py --aot` tests the NuGet package, scaffold and native example.
- **examples/sources/**: timer (Rust), timer-go (Go), webhook (Python), topology-api (TypeScript)
- **examples/handlers/**: filter (Rust), filter-go (Go), exec (Rust)
- **examples/sinks/**: console (Rust), console-go (Go), log (Rust), console_color (TypeScript), webhook_console (Python), topology-viewer (TypeScript)
- **config/examples/**, **config/advanced-examples/**: runnable topologies built from marketplace primitives
- **skills/emergent/**: the agent skill that teaches coding agents to build on Emergent (see Agent Skill below)
- **docs/**: user guides and `docs/releases/<version>.md`

### Engine Modules

- `config.rs` — TOML config loading, path expansion, validation (each rule reports a located `ConfigIssue`)
- `preflight.rs` — the one call startup and `emergent validate` both make before anything is spawned: config issues, connection capacity, warnings, and the `validate --json` report
- `logging.rs` — pure decision for where engine logs go (file, `--verbose`, `--log-stdout` / `EMERGENT_LOG_STDOUT`)
- `runtime.rs`: `EngineRuntime`, the Acton scheduler (two workers) plus the one-thread Tokio reactor it borrows for axum, reqwest, child processes and signals
- `process_manager.rs`: registers each primitive actor with the topology actor, whose `TopologyView` is published on a watch channel so startup tiers, admission and the HTTP API read it without a round trip
- `primitive_actor.rs` — Per-primitive actor (spawns child process, monitors, broadcasts system events, owns the primitive's live state)
- `lifecycle.rs`: pure state machine mapping a lifecycle event to a primitive's next state, pid and error
- `supervision.rs`: pure decisions for the per-primitive restart policy (`restart`, backoff, retry window)
- `readiness.rs` — pure decision for "is this startup tier ready, and who is still missing", plus the policy observer that feeds it
- `declarations.rs` — pure decisions for declaration enforcement: modes, verdicts, the per-primitive topic table
- `declarations/rejection.rs`: the strict refusal report on `system.error.<name>` and the redacted `system.attempt.<name>` record
- `api_host.rs`: pure decisions for which host the HTTP API answers to, plus the one axum middleware that applies them
- `ipc_policy.rs`: the `IpcSecurityPolicy` that holds each connection to those decisions
- `ipc_identity.rs`: `ConnectionIdentity`, the process-ancestry resolver admission asks who a peer is, and the registry that revokes a dead primitive's connections
- `agent_identity.rs`, `agent_identity/`: Agent URI verification bound to the admitted IPC connection (`[agent_identity]`)
- `replay.rs`: private, opt-in event history for the managed readers named in `[engine].replay_readers`
- `durable.rs`: durable subscriptions: pure decisions for retry, dead letters and which topics can be held, plus the broker's delivery state. The SQL is in `event_store/sqlite/durable.rs`
- `retention.rs`, `retention/`: bounded SQLite and JSONL maintenance by age and size
- `topology.rs`: topology response types and the pure mapping from process-manager state
- `event_store/` — JSON append-only logs + SQLite structured storage. `event_store/sqlite/checkpoint.rs` holds the pure decision for when the write-ahead log is checkpointed and by whom
- `scaffold/` generates Rust, Python, TypeScript and C# primitives from `emergent-engine/templates/`.
- `update.rs`: the `emergent update` self-update command
- `marketplace/` — Registry client for discovering and installing community primitives
- `init/` — Interactive `emergent init` to create emergent.toml

### Key Abstractions

**EmergentMessage** (`sdks/rust/src/message.rs`) - The universal message envelope:
```rust
pub struct EmergentMessage {
    pub id: MessageId,                    // TypeID: msg_<UUIDv7>
    pub message_type: MessageType,        // e.g., "timer.tick"
    pub source: PrimitiveName,            // primitive name
    pub correlation_id: Option<CorrelationId>,
    pub causation_id: Option<CausationId>,  // enables event tracing
    pub timestamp_ms: Timestamp,          // Unix ms
    pub payload: serde_json::Value,
    pub metadata: Option<serde_json::Value>,
}
```
Types are in `sdks/rust/src/types/` — `MessageId`, `MessageType`, `PrimitiveName`, `CorrelationId`, `CausationId`, `Timestamp`.

**System Events** — Engine broadcasts lifecycle events:
- `system.started.<name>` - primitive started successfully
- `system.stopped.<name>` - primitive stopped gracefully
- `system.error.<name>` - primitive failed, with `kind` `source`, `handler` or `sink`. From 0.18.0 the same topic carries strict declaration refusals with `kind: "rejection"` and a different payload (`primitive`, `operation`, `message_type`, `reason`, `mode` and three `rejected_*` IDs), so a subscriber must branch on `kind`
- `system.restarted.<name>` - the restart policy respawned the primitive (from 0.14.0)
- `system.attempt.<name>` - redacted record of a refused publish, stored but never delivered to subscribers (from 0.18.0). The `system.attempt.*` prefix is reserved: a publish to it is refused in every enforcement mode
- `system.dead.<name>` - a durable primitive used up its deliveries of an event (from 0.19.0)
- `system.shutdown.requested` - engine received a shutdown signal; reaches user code before the drain starts
- `system.shutdown` - signals primitives to gracefully stop; the SDKs consume it
- `system.request.subscriptions` / `system.response.subscriptions` - SDK subscription discovery
- `system.request.topology` / `system.response.topology` - topology queries via pub/sub

### Subscription Matching

A subscription is an exact message type or a prefix ending in a single trailing
`*` (`system.error.*`, or `*` for everything). Matching lives in acton's
`subscribe_patterns` API, not in an engine-side table, because the engine
already forwards each message under its Emergent `message_type` string.
Mid-string wildcards such as `system.*.error` are rejected by config validation
and by the SDKs. Overlapping topics deliver one copy per message. Engine
0.10.10 and earlier accepted wildcard subscriptions and never delivered them.

### IPC Protocol

- Wire format: MessagePack, always. `[engine].wire_format` is accepted so older configs keep loading but selects nothing; from 0.14.0 setting it warns at startup
- Transport: Unix domain sockets
- Messages registered with `#[acton_message(ipc)]` macro from acton-reactive
- Environment variables set by engine: `EMERGENT_SOCKET`, `EMERGENT_NAME`, `EMERGENT_API_PORT`, `EMERGENT_PUBLISHES` (comma-separated), `EMERGENT_SUBSCRIBES` (comma-separated), `EMERGENT_UNWRAP_STDOUT=true` when the primitive sets `unwrap_stdout`, and `EMERGENT_DURABLE=true` when it sets `durable`. The engine never sets `EMERGENT_LOG`
- A Deno primitive needs `--allow-env --allow-read --allow-write --allow-net=unix`: Deno gates a Unix socket connect on read and write access to its path, so without both it fails at connect with `NotCapable`

### HTTP API

- Axum-based server on configurable port (default: 8891, set `api_port = 0` to disable)
- From 0.14.0 it answers only to host names that are its own: an IP literal, `localhost`, or a name in `[engine].api_allowed_hosts`; anything else gets `421 Misdirected Request`
- `GET /api/topology` — returns all primitives with state, publishes, subscribes, PID

### Configuration

TOML-based configuration in `config/emergent.toml`:

- `[engine]` — `name`, `socket_path` ("auto" for XDG default), `api_port`, `api_allowed_hosts`, `max_connections`
- `[engine]` also: `enforce_declarations`, `authenticate_connections`, `startup_ready_timeout_ms`, `shutdown_drain_ms`, `shutdown_grace_ms`, `requests_per_second`, `burst_size`, `replay_readers`
- `[agent_identity]` — optional; `audience`, `trusted_roots`, `revoked_tokens`, `revoked_keys`, and `primitives.<name>` / `external.<name>` bindings. Needs `enforce_declarations = "strict"` and at least one binding
- `[event_store]` — `json_log_dir`, `sqlite_path`, `retention_days`, `retention`, `max_size`, `prune_interval`, `json_log`, `json_log_max_size` (paths support "auto" for XDG data dir)
- `[[sources]]` — `name`, `path`, `args`, `enabled`, `publishes`, `env`
- `[[handlers]]` — `name`, `path`, `args`, `enabled`, `subscribes`, `publishes`, `env`, `unwrap_stdout`
- `[[sinks]]` — `name`, `path`, `args`, `enabled`, `subscribes`, `env`, `unwrap_stdout` (a sink has no `publishes`)
- `[[handlers]]` and `[[sinks]]` also take `durable`, `durable_ack_timeout_ms`, `durable_max_deliveries`, `durable_retry_backoff_ms`
- Every primitive table also takes the restart keys: `restart` (`"never"` default, `"on-failure"`, `"always"`), `restart_backoff_ms`, `restart_max_backoff_ms`, `restart_max_retries`, `restart_window_ms`

Path resolution: tilde expansion (`~/bin/app`), bare command lookup via PATH (`path = "uv"`), and "auto" XDG paths.

Unknown keys: from 0.14.0 every config table denies unknown fields, so a typo is a load error that names the key and its table. On 0.10.10 and earlier it was ignored.

Declaration enforcement: `[engine].enforce_declarations` is `"off"`, `"warn"` or `"strict"`, default `"off"`. From 0.14.0 it decides whether a primitive's `publishes` list binds it. `"warn"` logs a publish outside the declarations at WARN with the primitive, operation and message type; `"strict"` also refuses it, so the message is neither stored nor forwarded, the client gets an `ACCESS_DENIED` error carrying the engine's sentence, and the engine emits `system.error.<name>` with the reason. Matching is the same exact-or-trailing-wildcard rule as subscriptions. Protocol topics are always allowed on the operation they belong to: publishing `system.request.subscriptions` and `system.request.topology`, subscribing to `system.response.subscriptions`, `system.response.topology` and `system.shutdown`, all of which the SDKs do for you before your code runs. The engine's own `system.*` events arrive as `IpcSystemEvent` and never pass the check. On 0.10.10 and earlier the lists were advisory and nothing was checked. From 0.18.0 a strict refusal is traceable: the `system.error.<name>` report has `kind: "rejection"`, and for a refused publish it inherits the submitted correlation ID and its `causation_id` points at a redacted `system.attempt.<name>` row that is stored but never delivered; `system.attempt.*` is reserved and a publish to it is refused in every mode, `"off"` included (`emergent-engine/src/declarations/rejection.rs`). Enforcement runs in an `IpcSecurityPolicy` (in acton-reactive since 9.4.0) in `emergent-engine/src/ipc_policy.rs`. The policy is installed in every mode, `"off"` included, because startup readiness and connection revocation observe admissions and subscribes through it (`policy_is_needed(mode, true)` in `main.rs`); `"off"` only means no declaration is checked; the decisions are pure functions in `emergent-engine/src/declarations.rs` and the lookup table is built once from config. The name a check is made under is the engine's own answer, not the client's: `emergent-engine/src/ipc_identity.rs` resolves a connection at admission by walking the peer's pid up its process ancestry (bounded at 16 generations, `/proc` on Linux and `proc_pidinfo` on macOS) to a live child of the engine, so a primitive behind `uv run` or `sh -c` is named by the child the engine spawned. A publish whose `source` names a different primitive than its connection is itself a violation; a connection the engine cannot tie to a primitive gets the protocol topics and nothing else, in either mode, and cannot borrow a configured name; subscriptions are checked because the name comes from the connection rather than the frame. A pid is a primitive only while the engine holds that child as live, which is what makes pid reuse safe. When a child exits, every connection admitted under its name is revoked through `IpcListenerHandle::revoke_connection`, which matters for a forking wrapper whose descendant outlives it. `[engine].authenticate_connections` (`"off"`, `"warn"`, `"strict"`, default `"off"`) governs only what happens to a peer the engine did not spawn: `strict` admits a same-uid peer, because the CLI, the topology viewer and a hand-run primitive are indistinguishable from an impostor at admission, and refuses a different uid, which the `0660` socket otherwise lets in. When process ancestry is unavailable at startup, an unnamed publisher falls back to the claimed `source` unless agent identity is enabled.

HTTP API host guard: the API has no authentication and binding `127.0.0.1` does not keep a browser out, because a page can re-resolve its own name to `127.0.0.1` and the browser then treats the API as that page's own origin. Up to engine 0.10.10 `curl -H 'Host: attacker.example' http://127.0.0.1:8891/api/topology` returned every primitive's name, kind, state, pid and topics. From 0.14.0 the API answers only when every host the request names is an IP literal, `localhost`, or a name in `[engine].api_allowed_hosts`, and returns `421 Misdirected Request` with a body naming that key otherwise. The port is never compared, so a port forward or a container opened as `localhost` is unaffected. Every `Host` header is checked rather than the first, and the request URI's authority as well, because hyper keeps a duplicate `Host` and an absolute-form request line intact, and `axum::serve` speaks HTTP/2 over cleartext where there is no `Host` header at all. A request naming no host is refused. The decisions are pure functions in `emergent-engine/src/api_host.rs`, whose table mirrors `primitives/sse-sink/host_test.ts` in emergent-primitives row for row so the two implementations cannot drift; `api_allowed_hosts` entries are validated at load, since a value with a scheme, port, path or `*` would be listed and never match.

Connection lifetime: `preflight::ipc_config` loads acton's config, then
`apply_engine_ipc_overrides` forces `timeouts.read = 0` because publish-only
sources may remain quiet indefinitely.
Keep acton-reactive's independent `timeouts.admission` and
`timeouts.subscription_read` unchanged; never disable admission to fix idle
source disconnects. Operators configure those in `$XDG_CONFIG_HOME/acton/ipc.toml`
using `[timeouts] admission_timeout_ms` (default 60000) and
`subscription_read_timeout_ms`. The engine owns the unsubscribed idle lifetime.

Connection limit: every enabled primitive holds one IPC connection for the life of its process. The ceiling comes from acton-reactive, resolved from `$XDG_CONFIG_HOME/acton/ipc.toml` (`[limits] max_connections`) or its own default; `[engine].max_connections` overrides both, and leaving the key out keeps whatever acton resolved. From 0.14.0 the engine refuses to start when that limit cannot cover every enabled primitive plus `RESERVED_IPC_CONNECTIONS` (4: one for a restart overlap, three for CLI and topology-viewer queries), with an error naming both numbers. On 0.10.10 and earlier there was no check, so an oversized topology started with some primitives silently dropped at the accept semaphore while `/api/topology` still reported them running. The decision lives in `emergent-engine/src/config.rs` as `check_connection_capacity`, a pure function.

Pre-flight: startup and `emergent validate` run the same checks through `emergent_engine::preflight::preflight`, after `EmergentConfig::read` (parse and resolve, no validation). Startup refuses on the first error before creating the socket, the log file or the event store; `validate` reports every error, with a stable `code` and a config `path` such as `sinks[0].publishes`, and exits 1. `--skip-path-check` drops only the primitive-path check. A new pre-spawn rule belongs in `EmergentConfig::issues` or `preflight`, never in `main.rs`, so the two cannot drift.

Logging: the engine logs to `~/.local/share/emergent/<name>/emergent.log` by default, to the terminal with `--verbose`, and to stdout without ANSI codes (unless stdout is a TTY) with `--log-stdout` or `EMERGENT_LOG_STDOUT=1`, for containers. The decision is `emergent_engine::logging::log_destination`.

Event store: the SQLite database opens in WAL mode with `synchronous = NORMAL`, so an external reader never blocks an insert. `NORMAL` can lose the last commits on power loss, not on an engine crash; the JSON log is not fsynced per event either. The store checkpoints the log itself instead of leaving it to SQLite's automatic checkpoint, which ran inside the broker's commit and made about one publish in 170 wait for two fsyncs. At 1000 log pages the store asks the `wal_checkpointer` actor for a passive checkpoint from a second connection on the blocking pool; the writer checkpoints for itself only at 4000 pages, which keeps the `-wal` file to about 20 MiB when publishes never pause long enough for a background pass to copy the whole log. The file keeps its longest length until the shutdown flush; `journal_size_limit` was measured and rejected because its truncate runs inside the commit. A store with no listener registered (`SqliteEventStore::on_checkpoint_due`) keeps SQLite's behaviour.

Marketplace: from 0.14.0 the registry is two files fetched over HTTPS,
`index.toml` and `manifests.toml`, published as assets of the emergent-primitives
release. `[marketplace].registry_url` (in `$XDG_CONFIG_HOME/emergent/marketplace.toml`)
is a base URL: one ending in `/releases` resolves to `latest/download/<file>` and
`download/v<version>/<file>`, which are redirects rather than API calls, so there
is no token and no rate limit; any other base is treated as a static host serving
`<file>` and `v<version>/<file>`. Both assets are cached under
`$XDG_CACHE_HOME/emergent/registry/<release>/`, a pinned release is read straight
from that cache, and an unreachable network falls back to it with a note. A `404`
is an answer, not an outage, and reports the URL it fetched. git is no longer
required. Engine 0.10.10 and earlier cloned `emergent-registry` instead and
installed a pinned version using the current manifest's filenames. URL
construction, checksum parsing and cache freshness live in
`emergent-engine/src/marketplace/registry.rs` as pure functions.

Retention: from 0.14.0 `retention_days` is enforced by a prune at startup and once a day, over both the SQLite store and the rotated `events-YYYY-MM-DD.jsonl` logs. `0` disables pruning. From 0.17.0 `[event_store]` also takes `retention` (a duration such as `"15m"`, instead of `retention_days`), `max_size` (a target for live SQLite event bytes), `prune_interval`, `json_log = false` to skip the JSONL copy, and `json_log_max_size`; the `event_retention` table records `evicted_through_ms`, and a query starting at or before that marker has incomplete history. The decisions live in `emergent-engine/src/retention.rs` and `retention/` as pure functions.

Event replay: from 0.17.0 a handler or sink named in `[engine].replay_readers` can read retained history with an Acton IPC request of type `EventReplay` addressed to `message_broker`. A grant covers the reader's exact application subscriptions; a wildcard or `system.*` subscription invalidates it at load. The reply goes to that connection only and never enters pub/sub, the event store or the HTTP API. `emergent-engine/src/replay.rs` authorizes the whole query before reading. No SDK wraps the request; the marketplace `mcp-server` is the usual reader. Guide: `docs/event-replay.md`.

Durable subscriptions: from 0.19.0 `durable = true` on a handler or sink makes the engine hold each subscribed event until it is acknowledged. The event and one `durable_deliveries` row per durable subscriber are committed in one transaction, and the row holds its own copy of the envelope so retention cannot remove an owed event. The primitive pulls: an IPC request of type `DeliveryRequest` to `message_broker` carries settlements and asks for more, and the engine pushes `DeliveriesReady.<name>` when something is due (not a valid Emergent message type on purpose, so a `*` subscriber never sees it). A delivery ID is `<sequence>.<attempt>`, which fences a late worker. A crash is noticed by the closed or revoked connection, a hang by `durable_ack_timeout_ms`. An orderly engine stop releases what is out without counting an attempt. The policy refuses a live subscribe by a durable primitive in every mode, so an SDK without support fails at startup instead of leaving events to pile up. Only the Rust SDK (`sdks/rust/src/durable.rs`) and, among the marketplace primitives, `exec-handler` support it. Its publishes wait out a rate limit rather than cost the event an attempt. End-to-end tests with killed workers and engines: `emergent-engine/tests/durable.rs`. Guide: `docs/durable-subscriptions.md`.

Agent identity: from 0.17.0 `[agent_identity]` binds a verified Agent URI to a managed primitive or an external client, which proves key possession on each socket through the SDKs' `authenticate_agent`. `metadata.verified_agent` is reserved: the engine strips any client-supplied value and writes it only for a verified connection. Guide: `docs/agent-identity.md`.

Restart policy: from 0.14.0 `restart = "on-failure"` respawns on any exit other than code 0, code 143 or SIGTERM, `"always"` on any exit, with doubling backoff inside a sliding retry window; exhaustion emits `system.error.<name>` with `"Restarts exhausted: N attempts within W ms"`. The decisions are pure functions in `emergent-engine/src/supervision.rs`.

## Release Process

Two repos are released, in this order: the SDKs, then emergent-primitives, then the engine. The primitives build against the published Rust SDK, and the engine's marketplace reads its catalog from the primitives release, so each step needs the one before it.

### Step 0: The docs gate, before any tag

A release is not ready until the docs describe what it ships. Green CI and closed issues do not cover this, and 0.14.0 was tagged without it. Before the first tag, on the branches being tagged:

1. Name the headline features of the release, in one line each. Anything a user would upgrade for counts, including a new marketplace primitive.
2. Cover each feature in `docs/releases/<version>.md` and in a task guide under `docs/`.
   Link the guide from `docs/README.md` and the relevant getting-started or examples section.
   For a new primitive, update the catalog in the emergent-primitives README and run a
   topology under `config/examples/` before documenting it.
   Keep the engine `README.md` focused on what Emergent does and who should use it.
   Link to a few workflows that show different uses and walk through one in full.
   Keep version history in the release notes.
3. Run every command and config the new docs show. A docs example that was never run is a guess.
4. Merge each release branch into `main` in both repos so readers can find the shipped guides and examples on the default branch.
5. Put the drafted release notes on the GitHub release. `generate_release_notes` alone produces a changelog link and nothing else.

### Step 1: Release emergent (SDKs, then engine)

```bash
# 1. SDK version: bump the workspace version in Cargo.toml (emergent-client
#    inherits it), sdks/py/pyproject.toml, sdks/ts/deno.json and
#    sdks/ts/package.json. Update <Version> in sdks/csharp/Govcraft.Emergent/Govcraft.Emergent.csproj
#    and CSHARP_SDK_VERSION in emergent-engine/src/scaffold/sdk.rs. Refresh
#    the #:package Govcraft.Emergent@ pins in C# examples, checks and docs
#    and the example download URL in config/examples/csharp/README.md.
#    Two constants repeat it and each has a test that
#    fails when it drifts: `Version` in sdks/go/emergent.go and `__version__`
#    in sdks/py/emergent/__init__.py. Refresh sdks/py/uv.lock with `uv lock`.
# 2. Engine version: bump emergent-engine/Cargo.toml, and its emergent-client
#    dependency version with it. From 0.14.0 the engine and the SDKs share one
#    number; the field stays separate so either can take a patch release alone.
# 3. Update example deps to match (examples/*/Cargo.toml)

cargo fmt --all --check && cargo clippy --workspace --all-targets && cargo nextest run --workspace

# 4. Commit and push
git add -A && git commit -S -m "chore: bump SDKs to A.B.C and engine to X.Y.Z"
git push

# 5. Tag the SDKs. Each tag publishes one SDK (table below). Push the tags one
#    at a time: GitHub creates no push event when more than three tags arrive
#    in one push, so pushing all SDK tags together publishes nothing. If that
#    happens, start each workflow at its tag instead:
#    gh workflow run release.yml --ref main -f sdk_tag=sdks/rust/vA.B.C
for sdk in rust py ts go csharp; do
  git tag -s "sdks/$sdk/vA.B.C" -m "sdks/$sdk/vA.B.C"
  git push origin "sdks/$sdk/vA.B.C"
done

# 6. Release emergent-primitives (Step 2), then tag the engine
git tag -s vX.Y.Z -m "vX.Y.Z" && git push origin vX.Y.Z
```

The `vX.Y.Z` tag triggers the release workflow. It first runs the Rust, Python, TypeScript, Go and C# checks in `ci.yml`. The engine builds for Linux and macOS, the GitHub release, the `emergent-engine` crates.io publish and the AUR update all wait for those checks.

Each SDK publishes from its own tag, not from the engine tag:

| Tag | Workflow | Publishes |
|-----|----------|-----------|
| `sdks/rust/vX.Y.Z` | `release.yml` | `emergent-client` to crates.io |
| `sdks/py/vX.Y.Z` | `workflow-pypi.yml` | Python SDK to PyPI |
| `sdks/ts/vX.Y.Z` | `workflow-jsr.yml` | `@govcraft/emergent` to JSR |
| `sdks/go/vX.Y.Z` | `workflow-go-proxy.yml` | Go module to the Go proxy |
| `sdks/csharp/vX.Y.Z` | `workflow-nuget.yml` | `Govcraft.Emergent` to NuGet |

Configure NuGet trusted publishing for `Govcraft/emergent`, workflow
`workflow-nuget.yml`, environment `nuget`. Limit the policy to pushing
`Govcraft.Emergent` and the environment to tags matching `sdks/csharp/v*`.
Set the environment secret `NUGET_USER` to the individual NuGet profile
name of the policy creator, even when the organization owns the package.
The workflow checks that the tagged commit is on `main` and matches the
package version. Only the publish job requests a short-lived key through OIDC.

Both Rust crates use crates.io trusted publishing. Configure each crate with
GitHub owner `Govcraft`, repository `emergent`, workflow `release.yml` and
environment `crates-io`. Only the publishing jobs request an OIDC token.
For a Rust SDK retry, dispatch `release.yml` on `main` with the existing
`sdk_tag` as above. The workflow checks out that tag and verifies its version.
To retry the engine publication, rerun the failed job on the engine tag.
The Python, TypeScript, Go and C# workflows accept a manual `workflow_dispatch` on their SDK tags.
The engine and SDKs share a release line from 0.14.0. The C# package
can take an independent patch. For a C# patch, update its version and
the pins above, run the scaffold and C# tests, and push only its SDK tag.
The engine went from 0.10.10 straight to 0.14.0. Leave the unrelated
March 2026 `v0.11.0` tag and GitHub release alone.

### Step 2: Release emergent-primitives

```bash
# 1. Bump workspace version in Cargo.toml
# 2. Update emergent-client dependency version in Cargo.toml
# 3. Update the SDK pin in each Deno primitive's deno.json import map
#    (primitives/{sse-sink,topology-viewer,websocket-handler}/deno.json,
#    "@govcraft/emergent": "jsr:@govcraft/emergent@X.Y.Z"). The same file exempts
#    that one package from Deno's 24 hour minimum dependency age, so a fresh SDK
#    release does not block the primitives for a day.

cd /path/to/emergent-primitives
cargo check && cargo clippy --all-targets && cargo nextest run
deno check primitives/topology-viewer/main.ts
deno check primitives/websocket-handler/main.ts
deno check primitives/sse-sink/main.ts

# 4. Commit, push, tag
git add -A && git commit -S -m "chore: bump to X.Y.Z"
git push && git tag -s vX.Y.Z -m "vX.Y.Z" && git push origin vX.Y.Z
```

Tagging triggers the release workflow which builds Rust + Deno binaries for all platforms, rebuilding only the primitives that changed and copying the unchanged archives from the previous release. It also packages the agent skill as `emergent-skill.zip` from the commit pinned in `.github/workflows/skill.yml`; see Agent Skill below for keeping that pin current.

There is no third step. From primitives 0.12.0 each primitive's
`manifest.toml` lives next to its code, the release workflow generates
`index.toml` and `manifests.toml` from the manifests and the tag, and attaches
both to the release. From 0.14.0 the engine fetches those two assets
over HTTPS from `https://github.com/Govcraft/emergent-primitives/releases`, so
nothing has to be retyped in a third repository.

**The emergent-registry repo is archived, not deleted.** Engine 0.10.10 and
earlier have its git URL compiled in and clone it on every marketplace command,
so deleting it would break the marketplace for every engine already installed.
Its README points at the new location.

### Verification

```bash
emergent update                    # pulls latest engine binary
emergent marketplace update        # pulls latest primitive binaries
emergent marketplace list          # verify versions
```

## Agent Skill

`skills/emergent/` (`SKILL.md` plus `references/*.md`) is the skill coding agents load to build on Emergent. Its source lives here; emergent-primitives packages it into every marketplace release. It describes behavior in both repos, so it drifts whenever either changes. Treat it as part of the change:

- A change to a primitive's flags, topics, payloads or startup checks, to a config key, a system event or an SDK API updates the matching reference file in the same piece of work. `references/primitives.md` is hand-written per primitive; `references/configuration.md`, `architecture.md` and `sdk-api.md` cover the engine and SDKs.
- `references/marketplace.md` is generated from the primitives' `manifest.toml` files. Never edit it by hand. From an emergent-primitives checkout run `python3 .github/scripts/skill.py ../emergent/skills/emergent --update`, and without `--update` to check. The check also requires every primitive to have a `## <name> (<Kind>)` section in `primitives.md` and every relative link to resolve.
- emergent-primitives CI and releases read the skill from the commit pinned as `ref:` in its `.github/workflows/skill.yml`. After a skill change merges here, bump that pin to the merge commit, or the next marketplace release ships the old skill.
- Every TOML block in the skill should pass `emergent validate --skip-path-check` and declare every topic its primitive publishes on, so it runs under `enforce_declarations = "strict"`. `publishes` is positional only for `exec-source`, `exec-handler`, `stream-runner`, `http-source`, `jev-handler`, `llm-handler`, `sandbox-handler`, `mcp-handler` and `mcp-source`. The keyed and assessment handlers, `tally-handler` and `threshold-handler` ignore order and exit at startup when a flag topic is not declared; `mcp-server` and `otel-source` require exactly their own topic set.
- Verify a claim against source or by running the binary before writing it. A README, a manifest description and this file can all lag the code.

## Linting Rules

Workspace-level clippy configuration denies `unwrap_used` and `expect_used`. Use proper error handling with `?` operator and Result types.

## Dependencies

- **acton-reactive**: Published crate (version 12.0.1) with features `ipc` and `ipc-messagepack`; provides the actor framework, its own scheduler, IPC, message routing, and lifecycle management
- **acton-tokio** (engine only): puts Tokio's reactor in scope on Acton's workers. From acton-reactive 11 `#[acton_main]` no longer starts Tokio, so the engine builds both runtimes in `emergent-engine/src/runtime.rs`. Spawn engine work with `acton_reactive::runtime::spawn` or an actor's `tracker()`, wait with `acton_reactive::runtime::{time, sync, mpsc}`, and keep `tokio::spawn` for the axum server alone. Engine tests that need the runtime use `#[acton_test]` or `runtime::testing::engine_test`
- **Rust SDK scheduling**: a primitive stays a Tokio program and the SDK starts no thread of its own. Each connection gets a current-thread Acton runtime that a task on the caller's Tokio runtime drives through `Runtime::turn` and `Runtime::on_wake` (`sdks/rust/src/ipc_runtime.rs`), so its `IpcClient`, publish watcher and push bridge run on the primitive's own Tokio workers instead of Acton's process-wide pool of one worker per core. Spawn a connection task with `IpcConnection::spawn`, and keep `tokio::time`, `tokio::net` and `tokio::signal` out of it: a caller already inside an Acton runtime keeps that runtime, which has no Tokio reactor
- Uses Rust 2024 edition
- Release profile optimized for binary size: `opt-level = "z"`, LTO, single codegen unit, panic = abort, stripped
