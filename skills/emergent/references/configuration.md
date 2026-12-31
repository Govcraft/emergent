# Emergent Configuration Reference

Configuration is stored in TOML format, typically `emergent.toml`. The engine
looks for `--config/-c FILE`, then `./emergent.toml`, then
`~/.config/emergent/emergent.toml`. `--socket/-s PATH` overrides `socket_path`,
and `--verbose/-v` logs to the terminal instead of
`~/.local/share/emergent/<engine.name>/emergent.log`. Both paths are the Linux
locations; on macOS they are under
`~/Library/Application Support/ai.govcraft.emergent/`. `--log-stdout`, or
`EMERGENT_LOG_STDOUT=1`, logs to stdout for containers, without colour codes
unless stdout is a terminal.

`emergent validate [--json] [--skip-path-check]` runs every startup check
(schema, names and duplicate names, restart policies, wildcard placement in
`subscribes`, `api_allowed_hosts`, `replay_readers`, `[agent_identity]`,
primitive paths, IPC connection capacity) without starting anything, lists
every problem with a `code` and a `path` such as `sinks[0].publishes`, and exits
1 when the engine would refuse the file. Run it after editing a config and
before restarting. A schema error (unknown key, wrong type) is reported alone,
so fix it and run again. It does not check how a message type is spelled:
`publishes = ["Bad Type"]` validates, so check topic names yourself.

On engine 0.10.10 and earlier unknown keys were ignored without a warning, so a
typo such as `subscribe =` produced a primitive that loaded and received nothing.
From 0.14.0 an unknown key is a load error naming the key and the file. An
`[engine]` or `[event_store]` error also lists the keys the table accepts; a
`[[sources]]`, `[[handlers]]` or `[[sinks]]` error does not, and its line
number is the table header's. On an older engine, check spelling first when a primitive
is silent.

## Complete Example

```toml
# =============================================================================
# Engine Settings
# =============================================================================

[engine]
# Name of this engine instance (used in socket path and logging)
name = "emergent"

# Socket path for IPC connections
# "auto" - XDG-compliant automatic path (recommended)
# "/path/to/socket" - Explicit path
socket_path = "auto"

# HTTP API port (default: 8891, set 0 to disable)
# Serves GET /api/topology on 127.0.0.1: every enabled primitive with its kind, publishes, subscribes
api_port = 8891

# Extra host names the HTTP API answers to, beyond an IP literal and localhost.
# For a reverse proxy that forwards its own name. Anything else gets a 421.
api_allowed_hosts = []

# =============================================================================
# Event Store Settings
# =============================================================================

[event_store]
# Directory for JSON Lines logs (daily by default)
# "auto": uses XDG data directory
json_log_dir = "auto"

# Path to SQLite database for structured event storage
# "auto": uses XDG data directory
sqlite_path = "auto"

# Days of events to keep. 0 keeps everything
retention_days = 30

# =============================================================================
# Sources - Data Ingress (publish only, no subscribe)
# =============================================================================

[[sources]]
name = "ticker"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "date", "--interval", "3000"]
publishes = ["exec.output", "exec.error", "exec.exit"]

[[sources]]
name = "webhook"
path = "~/.local/share/emergent/primitives/bin/http-source"
args = ["--host", "127.0.0.1", "--port", "8080"]   # secret: export HTTP_SOURCE_SECRET before starting the engine
publishes = ["http.request"]

# =============================================================================
# Handlers - Transformation (subscribe + publish)
# =============================================================================

[[handlers]]
name = "transform"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "exec.output", "--publish-as", "data.transformed", "--", "jq", "-c", ". + {transformed: true}"]
subscribes = ["exec.output"]
publishes = ["data.transformed", "transform.failed"]

[[handlers]]
name = "ws"
path = "~/.local/share/emergent/primitives/bin/websocket-handler"
args = ["--prefix", "ws"]
subscribes = ["ws.connect", "ws.send", "ws.disconnect"]
publishes = ["ws.connected", "ws.frame", "ws.closed", "ws.disconnected", "ws.error"]

# =============================================================================
# Sinks - Data Egress (subscribe only, no publish)
# =============================================================================

[[sinks]]
name = "printer"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "data.transformed", "--", "jq", "."]
subscribes = ["data.transformed"]

[[sinks]]
name = "dashboard"
path = "~/.local/share/emergent/primitives/bin/sse-sink"
args = ["--port", "8081"]
subscribes = ["data.transformed"]

[[sinks]]
name = "topology"
path = "~/.local/share/emergent/primitives/bin/topology-viewer"
args = ["--port", "8009"]
subscribes = ["system.started.ticker", "system.stopped.ticker", "system.error.ticker"]
```

## Section Reference

### [engine]

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `name` | String | `"emergent"` | Engine instance name |
| `socket_path` | String | `"auto"` | Unix socket path (`"auto"` for XDG default) |
| `api_port` | Integer | `8891` | HTTP API port (`0` to disable) |
| `api_allowed_hosts` | Array | `[]` | From 0.14.0. Host names the HTTP API answers to, beyond an IP literal and `localhost` |
| `max_connections` | Integer | unset | From 0.14.0. Maximum concurrent IPC connections. Unset keeps what acton-reactive resolves, from the selected `ipc.toml` or its own default. Setting it overrides both |
| `requests_per_second` | Positive integer | unset | Per-connection request refill rate, inherited from Acton (default 100) |
| `burst_size` | Positive integer | unset | Maximum tokens per connection, inherited from Acton (default 50) |
| `shutdown_drain_ms` | Integer | `500` | From 0.14.0. How long a shutdown phase waits for its handlers or sinks to exit on the `system.shutdown` broadcast before SIGTERM. Sources skip it |
| `shutdown_grace_ms` | Integer | `2000` | From 0.14.0. How long a phase waits after SIGTERM before it SIGKILLs whatever is still running |
| `startup_ready_timeout_ms` | Integer | `5000` | From 0.14.0. How long startup waits for a tier's subscribers to reach the engine before starting the next tier. At the deadline the engine warns, naming who is missing, and carries on. `0` skips the wait |
| `enforce_declarations` | String | `"off"` | From 0.14.0. Whether a primitive's `publishes` and `subscribes` lists bind it: `"off"`, `"warn"` or `"strict"` |
| `authenticate_connections` | String | `"off"` | From 0.14.0. What becomes of an IPC connection from a process the engine did not spawn: `"off"` admits it, `"warn"` admits it with a WARN, `"strict"` admits it only if it runs as the same user |
| `replay_readers` | Array of names | `[]` | Requires engine 0.17.0 or later. Each named, enabled handler or sink can read retained events on all its exact application subscriptions. Wildcard and system subscriptions invalidate the grant. |

A primitive's `publishes` and `subscribes` lists were advisory up to engine
0.10.10: the broker stored and forwarded whatever a client sent, and the IPC
listener applied whatever subscription a client asked for. From 0.14.0,
`enforce_declarations` decides whether they bind. `"warn"` logs an operation
outside the declarations at WARN, naming the primitive, the operation and the
message type, and lets it through. `"strict"` refuses it. The submitted
publish stays out of storage and delivery, a subscribe fails as a whole,
and the client gets `ACCESS_DENIED`. For a named primitive the engine
emits `system.error.<name>` with the same reason.

From engine 0.18, filter these reports on `payload.kind == "rejection"`.
For a refused publish the report carries the submitted correlation ID and
points to a redacted `system.attempt.<name>` record in local storage.
Count only the reports when grading a run. The attempt never reaches
subscribers. IPC replay excludes both system topics.

`system.attempt.*` is reserved from 0.18.0. A publish to it is refused with
`ACCESS_DENIED` in every enforcement mode, `"off"` included, and
`emergent validate` does not flag a declaration that names it.

Matching uses the same rule as subscriptions, an exact type or a single trailing
`*`. A subscribe batch is applied all or nothing, so one undeclared topic
refuses the batch and the denial names it.

Protocol topics are always allowed, on the operation they belong to: publishing
`system.request.subscriptions` or `system.request.topology`, and subscribing to
`system.response.subscriptions`, `system.response.topology` or
`system.shutdown`. Every SDK does all five on the primitive's behalf before its
code runs, so enforcing declarations over them would refuse every primitive at
startup. The engine's own `system.*` lifecycle events never go through the
check.

The default is `"off"` because enforcement can stop messages a working topology
depends on. The shipped example configs are clean under `"strict"`, but an
`exec-handler` that lists only its success topic violates on every failure,
because its error topic (default `exec.error`) is not in `publishes`, and an
`exec-source` that lists only its stdout topic violates on every run, because
its exit event is not. Declare every position a primitive publishes on. Run
`"warn"`, fix what it names, then go `"strict"`.

Be precise about the guarantee. The name a check is made under is the engine's
own answer, not the client's. At admission the engine walks the peer's pid up
its process ancestry until it reaches a live child of its own, so a primitive
behind `uv run` or `sh -c` is still named by the child the engine spawned, and
that name holds for the connection's whole life. Three things follow: a publish
whose `source` names a different primitive than its connection is itself a
violation, logged in `"warn"` and refused in `"strict"`, and it is attributed to
the primitive that really sent it; a connection the engine could not tie to a
primitive may use the protocol topics and nothing else, so it cannot borrow a
configured name; and subscriptions are checked, because the name comes from the
connection rather than the frame. On engine 0.10.10 and earlier none of this
held: nothing was checked.
The engine checks parent processes through `/proc` on Linux and, from
0.18.0, `proc_pidinfo` on macOS. If process ancestry is unavailable at
startup, an unnamed publisher falls back to its claimed `source` unless
agent identity is enabled. Launch the primitive directly in that case.

When a child exits, every connection admitted under its name is revoked and its
socket closed. That is usually a no-op, since a primitive takes its own
connection down with it, and it matters for the forking wrapper: `sh` or `uv`
exiting while the process it forked keeps a connection the engine admitted under
a name it now considers stopped.

`authenticate_connections` decides only what becomes of a peer the engine did
not spawn; resolution runs in every mode, because enforcement and startup
readiness both need the name. `"strict"` still admits a same-uid peer, because an
`emergent` CLI query, the topology viewer and a hand-run primitive are
indistinguishable from an impostor at admission and refusing them would break all
three while buying nothing. It refuses another uid, which the `0660` socket would
otherwise let reach the engine. Access to the Unix socket is the outer trust
boundary, and enforcement is what keeps a topology honest inside it.

The HTTP API has no authentication, and binding `127.0.0.1` does not keep a
browser out: a page can re-resolve its own name to `127.0.0.1` and the browser
then treats the API as that page's origin. Up to engine 0.10.10
`curl -H 'Host: attacker.example' http://127.0.0.1:8891/api/topology` returned
the whole topology. From 0.14.0 the API answers only when every host the
request names is an IP literal, `localhost`, or a name in `api_allowed_hosts`,
and returns `421 Misdirected Request` otherwise. The port is never compared, so
a port forward or a container opened as `localhost` is unaffected. Use
`api_allowed_hosts` for a reverse proxy that forwards its own public name; write
a bare host name, since a value with a scheme, port, path or `*` is a load error.
A request naming no host, naming two, or arriving over HTTP/2 with only an
authority is decided by the same rule. It is the rule the `sse-sink` and
`topology-viewer` primitives apply, and the engine mirrors their table test.

Acton searches for `acton/emergent/ipc.toml` first and falls back to
`acton/ipc.toml`. Each lookup uses `$XDG_CONFIG_HOME` then `$XDG_CONFIG_DIRS`.
It reads one file. The engine's two rate keys override individual `[rate_limit]`
values while preserving `enabled`. For subscriber gaps with intact event-store
rows, check `[limits].push_buffer_size` in the selected `ipc.toml` (default
100 notifications per connection). A full actor mailbox instead produces
`TARGET_BUSY`. Its setting is `[limits].actor_inbox_capacity` in
`acton/config.toml` (default 512).

The engine forces the unsubscribed IPC read idle timeout to `0`, keeping
publish-only sources connected during quiet periods. It overrides
`[timeouts] read_timeout_ms` from the selected `ipc.toml` while
preserving `admission_timeout_ms` (default `60000`, `0` disables admission's
deadline) and `subscription_read_timeout_ms`. Admission and established
connection lifetimes are independent from acton-reactive 10 on.

Every enabled primitive holds one IPC connection for the life of its process,
so the connection ceiling is a hard cap on topology size. On engine 0.10.10 and
earlier the engine never checked it: an oversized topology started, the
primitives that lost the race to connect were dropped, and `/api/topology` still
called them `running`. From 0.14.0 the engine refuses to start unless the
effective limit covers every enabled primitive plus 4 reserved connections, one
for a restarting primitive holding two at once and three for CLI or
topology-viewer queries over the same socket. The error names the limit, the
primitive count and the required total. The check reads the limit that actually
took effect, so a ceiling set in `ipc.toml` is caught as readily as one set in
`emergent.toml`.

Leave `wire_format` unset. The key still parses (`"messagepack"` or `"json"`) but has no effect: IPC is always MessagePack. On engine 0.10.10 and earlier it was silently inert and the ready line echoed it back; from 0.14.0 setting it earns a warning at startup and the ready line no longer names a format. For human-readable inspection, read the event store's JSON logs.

### [agent_identity]

Use only with an engine that supports Agent URI verification and
`[engine].enforce_declarations = "strict"`. Set `audience` and
`trusted_roots`, a table mapping each quoted trust root to an array of
Ed25519 public keys in hex or standard base64. Optional `revoked_tokens`
denies token IDs and `revoked_keys` denies issuer or holder public keys.
Restart to apply changes. Keep private keys and tokens out of TOML. A section
with no `primitives` or `external` entry is a load error.

Each `[agent_identity.primitives.<name>]` adds `uri` and `capability` to an
existing managed name. The `uri` must be canonical and under a listed trust
root, and `capability` must sit within the URI's capability path. The primitive must prove its key on each socket.
Its role and declared topics still apply. For an independently launched
client use `[agent_identity.external.<name>]` with a distinct name, the same
two required fields and exact `publishes` and `subscribes` lists. No patterns
or `system.*` grants. A client that can propose an action should have no
grant to authorize or certify one. [Authenticate before subscribing](sdk-api.md#agent-identity).

### [event_store]

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `json_log_dir` | Path | `"auto"` | Directory for JSON log files. `"auto"` is `~/.local/share/emergent/<engine.name>/logs` on Linux |
| `sqlite_path` | Path | `"auto"` | SQLite database path. `"auto"` is `~/.local/share/emergent/<engine.name>/events.db` on Linux |
| `retention_days` | Integer | `30` | Days of events to keep. `0` keeps everything |
| `retention` | Duration | unset | Keep recent events, for example `"15m"`. Omit `retention_days` |
| `max_size` | Size | unset | Target for SQLite event bytes. Omit both age keys for size only |
| `prune_interval` | Duration | automatic | Interval between maintenance passes |
| `json_log` | Boolean | `true` | Set to `false` to skip JSONL writes and leave old files alone |
| `json_log_max_size` | Size | `max_size` | Independent log target. Requires JSONL enabled |

The new limits require engine 0.17.0 or later. Check the binary with
`emergent --config emergent.toml validate`. A high-rate feed can use the following.

```toml
[event_store]
retention = "15m"
max_size = "1GiB"
prune_interval = "60s"
json_log = false
```

Use positive whole numbers with `ms`, `s`, `m`, `h` or `d` for time and
`B`, `KiB`, `MiB`, `GiB` or `TiB` for size. Day-based retention defaults to
30 days with pruning at startup and daily. An explicit `retention_days = 0`
disables pruning and conflicts with limits or an interval. Duration and
size policies default to the shorter of 60 seconds and the age window.

SQLite removes oldest events first. A record larger than the target can
expire on the next pass. Allow extra space for indexes, reusable pages, WAL,
and arrivals between passes. An enabled JSONL copy gets a separate budget.
It uses `events-YYYY-MM-DD.jsonl` with one line per event. With a duration
or log budget, the engine seals the active log on each pass, renaming it
`events-YYYY-MM-DDTHHMMSS.mmmZ.jsonl`, and evicts whole closed segments. The engine needs exclusive write access. Do not run
an external cleanup job alongside it. Event pruning leaves handler state alone.

Inspect `event_retention` for `last_success_ms`, `retained_bytes`,
`deleted_total` and `evicted_through_ms`. `retained_bytes` stays null until a
`max_size` is first set. In one read transaction, check the
marker and read the requested rows. A start at or before that marker means
history is incomplete. A null marker only means this engine has recorded
no evictions. Use literal paths for storage and sockets. Tilde expansion
applies only to primitive paths.

The SQLite table is `events(id, message_type, source, correlation_id,
causation_id, timestamp_ms, payload_json, metadata_json, created_at)`, indexed on
`message_type`, `timestamp_ms`, `source`, and `correlation_id`. The database is
in WAL mode, so reading it while the engine runs never blocks an event write.
Tracing a run is one query:

```bash
sqlite3 ~/.local/share/emergent/<engine.name>/events.db \
  "SELECT message_type, source, payload_json FROM events
   WHERE correlation_id = 'cor_...' ORDER BY timestamp_ms"
```

### [[sources]]

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | String | Yes | Unique across sources, handlers, and sinks combined. Lowercase letter first, then `a-z 0-9 - _`, at most 64 characters, because the name becomes the last segment of `system.started.<name>`. On engine 0.10.10 and earlier the config loader did not check this, and an invalid name (a space, an uppercase letter) aborted the engine with exit 134 the moment that primitive started, leaving the child it just spawned running as an orphan (Govcraft/emergent#42). From 0.14.0 the loader rejects the name, naming the primitive and the rule, and the engine exits 1 before spawning anything |
| `path` | Path | Yes | Path to executable. See Path Resolution. Must exist for every enabled primitive or the engine refuses to start |
| `args` | Array[String] | No | Command-line arguments |
| `enabled` | Boolean | No | Enable/disable (default: `true`) |
| `publishes` | Array[String] | No | Message types this source publishes. Types use `a-z 0-9 . _ -` with no leading, trailing, or doubled dots. Marketplace primitives read this array and it overrides their topic flags by position |
| `env` | Map[String, String] | No | Environment variables, as literals. See Secrets Management before putting anything here |

### [[handlers]]

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | String | Yes | Unique identifier for this handler |
| `path` | Path | Yes | Path to executable |
| `args` | Array[String] | No | Command-line arguments |
| `enabled` | Boolean | No | Enable/disable (default: `true`) |
| `subscribes` | Array[String] | No (default `[]`) | Message types the primitive consumes. It reaches the primitive as `EMERGENT_SUBSCRIBES` and draws the topology graph, but a primitive that calls `subscribe([...])` with its own list ignores it: the exec primitives subscribe to their `-s` flags and `stream-runner` to its topic flags. Keep the two in agreement |
| `publishes` | Array[String] | No | Message types this handler publishes |
| `env` | Map[String, String] | No | Environment variables, as literals. See Secrets Management before putting anything here |
| `unwrap_stdout` | Boolean | No | When `true`, the SDK auto-extracts and parses the `.stdout` field from exec-source's `{command, stdout, exit_code}` envelope before delivering messages (engine sets `EMERGENT_UNWRAP_STDOUT=true` for the primitive) |

### [[sinks]]

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | String | Yes | Unique identifier for this sink |
| `path` | Path | Yes | Path to executable |
| `args` | Array[String] | No | Command-line arguments |
| `enabled` | Boolean | No | Enable/disable (default: `true`) |
| `subscribes` | Array[String] | No (default `[]`) | Message types the primitive consumes. It reaches the primitive as `EMERGENT_SUBSCRIBES` and draws the topology graph, but a primitive that calls `subscribe([...])` with its own list ignores it: the exec primitives subscribe to their `-s` flags and `stream-runner` to its topic flags. Keep the two in agreement |
| `env` | Map[String, String] | No | Environment variables, as literals. See Secrets Management before putting anything here |
| `unwrap_stdout` | Boolean | No | Same as for handlers: auto-unwrap exec-source's stdout envelope |

### Restart policy (any primitive, from 0.14.0)

Engine 0.10.10 and earlier never restart a primitive and do not know these keys. From 0.14.0 every `[[sources]]`, `[[handlers]]` and `[[sinks]]` block also takes:

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `restart` | String | `"never"` | `"never"`, `"on-failure"` (any exit other than code 0, code 143 or death by SIGTERM) or `"always"` (any exit). Any other value stops the engine at config load with an error naming the primitive |
| `restart_backoff_ms` | Integer | `500` | Delay before the first restart. Doubles each attempt |
| `restart_max_backoff_ms` | Integer | `30000` | Ceiling for the doubling |
| `restart_max_retries` | Integer | `5` | Restarts allowed inside the window. One more exit after that leaves the primitive failed, with `system.error.<name>` carrying `"Restarts exhausted: N attempts within W ms"` |
| `restart_window_ms` | Integer | `60000` | Sliding window the restarts are counted over. Attempts age out, so a primitive that fails rarely is restarted indefinitely |

Each respawn emits `system.restarted.<name>`. Do not put `restart = "always"` on a one-shot source: exiting is how it finishes, and the policy would turn it into a loop. Reach for `on-failure` on long-running primitives that hold no state worth keeping, and leave the default everywhere else.

### Durable delivery (handlers and sinks, from 0.19.0)

`durable = true` makes the engine hold each subscribed event until the primitive acknowledges it, and deliver it again after a crash, an error or a timeout. **Only a primitive written with the Rust SDK 0.19.0 or later can use it.** The marketplace primitives, `exec-handler` included, and the Python, TypeScript, Go and C# SDKs cannot: the engine refuses their subscription with an error that says so. The `run_reconnecting_*` runners are refused too.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `durable` | Boolean | `false` | Hold each subscribed event until it is acknowledged |
| `durable_ack_timeout_ms` | Integer | `300000` | How long one delivery may go unacknowledged. Set it above the slowest job, or the event is delivered again while the first attempt still runs |
| `durable_max_deliveries` | Integer | `5` | Deliveries of one event before the engine publishes `system.dead.<name>` and moves on |
| `durable_retry_backoff_ms` | Integer | `1000` | Wait before the first redelivery. Doubles each time, up to one minute, or up to this value if it is larger |

```toml
[[handlers]]
name = "worker"
path = "./worker"
subscribes = ["task.requested"]
publishes = ["task.finished"]
restart = "on-failure"
durable = true
```

Pair it with `restart = "on-failure"`: with `"never"` a crashed worker's events wait for the next engine start, and `validate` warns. `subscribes` must not be empty and may hold only application topics and `system.dead.*`. Delivery is at least once, so the work must be safe to repeat. Two durable primitives on one topic each get every event; they do not share the work.

## Subscriptions are literal names or terminal-wildcard prefixes

A subscription either matches one message type character for character, or ends
in a single `*` and matches every type that starts with the text before it.
`system.error.*` reaches `system.error.poll-issues`, `timer.*` reaches
`timer.tick`, and `*` reaches everything the engine publishes, including types
that first appear later in the run.

```toml
# Naming each failure:
subscribes = ["system.error.poll-issues", "system.error.score-severity"]
```

```toml
# Watching the same two, and any primitive added later:
subscribes = ["system.error.*"]
```

Overlapping entries are free: a sink listing both `timer.tick` and `timer.*`
receives one copy of each `timer.tick`.

The star is terminal. `system.*.error` and `*.tick` could never match, so the
engine refuses to load the config and names the primitive and the topic. Write
the prefix the star follows instead.

**On engine 0.10.10 and earlier there was no wildcard routing.**
`system.error.*` and `timer.*` loaded without complaint and then received
nothing, which made it the quietest way to build a sink that never fires. A
topology that lists every type explicitly is still correct on every release,
and is the portable choice if the same file has to run against an older engine.

## Path Resolution

The engine resolves `path` in three ways:

1. **Tilde expansion**: `~/bin/app` → `/home/user/bin/app`. Only a leading `~`
   or `~/`; `~user/` is not expanded.
2. **Bare command lookup**: `path = "uv"` searches PATH, but only when the value
   contains no `/` and no file of that name exists in the working directory.
3. **"auto" for XDG paths**: Socket and event store paths support `"auto"`.

A relative `path` resolves against the engine's working directory, not the
config file's directory. The marketplace install directory shown throughout,
`~/.local/share/emergent/primitives/bin/`, is the Linux location; on macOS it is
under `~/Library/Application Support/ai.govcraft.emergent/`.

## Socket Path Resolution

When `socket_path = "auto"`:

1. Check for XDG runtime directory (`$XDG_RUNTIME_DIR`)
2. If available: `$XDG_RUNTIME_DIR/{name}.sock`
3. Fallback: `/tmp/{name}.sock`

## Environment Variables Set by Engine

When spawning primitives, the engine sets:

| Variable | Purpose |
|----------|---------|
| `EMERGENT_SOCKET` | Path to the engine's Unix socket |
| `EMERGENT_NAME` | Name of this primitive (from config) |
| `EMERGENT_PUBLISHES` | Comma-separated publish types |
| `EMERGENT_SUBSCRIBES` | Comma-separated subscribe types |
| `EMERGENT_API_PORT` | `[engine].api_port` (`0` when the HTTP API is disabled) |
| `EMERGENT_UNWRAP_STDOUT` | `true` when `unwrap_stdout = true` |
| `EMERGENT_DURABLE` | `true` when `durable = true` (from 0.19.0) |

Engine-set variables win over same-named keys in a primitive's `env`.

## Multi-Language Paths

```toml
# Marketplace primitives (installed binaries)
path = "~/.local/share/emergent/primitives/bin/exec-handler"

# Rust (compiled binary)
path = "./target/release/my_handler"

# Python (via uv, recommended)
path = "uv"
args = ["run", "--with", "emergent-client", "my_handler.py"]

# TypeScript (via Deno)
path = "deno"
args = ["run", "--allow-env", "--allow-read", "--allow-write", "--allow-net=unix", "my_handler.ts"]

# Go (compiled binary)
path = "./my_handler"
```

## Secrets Management

Never put a secret in `emergent.toml`. Primitives inherit the engine's
environment, so export the secret before starting the engine and read it inside
the command:

```toml
[[sinks]]
name = "post-alert"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "alert.raised", "--", "sh", "-c",
        "curl -sf -H \"Authorization: Bearer $API_TOKEN\" -d @- https://example.com/hook"]
subscribes = ["alert.raised"]
```

Three traps:

- **`args` and `env` values are literals.** Nothing expands `$VAR` or `$(...)`
  in them. Expansion happens only inside an explicit `sh -c "..."` argument,
  because then a shell is doing it.
- **An `env` entry replaces the inherited value.** `env = { API_TOKEN = "" }`
  does not mean "pass it through"; it blanks the exported token.
- **Marketplace primitives that take a secret read an environment variable**
  (`HTTP_SOURCE_SECRET`, `TYPESAFE_API_KEY`). Use that, not the flag, so the
  secret stays out of the process table as well as the file.

For production on Linux, a systemd unit for the engine with `EnvironmentFile=`
or `LoadCredentialEncrypted=` keeps the secret out of your shell history too.
