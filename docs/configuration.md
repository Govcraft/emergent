# Configuration Reference

The TOML configuration file is your pipeline's architecture. It declares which processes run, what events they publish and subscribe to, and how they connect. The engine reads this file at startup and enforces the declared topology.

## File Location

```bash
emergent --config /path/to/config.toml
emergent --config ./emergent.toml
```

Use `emergent init` to generate a starter config interactively, and `emergent validate` to check one without starting anything (see [Validation](#validation)).

On engine 0.10.10 and earlier an unknown key was ignored without a word, so `retension_days` or a singular `subscribe` loaded cleanly and did nothing. From 0.14.0 an unknown key is a load error that names the key, the keys its table accepts, and the file it came from.

## Complete Example

This example shows all three primitive types: a marketplace exec-source running a shell command, a Deno-based TypeScript handler, and a Python sink. The `path` field for each primitive points to any executable -- the engine spawns these as child processes.

```toml
# ======================================================================
# Engine Settings
# ======================================================================

[engine]
name = "emergent"
socket_path = "auto"
# api_port = 8891  # HTTP API port (0 to disable)

# ======================================================================
# Event Store Settings
# ======================================================================

[event_store]
json_log_dir = "./logs"
sqlite_path = "./events.db"
retention_days = 30

# ======================================================================
# Sources (publish only)
# ======================================================================

# Marketplace exec-source: run any shell command on an interval
[[sources]]
name = "timer"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "date", "--interval", "5000"]
enabled = true
publishes = ["timer.tick"]

# ======================================================================
# Handlers (subscribe and publish)
# ======================================================================

# TypeScript handler (via Deno)
[[handlers]]
name = "filter"
path = "deno"
args = ["run", "--allow-env", "--allow-read", "--allow-write", "--allow-net=unix", "/home/user/my-project/filter.ts"]
enabled = true
subscribes = ["timer.tick"]
publishes = ["timer.filtered", "filter.processed"]

# ======================================================================
# Sinks (subscribe only)
# ======================================================================

# Python sink (via uv or python3)
[[sinks]]
name = "console"
path = "python3"
args = ["/home/user/my-project/console.py"]
enabled = true
subscribes = ["timer.filtered", "filter.processed", "system.started.*"]
```

## Engine Section

```toml
[engine]
name = "emergent"              # Instance name (used in socket path)
socket_path = "auto"           # Socket location
api_port = 8891                # HTTP API port (0 to disable)
api_allowed_hosts = []         # Extra host names the HTTP API answers to
max_connections = 1024         # Concurrent IPC connections the engine accepts
requests_per_second = 100      # Sustained IPC request rate per connection
burst_size = 50                # Requests a full bucket can accept immediately
shutdown_drain_ms = 500        # Voluntary-exit window per shutdown phase
shutdown_grace_ms = 2000       # Post-SIGTERM window before SIGKILL
startup_ready_timeout_ms = 5000 # Deadline for one startup tier to reach the engine
enforce_declarations = "off"   # Whether declarations bind: off, warn, strict
authenticate_connections = "off" # Peers the engine did not spawn: off, warn, strict
replay_readers = []            # Managed subscribers allowed to read retained events
```

| Option | Default | Description |
|--------|---------|-------------|
| `name` | `"emergent"` | Engine instance name |
| `socket_path` | `"auto"` | `"auto"` for XDG-compliant path, or explicit path like `"/tmp/emergent.sock"` |
| `api_port` | `8891` | HTTP API port for topology queries. Set to `0` to disable. |
| `api_allowed_hosts` | `[]` | From 0.14.0. Host names the HTTP API answers to, beyond an IP literal and `localhost`. |
| `max_connections` | unset | Maximum concurrent IPC connections. Leave it out to keep what acton-reactive resolves. |
| `requests_per_second` | unset | Tokens added per second on each IPC connection. Acton defaults to 100. |
| `burst_size` | unset | Maximum tokens per IPC connection. Acton defaults to 50. |
| `shutdown_drain_ms` | `500` | How long a shutdown phase waits for its primitives to exit on the `system.shutdown` broadcast alone, before SIGTERM. Sources skip this window because they cannot subscribe. |
| `shutdown_grace_ms` | `2000` | How long a shutdown phase waits after SIGTERM before sending SIGKILL to whatever is still running. |
| `startup_ready_timeout_ms` | `5000` | How long startup waits for one tier of primitives to reach the engine before starting the next. `0` disables the wait. |
| `enforce_declarations` | `"off"` | From 0.14.0. Whether a primitive's `publishes` and `subscribes` lists bind it. `"off"`, `"warn"` or `"strict"`. |
| `replay_readers` | `[]` | Grant named, managed handlers and sinks [private replay](#private-event-replay) of their exact application topics. |
| `authenticate_connections` | `"off"` | From 0.14.0. What to do about an IPC connection from a process the engine did not spawn. `"off"`, `"warn"` or `"strict"`. |

**Startup timing:** `startup_ready_timeout_ms` is a deadline, not a sleep. The
engine leaves a tier the moment every primitive in it that declares `subscribes`
has reached it over IPC, which for an all-Rust topology is a few milliseconds.
Only a primitive that never connects costs the full deadline, and at the
deadline the engine names it in a warning and starts the next tier anyway. Raise
it for a runtime that is genuinely slow to start; set it to `0` to skip the wait
entirely and accept that early events can be missed.

What the engine waits for is a subscribe it saw authorized, not a guess. The
engine's IPC security policy is told about every subscribe before acton
registers it, and startup uses that as its readiness signal, so a primitive
counts as ready whether it asks the engine for its configured `subscribes` or
passes its topics in code. Registering that observer is enough on its own to
install the policy, so this works with `enforce_declarations = "off"`.

The primitive behind a subscribe is named from the peer's process ancestry.
The policy takes the peer's kernel pid and walks it up until it reaches a
process the engine spawned, so a primitive launched directly is matched on its
own pid and one running behind a wrapper that forks (`uv run`, for instance) is
matched on the wrapper's. This works on Linux and, from 0.18.0, macOS.
A sink behind a launcher can release its startup tier as soon as it subscribes.
A connection the engine cannot identify cannot release another primitive's wait.

**Shutdown timing:** both windows are deadlines, not sleeps. A phase moves on the
moment every one of its primitives has exited, so a topology of well-behaved
primitives shuts down in well under a second. A primitive that ignores SIGTERM
is SIGKILLed at the grace deadline, together with anything it spawned, and the
engine logs a warning naming it. Raise `shutdown_grace_ms` for primitives that
legitimately need longer to flush.

**If the engine dies instead of shutting down** (SIGKILL, or the abort a release
build takes on panic), none of that timing applies. From 0.14.0 the
primitives stop anyway: on Linux the engine arms a parent-death SIGTERM in each
child before exec, and on every platform a primitive sees its IPC connection
reach EOF, which ends a Handler's or Sink's subscription stream and, in the Rust
SDK, trips the same shutdown signal `run_source` already gives a Source. On
0.10.10 and earlier the primitives were orphaned and kept running until killed by
hand (Govcraft/emergent#56).

**IPC configuration files**

On Unix, Acton 10 first looks for `acton/emergent/ipc.toml`, using the
executable's file stem for `emergent`. If no such file exists it looks for
`acton/ipc.toml`. Each search starts in `$XDG_CONFIG_HOME` (normally
`~/.config`) and continues through `$XDG_CONFIG_DIRS`. Acton reads one file.
Missing keys use Acton's defaults even if the shared file sets them. If the
selected file cannot be read or parsed, Acton falls back to its defaults.

**Idle connections:** the engine disables acton-reactive's unsubscribed read
idle timeout so publish-only sources stay connected while waiting for work.
`[timeouts] read_timeout_ms` in the selected `ipc.toml` is overridden
with `0`. Security policy admission remains bounded independently by
`admission_timeout_ms` (default `60000`; `0` disables it). The engine preserves
`subscription_read_timeout_ms` and all other acton timeout settings.

**Connection limit:** every enabled primitive opens exactly one IPC connection
at startup and holds it for the life of its process, so a topology of 20
primitives needs 20 connections plus a little headroom. The ceiling comes from
acton-reactive, which resolves it from the selected `ipc.toml` if that
file sets `[limits] max_connections`, and otherwise from its own default. Set
`[engine].max_connections` to override both from `emergent.toml`, and leave the
key out to accept whatever acton resolves.

On engine 0.10.10 and earlier the engine never looked at the limit. A topology
larger than the ceiling started anyway: the primitives that lost the race to
connect were dropped, `/api/topology` still reported them as `running`, and
nothing said why they were doing no work. From 0.14.0 the engine refuses to
start when the limit cannot cover every enabled primitive plus 4 reserved
connections, and the error names the limit, the primitive count and the key to
raise. The 4 cover one restarting primitive, which can briefly hold both its old
and its new connection, and transient clients such as a CLI query or the
topology viewer, which reach `system.request.topology` over the same socket. The
check runs against the limit that actually took effect, so it catches a ceiling
set in `ipc.toml` as readily as one set in `emergent.toml`.

**Declaration enforcement:** a primitive's `publishes` and `subscribes` lists
describe the topology, and up to engine 0.10.10 they were advisory. The broker
stored and forwarded whatever a client sent and the IPC listener applied
whatever subscription a client asked for, so a topic the code used but the TOML
never declared worked anyway, and the declaration quietly stopped describing the
system. From 0.14.0, `[engine].enforce_declarations` decides whether the lists
bind:

| Value | Effect |
|-------|--------|
| `"off"` (default) | Nothing is checked. Exactly the 0.10.10 behavior, and the engine does not install a security policy at all. |
| `"warn"` | An operation outside the declarations logs at WARN, naming the primitive, the operation and the message type. It still goes through. |
| `"strict"` | The engine blocks the publish before routing or storing the submitted message. `publish_ack` returns `ACCESS_DENIED` with the reason. For a named primitive, the engine records a [redacted attempt](refusals.md) locally and emits `system.error.<name>`. A refused subscription produces just the error report. |

The default is `"off"` because turning enforcement on can stop messages a
working topology depends on. The shipped example configurations are clean under
`"strict"`, but a topology whose declarations were written before enforcement
existed usually is not. The `exec` handler is the common case: configured the
way its documented example is written, declaring only its `--publish-as` topic,
it violates on every failure because its `--error-as` topic (default
`exec.error`) is undeclared. Run `"warn"` first, read the log, add the topics it
names to `publishes` or `subscribes`, then move to `"strict"`.

Matching follows the same rule as subscriptions everywhere else: a declared
entry is either an exact message type or a prefix ending in a single trailing
`*`, so `publishes = ["metrics.*"]` permits `metrics.cpu`.

Ordinary clients can use the following protocol topics on the listed
operation. [Agent identities](#agent-identity) add a login step for bound
primitives and separate grants for external clients.

| Topic | Operation |
|-------|-----------|
| `system.request.subscriptions` | publish |
| `system.request.topology` | publish |
| `system.response.subscriptions` | subscribe |
| `system.response.topology` | subscribe |
| `system.shutdown` | subscribe |

Every SDK publishes the requests and subscribes to the responses on your
primitive's behalf, before your code runs, and `system.shutdown` is how a
primitive learns to stop. Holding a primitive to its TOML on those would refuse
every primitive at startup. The engine's own `system.*` lifecycle events are
produced by the engine, not by a primitive, and are never checked.

**Which name a check is made against.** The engine decides who a connection
belongs to when it accepts it, from the kernel and its own process table, and
every later check is made under that name. acton-reactive reports the peer's pid
with the connection; the engine walks that pid upward until it reaches a process
it spawned, and the primitive that child was started for is the connection's
identity for as long as the connection lasts. A primitive launched directly
matches on its own pid, and one launched behind a wrapper that forks, `uv run`
or `sh -c` for instance, matches a step or two up. The walk is bounded at 16
generations, and a peer the engine cannot tie to a live child of its own is
unmanaged.

A message still carries a `source` field and the client still writes it, but it
is no longer the name a check is made under:

- A publish whose `source` names a different primitive than the connection does
  is a violation in its own right: logged in `"warn"`, refused in `"strict"`. It
  is attributed to the primitive that actually sent it, so `system.error.<name>`
  no longer names a primitive that did nothing wrong.
- An unauthenticated connection the engine could not tie to a primitive may use the protocol
  topics in the table above and nothing else. It cannot borrow a configured
  primitive's name by writing that name into `source`.
- Subscriptions are checked too, in both modes, because the name comes from the
  connection and does not have to be in the frame.

On engine 0.10.10 and earlier none of this held: publishes were checked against
whatever name the client put on the message, subscriptions were not checked at
all, and the engine warned at startup that it was so. That warning is gone.

A pid is a primitive only while the engine holds that child as live. The pid is
cleared in the same step in which the child is reaped, and a child the engine
has not yet reaped is a zombie whose pid the kernel will not hand out, so a
recycled pid cannot inherit a dead primitive's name.

**Revoking a dead primitive's connections.** When a child exits, every
connection the engine admitted under that primitive's name is revoked and its
socket closed. Usually there is nothing left to close, because a primitive that
holds its own connection takes it down with it. The case that matters is the
wrapper: if `sh` or `uv` exits while the process it forked keeps running, that
process is left holding a connection the engine admitted under a name it now
considers stopped, and revocation is what ends it.

```
DEBUG Revoked a connection primitive="orphan" connection=6
INFO  Revoked 1 IPC connection(s) after orphan (pid 63708) exited
```

### Running a primitive through a launcher

On Linux the engine reads
`/proc/<pid>/stat`. Starting with 0.18.0, Emergent uses `proc_pidinfo` to look
up parent processes on macOS. Keep the launcher alive while its children
are connected. If a launcher exits, the engine revokes their connections.

To check a wrapped sink, set `RUST_LOG=emergent=debug` and start the engine
with `--log-stdout`. Find the sink's name in an `Admitted an IPC connection`
line with `identity.trusted=true`. The `sink tier ready` line should precede
the first `Starting source` line. This identifies the process that connected.
[Agent identity](agent-identity.md) separately verifies a signed credential.

If the engine cannot read its own process ancestry at startup, it still
recognizes direct children by process ID. With declaration enforcement enabled
it warns that unnamed connections fall back to checking the publisher's
claimed source. Their subscriptions are limited to protocol topics. With
`[agent_identity]` configured, the engine disables that fallback. Launch
primitives directly on systems without process ancestry.

### Denying peers the engine did not spawn

Identity resolution runs whatever
`authenticate_connections` says, because declaration enforcement and startup
readiness both need the name. The key decides only what becomes of a peer that
is not one of the engine's own primitives:

| Value | Effect |
|-------|--------|
| `"off"` (default) | Admitted, without a log line. |
| `"warn"` | Admitted, with a WARN naming the peer's pid and uid. |
| `"strict"` | Admitted if it runs as the same user as the engine. Refused if it runs as another user, or if the platform reports no peer credentials at all. |

The default is `"off"`, and even `"strict"` admits a same-user peer, because at
admission an `emergent` CLI query, the topology viewer, a primitive you are
running by hand and an impostor all look the same to the kernel: your user, no
parent the engine knows. Refusing them would break every one of those and buy
nothing, since anything that can open the socket already runs as you. What
`"strict"` does buy is the other account: the socket is created mode `0660`, so a
second user in the engine's group can reach it, and `"strict"` is what keeps that
user out. The impostor is handled by attribution instead, in every mode: an
unmanaged connection starts with the protocol topics and no primitive's name.
An [external agent](#agent-identity) can prove its identity before sending
any application or protocol messages to gain its configured access.

**What enforcement is for.** It keeps the TOML an accurate description of the
system: a topic the code uses but the declaration never mentioned is named in a
log line, and in `"strict"` it stops working, which is what makes anyone fix it.
It is not an authentication boundary and does not try to be one. A client the
engine did not spawn is admitted under `authenticate_connections = "off"`, and
what it gets is the protocol questions, which is enough for a CLI or a topology
viewer, and no primitive's declarations.

Treat access to the Unix socket as the outer trust boundary. Enforcement is what
keeps a topology honest inside it.

**The rejection a client sees.** In `"strict"` mode the refusal carries the
engine's own sentence:

```
publish_ack ERR   'proof' tried to publish 'proof.undeclared', which is not in its declared publishes list
```

A subscribe request is applied all or nothing, so a batch containing one
undeclared topic is refused whole and the denial names that topic.

The engine logs the same sentence and includes it in the `system.error.proof`
payload. This example shows a publish with all three IDs.

```json
{
  "kind": "rejection",
  "primitive": "proof",
  "operation": "publish",
  "message_type": "proof.undeclared",
  "reason": "'proof' tried to publish 'proof.undeclared', which is not in its declared publishes list",
  "mode": "strict",
  "rejected_message_id": "msg_01ma2gs9xdfy9vkzp2vfzc61zk",
  "rejected_correlation_id": "cor_01ma2gs9xcf8g9rjwpyc2kx1st",
  "rejected_causation_id": "msg_01ma2gs9xcf8g9rjwpxzvy8pb7"
}
```

An existing `system.error.*` subscriber can check `kind`. Primitive failures
use `source`, `handler` or `sink`. Declaration refusals use `rejection`.
Each absent or invalid submitted ID becomes JSON `null` independently.
A refused `subscribe` has all three set to `null` and no envelope links.
A refusal the engine cannot attribute to a primitive stays in the engine log.

On a refused publish, the report inherits the submitted correlation ID.
Its own `causation_id` points to an engine-generated `system.attempt.<name>`
in the local event store. The attempt carries the submitted parent ID.
The engine reserves that topic even when enforcement is off. Neither the
submitted body nor metadata is copied to either record. See
[Trace a refused publish](refusals.md) for a query and the limits of these IDs.

**Which hosts the HTTP API answers to:** the API binds `127.0.0.1` and sends no
`Access-Control-Allow-Origin`, which keeps other machines and other origins out.
Neither stops DNS rebinding. A page on `attacker.example` re-resolves its own
name to `127.0.0.1`, and from then on the browser treats the API as that page's
own origin and hands it the reply: every primitive's name, kind, state, pid and
declared topics. Up to engine 0.10.10 this worked, and the demonstration was one
line:

```
$ curl -H 'Host: attacker.example' http://127.0.0.1:8891/api/topology
200  {"primitives":[{"name":"emergent-engine", ...
```

The one thing an attacker cannot choose is the name the browser puts in the
request. So from 0.14.0 the API answers only when every host the request names
is one of:

- an IP literal, such as `127.0.0.1`, `192.168.1.20` or `[::1]`, because a
  browser sends the address it connected to and an address cannot be rebound
- `localhost`
- a name in `[engine].api_allowed_hosts`

Anything else gets `421 Misdirected Request` with a body naming the key, and a
WARN line in the engine log. The port is never compared, so a port forward or a
container published as `http://localhost:8891` keeps working unchanged.

```toml
[engine]
api_allowed_hosts = ["emergent.internal"]
```

That list is for a reverse proxy that forwards its own public name. Write a host
name and nothing else: a value with a scheme, a port, a path or a `*` is a load
error naming the value, because it would sit in the list and never match. A name
is stored the way a browser sends it, so `APP.Example.` and `münchen.example`
match the `app.example` and `xn--mnchen-3ya.example` that arrive.

A request that names no host at all is refused, as is one that names two: hyper
hands over a duplicate `Host` header unjoined, and it does not reconcile an
absolute-form request line with the `Host` beside it. `axum::serve` also speaks
HTTP/2 over cleartext, where there is no `Host` header and the authority is a
pseudo-header, so `curl --http2-prior-knowledge` is checked by the same rule as
everything else.

This is the rule the `sse-sink` and `topology-viewer` primitives already apply
(Govcraft/emergent-primitives#16), and the engine's table test mirrors theirs row
for row so the two cannot drift apart.

The API is read-only, so what this protects is disclosure, not control. Treat
access to the port as the outer boundary.

### IPC rate limits and streaming

See [streaming delivery](streaming.md) for the frame format and a runnable example.

Each connection starts with a full bucket of `burst_size` tokens. Each request
spends one token. Acton adds `requests_per_second` tokens per second up to
the bucket capacity. Each stream's start, chunks and end share the same budget
with other requests on that connection. When the bucket empties, Acton refuses
excess requests with `RATE_LIMITED`. The broker never receives those messages.

Set either or both values in `emergent.toml` to override the corresponding
`[rate_limit]` settings from `ipc.toml`. Omitted values stay unchanged, as does
Acton's `[rate_limit].enabled` switch. For example, a source that averages 250
requests per second and publishes bursts of 125 could use the following budget.

```toml
[engine]
requests_per_second = 300
burst_size = 150
```

Sources and handlers count accepted, rejected and unanswered fire-and-forget
publishes. Read `publish_stats()` in Rust and Python, `PublishStats()` in Go
or `publishStats()` in TypeScript. A rejection means the engine refused the
message. An unanswered publish has an unknown outcome. The first refusal
logs a warning with the message type and reason. Repeated refusals are
summarized with a count. Acknowledged calls report their own results.

Rust has exposed these counts since 0.14.0. In Go, Python and TypeScript,
the counters are available from 0.16.0. Versions 0.14.0 and 0.15.0
logged each refusal separately at error level.

**Where frames can be lost**

| Setting | File | Acton 10 default | Effect of a full queue |
|---------|------|------------------|------------------------|
| `[limits].actor_inbox_capacity` | `acton/config.toml` | 512 messages per actor | The broker mailbox refuses a publish with `TARGET_BUSY`. |
| `[limits].push_buffer_size` | Selected `ipc.toml` | 100 notifications per connection | Acton drops a push to that subscriber. The broker can still acknowledge and store the frame. |

For a short burst that fills the outgoing queue, increase the subscriber push
buffer in the selected `ipc.toml`. Larger buffers use more memory. A subscriber
that falls behind continuously still needs a slower producer or faster consumer.

```toml
[limits]
push_buffer_size = 1024
```

In a local test, two publishers each queued 252 frames on one topic with the
rate limit raised. Across five runs the subscriber received 410 to 425 of the
504 frames with the default push buffer. With the buffer set to 1,024 it
received all 504 in each run. Waiting for a broker acknowledgment per publish
also delivered all 504 in five runs with the default buffer, at a lower rate.
These figures depend on workload and scheduling. The Rust IPC client's own
push queue can also drop notifications when full.

The broker forwards accepted frames in arrival order on each publishing
connection. Different connections can interleave. Each frame has its own event
store entry, including its `metadata.stream_id` and `metadata.index`. Use the
index to detect missing frames and an idle timeout to detect a missing end.
A broker acknowledgment cannot confirm subscriber receipt or successful storage.

`wire_format` is accepted but selects nothing: IPC is always MessagePack. On engine 0.10.10 and earlier the key was silently inert and the startup line reported the value you set. From 0.14.0 the engine warns at startup that the key has no effect and the ready line no longer names a wire format. Leave it out. To read events in a human-readable form, read the JSON event log.

**Socket path resolution:**

- `"auto"`: Uses XDG base directories (`$XDG_RUNTIME_DIR/emergent/emergent.sock`)
- Explicit: Use any valid Unix socket path

## Agent identity

The optional `[agent_identity]` section requires
`[engine].enforce_declarations = "strict"`. The engine checks this during
`emergent validate` and startup. Set `authenticate_connections = "strict"` to
also require same-user credentials from unmanaged processes. Keep the
socket and the event store private.

| Setting | Meaning |
| --- | --- |
| `audience` | Required exact audience for this engine. Tokens must carry it. |
| `trusted_roots` | Map each canonical trust root to one or more Ed25519 public keys in hex or padded standard base64. Quote dotted names. |
| `revoked_tokens` | Optional array of denied attestation IDs (`jti`). |
| `revoked_keys` | Optional array of denied issuer or agent public keys. |
| `[agent_identity.primitives.<name>]` | Require the existing managed process to prove its `uri` and `capability`. Its declared role and topics still apply. |
| `[agent_identity.external.<name>]` | Bind a unique external name to `uri` and `capability`. The optional `publishes` and `subscribes` arrays accept exact application topics and default to empty. |

Configure at least one binding. The engine refuses wildcard or `system.*`
grants for external agents. It automatically permits `system.shutdown` on
their subscriptions. With this section enabled the engine never falls back
to a self-reported name, even if process ancestry is unavailable.

Reserve `metadata.verified_agent` for the engine. It strips client-supplied
values even when the policy is absent. See [Verify agent identities](agent-identity.md)
for credential issuance, client code, expiry, revocation and the wire format.

## Private event replay

Set `[engine].replay_readers` to the names of managed handlers or sinks that
need to resume after an interruption. Every subscription on a listed primitive
must be an exact application topic. The engine rejects wildcard and `system.*`
subscriptions for these readers. The setting defaults to an empty array and
requires engine 0.17.0 or later. Rust callers
constructing `EngineConfig` directly can add `replay_readers: Vec::new()` or use
`..Default::default()`. Exhaustive matches on `IssueCode` must handle
`InvalidReplayReader`.

A reader can fetch **full retained payloads** on the topics it declares. Choose
topics downstream of policy decisions and protect their publishers with
`enforce_declarations = "strict"`. The engine checks read access against the
kernel identity and the complete requested topic set in every enforcement mode.
Ordinary managed peers, external agents and clients launched by hand cannot
borrow a reader's name. A reader configured for [agent identity](#agent-identity)
must also prove its key on each connection it uses.

The first grant creates a durable insertion index alongside the SQLite events
table. Allow time and disk space for one pass over retained rows. Removing all
readers disables the IPC operation. The index continues tracking inserts and
deletions so a later grant can detect gaps. Its storage counts as index overhead
outside the event data target. See [Event replay over IPC](event-replay.md) for
the request format, cursor rules and retention behavior.

## Event Store Section

SQLite holds queryable event history. By default the engine also writes a human-readable JSON Lines copy. Each engine should have its own database and log directory. Event retention leaves durable handler state alone, and never removes an event that a [durable subscription](#durable-delivery) still owes.

For a high-rate feed, the following configuration targets the most recent 15 minutes and 1 GiB of SQLite event data, checks every minute and disables the second copy. These options require engine 0.17.0 or later.

```toml
[event_store]
retention = "15m"
max_size = "1GiB"
prune_interval = "60s"
json_log = false
```

| Option | Default | Behavior |
|--------|---------|----------|
| `sqlite_path` | `"auto"` | SQLite file under the engine's XDG data directory, normally `~/.local/share/emergent/<engine.name>/events.db` on Linux |
| `json_log_dir` | `"auto"` | Directory for JSONL files, normally `logs/` beside the default database |
| `retention_days` | `30` | Whole days to keep with legacy settings. Explicit `0` disables all pruning |
| `retention` | unset | Positive duration such as `"15m"`. Replaces `retention_days` |
| `max_size` | unset | Target for live SQLite event bytes. Omit both age settings for size-only eviction |
| `prune_interval` | see below | Positive duration between completed passes |
| `json_log` | `true` | Write the duplicate log. When disabled the engine leaves existing JSONL files untouched |
| `json_log_max_size` | inherits `max_size` | Separate target for the JSONL copy. Requires logging enabled |

Use a positive whole number followed by `ms`, `s`, `m`, `h` or `d` for durations, and `B`, `KiB`, `MiB`, `GiB` or `TiB` for sizes. Paths accept `"auto"` or a literal path. Use an absolute path in place of `~`.

Existing day-based configurations prune at startup and once a day. A duration or a size target changes the default interval to the shorter of 60 seconds and the age window. The engine rejects both age keys together, zero or malformed quantities, and `retention_days = 0` combined with a size target or interval. Set a positive `retention_days` alongside `max_size` to keep a whole-day age limit too.

### What survives each pass

SQLite removes the oldest events first, ordered by `timestamp_ms` with insertion order breaking ties. It keeps events exactly at the age cutoff unless the size target also requires eviction. A late event with an old timestamp can expire on the next pass. An individual event larger than the target goes through normal publishing, then maintenance evicts it and any older rows. Live delivery continues independently of retention. A publish acknowledgement alone cannot guarantee persistence or subscriber delivery. Check the engine log for write errors.

With the legacy policy, the JSONL writer uses `events-YYYY-MM-DD.jsonl` and keeps the UTC day containing the cutoff. A duration or a log size target also rotates the active file at each pass, including at startup. The engine flushes and renames it to `events-YYYY-MM-DDTHHMMSS.sssZ.jsonl` before allowing fresh appends. It removes whole closed segments by close time, oldest first. A size limit can evict an entire recent segment. Age alone keeps the segment containing the cutoff. Unrelated files and symlinks are skipped.

### Plan disk space

**Treat each size as a maintenance target.** Reserve additional disk space or enforce a filesystem quota separately.

- SQLite counts the encoded bytes of the ID, source, message type, correlation and causation IDs, JSON payload and metadata, plus eight bytes for the timestamp. The target excludes `created_at`, row and page overhead, indexes, free pages, the write-ahead log (WAL) and shared memory. Deleting rows frees pages for reuse. The database file can remain at its high-water mark.
- JSONL counts file lengths including envelopes and line endings. With `max_size = "1GiB"` and logging enabled, budget for **two** independent 1 GiB targets plus overhead. Set `json_log_max_size = "128MiB"` for a smaller copy, or disable it.
- Allow for the peak incoming byte rate times the interval, plus writes during a pass. For example, at 2 MiB/s a minute adds roughly 120 MiB to that store before the next check. A large event, a backlog, a failed rotation or a blocked writer can increase the overshoot. Keep reader transactions short. An open snapshot can pin WAL frames until the reader finishes and checkpointing catches up.

The engine releases the SQLite connection after each batch of up to 256 rows. A pass handles up to 8,192 rows and 256 closed files. A backlog schedules another pass within 50 ms. A failure logs a warning and retries within five seconds, sooner with a shorter interval or pending work. The engine inventories logs at startup and when the UTC date changes. It tracks subsequent rotations in memory. Maintenance never runs a full database rewrite.

### Check retention and detect expired history

Each pass logs its time, completion status, rows and files removed, size pressure, retained event bytes when tracked, sealed log bytes and the database and WAL file sizes. Query the following row from the same read transaction as your history query.

```sql
BEGIN;
SELECT last_success_ms, deleted_total, retained_bytes, evicted_through_ms
FROM event_retention WHERE singleton = 1;
-- Check the marker before accepting the following rows as a complete range.
SELECT * FROM events WHERE timestamp_ms BETWEEN :start_ms AND :end_ms
ORDER BY timestamp_ms, rowid;
COMMIT;
```

If `:start_ms` is at or before `evicted_through_ms`, treat the requested history as incomplete, even if some rows remain at that millisecond. The Rust `query_by_time_range` method returns `HistoryExpired` in this case. Type and correlation queries return retained rows only. The marker survives restarts and covers evictions recorded by this engine. A null marker cannot rule out earlier cleanup, failed writes or upstream gaps. `last_success_ms` advances only after both enabled stores complete a pass. Times are UTC milliseconds since the Unix epoch.

### Migrate an existing store

1. Back up any history you need before shortening a window. The first pass runs before producers start. Run `emergent --config emergent.toml validate` with the new binary to check the settings without opening the store.
2. Stop any external SQL cleanup or log truncation when switching to engine-managed retention. Give the engine exclusive write access. It creates the status table in place and scans existing rows once when byte accounting first starts. Allow extra startup time for a large store. Rust callers constructing `EventStoreConfig` can fill newly added fields with `..Default::default()`. For size-only retention in a Rust struct, set `retention_days` to zero and supply `max_size`. In TOML, omit `retention_days` for that policy.
3. Watch completed passes and disk usage under normal load. For a disabled JSONL copy, archive or remove old files separately if needed. Increasing a window later cannot restore evicted history.

### Back up a running store

SQLite uses WAL mode with `synchronous = NORMAL`. Readers can query a committed snapshot during ingestion. A power failure or OS crash can lose recent commits. The engine checkpoints the log in the background once it passes 1000 pages, so a publish does not wait for the checkpoint's fsyncs. The `-wal` file stays near 4 MiB at ordinary rates. Under publishing that never pauses it can reach about 20 MiB before the engine checkpoints it in line, and it keeps that size until the engine stops. Use the online backup API, for example `sqlite3 events.db ".backup events-backup.db"`, or `sqlite3 events.db "VACUUM INTO 'events-backup.db'"`. Copying database and WAL files at different moments can [corrupt the backup](https://sqlite.org/howtocorrupt.html#backup_or_restore_while_a_transaction_is_active). For a file copy, first stop the engine and include any remaining `-wal` file alongside the database.

## Sources

Sources bring data into the system. They can only publish -- they cannot subscribe.

```toml
[[sources]]
name = "timer"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "date", "--interval", "5000"]
enabled = true
publishes = ["timer.tick"]
```

| Field | Required | Description |
|-------|----------|-------------|
| `name` | Yes | Unique identifier |
| `path` | Yes | Path to executable |
| `args` | No | Command-line arguments (array of strings) |
| `enabled` | No | `true` (default) or `false` to disable |
| `publishes` | Yes | Message types this source will emit |
| `env` | No | Extra environment variables (key-value map) |
| `restart` | No | Supervision policy. See [Restart Policy](#restart-policy). |

**Path resolution:** Tilde expansion (`~/bin/app`), bare command lookup via PATH (`path = "python3"`), and `"auto"` XDG paths are all supported.

## Handlers

Handlers transform data. They subscribe to events, process them, and publish new events.

```toml
[[handlers]]
name = "filter"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "timer.tick", "--publish-as", "timer.filtered", "--", "jq", "."]
enabled = true
subscribes = ["timer.tick"]
publishes = ["timer.filtered"]
```

| Field | Required | Description |
|-------|----------|-------------|
| `name` | Yes | Unique identifier |
| `path` | Yes | Path to executable |
| `args` | No | Command-line arguments |
| `enabled` | No | `true` (default) or `false` |
| `subscribes` | Yes | Message types to receive |
| `publishes` | Yes | Message types this handler will emit |
| `unwrap_stdout` | No | When `true`, the SDK automatically extracts and parses the `.stdout` field from exec-source's `{command, stdout, exit_code}` envelope before delivering messages. Eliminates the need for a dedicated unwrap handler. |
| `env` | No | Extra environment variables (key-value map) |
| `durable` | No | From 0.19.0. `true` holds each subscribed event until the primitive acknowledges it. See [Durable delivery](#durable-delivery). |
| `restart` | No | Supervision policy. See [Restart Policy](#restart-policy). |

## Sinks

Sinks consume data. They subscribe to events but cannot publish.

```toml
[[sinks]]
name = "console"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "timer.filtered", "--", "jq", "."]
enabled = true
subscribes = ["timer.filtered", "system.started.*"]
```

| Field | Required | Description |
|-------|----------|-------------|
| `name` | Yes | Unique identifier |
| `path` | Yes | Path to executable |
| `args` | No | Command-line arguments |
| `enabled` | No | `true` (default) or `false` |
| `subscribes` | Yes | Message types to receive |
| `unwrap_stdout` | No | When `true`, the SDK automatically extracts and parses the `.stdout` field from exec-source's envelope before delivering messages. |
| `env` | No | Extra environment variables (key-value map) |
| `durable` | No | From 0.19.0. `true` holds each subscribed event until the primitive acknowledges it. See [Durable delivery](#durable-delivery). |
| `restart` | No | Supervision policy. See [Restart Policy](#restart-policy). |

## Restart Policy

By default a primitive that exits stays down until the engine is restarted. Set
`restart` on any source, handler or sink to have the engine respawn it.

```toml
[[handlers]]
name = "enricher"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "order.placed", "--", "jq", "-c", "."]
subscribes = ["order.placed"]
restart = "on-failure"
restart_backoff_ms = 500       # Delay before the first retry
restart_max_backoff_ms = 30000 # Ceiling for the doubling backoff
restart_max_retries = 5        # Restarts allowed inside the window
restart_window_ms = 60000      # Sliding window for counting restarts
```

| Field | Default | Description |
|-------|---------|-------------|
| `restart` | `"never"` | `"never"`, `"on-failure"` or `"always"` |
| `restart_backoff_ms` | `500` | Delay before the first restart attempt |
| `restart_max_backoff_ms` | `30000` | Ceiling for the backoff, which doubles each attempt |
| `restart_max_retries` | `5` | Restarts allowed inside `restart_window_ms` |
| `restart_window_ms` | `60000` | Sliding window over which restarts are counted |

| Policy | Restarts on |
|--------|-------------|
| `never` | Nothing. The default, and the behaviour of every earlier release. |
| `on-failure` | A non-zero exit code, or death by a signal other than SIGTERM. |
| `always` | Any exit, clean or not. |

The delay doubles with each attempt inside the window (500 ms, 1 s, 2 s, ...)
up to `restart_max_backoff_ms`. Once `restart_max_retries` restarts have
happened inside `restart_window_ms`, the primitive is left in the `Failed`
state and the engine emits `system.error.<name>` with an error of
`"Restarts exhausted: N attempts within W ms"`. Attempts age out of the window,
so a primitive that fails rarely is restarted indefinitely.

A restart is never attempted while the engine is shutting down, whatever the
policy says.

Any value of `restart` other than the three above is a configuration error
naming both the primitive and the value, and the engine refuses to start.

### Reacting to Restarts

Each successful respawn emits `system.restarted.<name>`, alongside the
`system.error.<name>` that reported the exit:

```toml
[[sinks]]
name = "alerts"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "system.restarted.*", "--", "jq", "-c", "."]
subscribes = ["system.restarted.*"]
```

The payload carries the same fields as `system.started.<name>` plus
`restart_attempt`, the 1-based attempt number inside the current window:

```json
{
  "name": "enricher",
  "kind": "handler",
  "pid": 48211,
  "subscribes": ["order.placed"],
  "restart_attempt": 2
}
```

## Durable delivery

From 0.19.0 these keys work on any `[[handlers]]` or `[[sinks]]` table. The
engine then keeps each event the primitive subscribes to until the primitive
acknowledges it, and delivers it again after a crash, an error or a timeout. The
primitive must be `exec-handler` or use the Rust SDK, 0.19.0 or later. See
[Durable subscriptions](durable-subscriptions.md) for how to write a worker.

```toml
[[handlers]]
name = "worker"
path = "./worker"
subscribes = ["task.requested"]
publishes = ["task.finished"]
restart = "on-failure"
durable = true
durable_ack_timeout_ms = 900000  # Above the slowest job
durable_max_deliveries = 3
```

| Field | Default | Description |
|-------|---------|-------------|
| `durable` | `false` | Hold each subscribed event until it is acknowledged |
| `durable_ack_timeout_ms` | `300000` | How long one delivery may go unacknowledged. At least 1 |
| `durable_max_deliveries` | `5` | Deliveries of one event before it becomes `system.dead.<name>`. At least 1 |
| `durable_retry_backoff_ms` | `1000` | Wait before the first redelivery. Doubles each time, up to one minute, or up to this value if it is larger |

A durable primitive must subscribe to at least one topic, and only to application
topics or `system.dead.*`. `emergent validate` warns when a tuning key is set
without `durable = true`, and when a durable primitive has `restart = "never"`,
because its events would then wait for the next engine start after a crash.

## Subscription Patterns

A subscription is either an exact message type or a prefix ending in a single
`*`:

```toml
subscribes = [
    "timer.tick",           # Exact match
    "system.started.*",     # Matches system.started.timer, system.started.filter, etc.
    "system.error.*",       # All error events
    "*",                    # Everything the engine publishes
]
```

The `*` must be the last character. `system.*.error` could never match, so the
engine refuses to start and names the primitive and the topic rather than
running a primitive that would receive nothing.

Overlapping entries deliver one copy each: a primitive subscribing to both
`timer.tick` and `timer.*` receives a single `timer.tick`.

Wildcard routing arrived from 0.14.0. On 0.10.10 and earlier a
subscription containing `*` was accepted and then never delivered, so configs
written for those releases name every type.

## Multi-Language Primitives

The engine spawns each primitive as a child process. The `path` field can point to a compiled binary, a language runtime, or any executable.

### Marketplace Primitives (exec)

```toml
[[handlers]]
name = "transform"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "input.event", "--publish-as", "output.event", "--", "jq", ".data"]
```

### Rust (compiled binary)

```toml
[[handlers]]
name = "filter"
path = "/home/user/my-project/target/release/filter"
```

### TypeScript (Deno)

```toml
[[sinks]]
name = "console_color"
path = "deno"
args = [
    "run",
    "--allow-env",
    "--allow-read",
    "--allow-write",
    "--allow-net=unix",
    "/home/user/my-project/console_color.ts"
]
```

### Python

```toml
# Using python3 directly
[[sources]]
name = "webhook"
path = "python3"
args = ["/home/user/my-project/webhook.py", "--port", "8008"]

# Using uv for dependency management
[[sources]]
name = "webhook"
path = "uv"
args = ["run", "--project", "/home/user/my-project", "python", "/home/user/my-project/webhook.py"]
```

### Go (compiled binary)

```toml
[[sources]]
name = "timer-go"
path = "./timer-go"
args = ["--interval", "3000"]
publishes = ["timer.tick"]
```

## Environment Variables

The engine sets these environment variables for each primitive:

| Variable | Description |
|----------|-------------|
| `EMERGENT_SOCKET` | Path to Unix socket for IPC |
| `EMERGENT_NAME` | Primitive's configured name |
| `EMERGENT_API_PORT` | HTTP API port for topology queries |
| `EMERGENT_PUBLISHES` | Comma-separated list of publish types from config |
| `EMERGENT_SUBSCRIBES` | Comma-separated list of subscribe types from config |
| `EMERGENT_DURABLE` | `true`, set only when the primitive has `durable = true` |

Additionally, the engine forwards the parent process's full environment to all child primitives. This is how secrets and configuration reach your tools.

## Startup Order

The engine starts primitives in this order:

1. **Sinks** -- started first so they are ready to receive messages
2. **Handlers** -- started next so they can process messages
3. **Sources** -- started last so they produce messages only when the pipeline is ready

Within each tier, primitives start in the order they appear in the configuration file. This matters when one primitive depends on another's `system.started.*` event -- the subscriber must appear before the publisher in the config.

From 0.14.0 the engine waits for a tier before starting the next one: it holds until every primitive in the tier that declares `subscribes` has reached it over IPC, then moves on. A primitive that declares no `subscribes`, every source among them, is never waited on. `startup_ready_timeout_ms` bounds the wait; at the deadline the engine logs a warning naming the primitives it never heard from and carries on, so one broken primitive cannot hang startup. A primitive that exits or fails during the wait releases its tier at once.

On 0.10.10 and earlier the engine slept a fixed 50 ms after each primitive and started the next tier regardless, so anything slower than that to subscribe missed the first events (Govcraft/emergent#66). That included every Deno and Python primitive on a cold start.

At shutdown, the order reverses: Sources stop first (no new messages), then Handlers drain, then Sinks consume remaining messages.

## System Events

The engine publishes lifecycle events:

| Event | When |
|-------|------|
| `system.started.<name>` | Primitive connected |
| `system.stopped.<name>` | Primitive disconnected |
| `system.error.<name>` | A primitive failed or the engine refused a named publish or subscribe. Check `payload.kind`. |
| `system.restarted.<name>` | Primitive respawned by its restart policy |
| `system.dead.<name>` | A durable primitive used up its deliveries of an event (from 0.19.0) |
| `system.shutdown.requested` | Shutdown requested -- cleanup window before teardown |
| `system.shutdown` | Graceful shutdown in progress (intercepted by SDK) |

Subscribe to monitor:

```toml
[[sinks]]
name = "monitor"
subscribes = ["system.started.*", "system.stopped.*", "system.error.*"]
```

## Disabling Primitives

Set `enabled = false` to disable without removing:

```toml
[[handlers]]
name = "enricher"
path = "/path/to/enricher"
enabled = false  # Temporarily disabled
subscribes = ["event.raw"]
publishes = ["event.enriched"]
```

## Secrets

Never hardcode tokens, keys, or credentials in TOML configuration files. The engine forwards the parent process's full environment to all child primitives, so shell variable expansion works inside `sh -c` commands:

```toml
[[sources]]
name = "slack-connect"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = [
    "--shell", "sh",
    "--command", "curl -s -X POST https://slack.com/api/apps.connections.open -H \"Authorization: Bearer $SLACK_APP_TOKEN\" | jq -c '{url: .url}'"
]
publishes = ["exec.output"]
```

Set secrets before starting the engine:

```bash
# Option 1: export directly
export SLACK_APP_TOKEN="xapp-..."
export SLACK_BOT_TOKEN="xoxb-..."
emergent --config ./emergent.toml

# Option 2: source a .env file (add .env to .gitignore)
source .env
emergent --config ./emergent.toml
```

### Production: systemd credentials

For unattended services on Linux, use `systemd-creds` to encrypt secrets to the machine's TPM or host key. Decrypted values exist only as files in a tmpfs mount scoped to the service lifetime -- they never appear in environment variables or on disk.

Encrypt each secret to a credential file:

```bash
# For user services (--user)
echo -n "xoxb-..." | systemd-creds encrypt --user --name=SLACK_BOT_TOKEN - ~/.config/emergent/secrets/slack-bot-token.cred
echo -n "xapp-..." | systemd-creds encrypt --user --name=SLACK_APP_TOKEN - ~/.config/emergent/secrets/slack-app-token.cred

# For system services (omit --user)
echo -n "xoxb-..." | systemd-creds encrypt --name=SLACK_BOT_TOKEN - /etc/emergent/secrets/slack-bot-token.cred
```

Load the credentials in your service unit:

```ini
[Service]
LoadCredentialEncrypted=SLACK_BOT_TOKEN:%h/.config/emergent/secrets/slack-bot-token.cred
LoadCredentialEncrypted=SLACK_APP_TOKEN:%h/.config/emergent/secrets/slack-app-token.cred
```

The engine forwards `$CREDENTIALS_DIRECTORY` to all child primitives. Read secrets from credential files in your TOML args using `$(cat ...)`:

```toml
args = [
    "--shell", "sh",
    "--command", "curl -s -X POST https://slack.com/api/apps.connections.open -H \"Authorization: Bearer $(cat $CREDENTIALS_DIRECTORY/SLACK_APP_TOKEN)\" | jq -c '{url: .url}'"
]
```

See [Local Deployment](local-deployment.md) for the complete systemd setup.

### Production: macOS Keychain

On macOS, store secrets in Keychain and retrieve them in shell commands:

```toml
args = ["--shell", "sh", "--command", "curl -s ... -H \"Authorization: Bearer $(security find-generic-password -s SLACK_BOT_TOKEN -w)\" ..."]
```

### Security considerations

- **Process environment**: Other users on a shared system can read process environment variables via `/proc/<pid>/environ`. On single-user machines this is not a concern.
- **Child inheritance**: All primitives in the pipeline inherit the engine's full environment. A compromised primitive could read any secret in the environment.
- **Shell history**: Use `source .env` rather than inline `export` to keep secrets out of shell history.

## Validation

The engine validates configuration at startup:

- All primitive names must be unique
- Every primitive name must start with a lowercase letter and use only `a-z`, `0-9`, `-`, `_`, at most 64 characters, because the engine builds `system.started.<name>` from it. On engine 0.10.10 and earlier this was not checked and an invalid name aborted the engine once that primitive started; from 0.14.0 the load fails with an error naming the primitive and the rule
- Paths must exist
- Every `subscribes` entry must be an exact message type or a prefix ending in a single trailing `*`. A wildcard anywhere else, such as `system.*.error`, is a load error (from 0.14.0)
- `restart` must be one of `never`, `on-failure` or `always` (from 0.14.0)
- Unknown keys are a load error that names the key and its table (from 0.14.0). That is what rejects `subscribes` on a source and `publishes` on a sink, since neither table has that key

- `[engine].requests_per_second` and `[engine].burst_size`, when present, must be integers from 1 through 4,294,967,295
- Every `[engine].replay_readers` entry must identify a distinct, enabled handler or sink with at least one exact application subscription and no wildcard or system subscriptions
- A durable primitive must subscribe to at least one topic, all of them application topics or `system.dead.*`, with a non-zero acknowledgement timeout and delivery limit (from 0.19.0)
- The IPC connection limit (`[engine].max_connections`, else acton's `ipc.toml`, else its default) must cover every enabled primitive plus 4 reserved connections (from 0.14.0)

Outside the replay reader requirement, `subscribes` and `publishes` may be empty or omitted. An empty `subscribes` on a handler or sink loads and receives nothing.

### Checking a config without starting it

`emergent validate` runs the same checks, through the same code, and reports every problem rather than stopping at the first. It spawns nothing and touches neither the socket nor the event store. It exits `0` when the engine would start and `1` when it would not.

```bash
emergent validate --config ./emergent.toml
emergent validate --config ./emergent.toml --json
emergent validate --config ./emergent.toml --json --skip-path-check
```

`--skip-path-check` leaves out the check that each enabled primitive's `path` exists, for a host (a CI job, a control plane) that validates configs for primitives installed somewhere else. `--json` prints one object on stdout:

```json
{
  "ok": false,
  "engine_version": "0.14.0",
  "errors": [
    {
      "code": "unknown_field",
      "message": "unknown field `publishes` (line 540, column 1)",
      "path": "sinks[0].publishes"
    }
  ],
  "warnings": []
}
```

`path` locates the problem in the file (`sinks[0]` is the first `[[sinks]]` table) and is omitted when there is nothing to point at. `code` is one of `config_not_found`, `read_error`, `parse_error`, `unknown_field`, `invalid_name`, `duplicate_name`, `invalid_restart_policy`, `invalid_subscription_topic`, `invalid_api_allowed_host`, `invalid_agent_identity`, `invalid_replay_reader`, `invalid_durable_subscription`, `path_not_found` and `connection_capacity` for errors, and `wire_format_ignored` and `durable_subscription_ineffective` for warnings. TOML parsing stops at the first unknown key or syntax error, so a file with several gets one of them reported per run; everything checked after parsing is reported in full.

When `[engine].max_connections` is absent, `validate` resolves the connection limit using the Acton IPC configuration on the host that runs it.

## Logging

A running engine logs to `~/.local/share/emergent/<engine.name>/emergent.log`. `--verbose` sends the same lines to the terminal instead. In a container, or under a supervisor that collects stdout, pass `--log-stdout` or set `EMERGENT_LOG_STDOUT=1` (also `true`, `yes`, `on`): the lines go to stdout, without colour codes unless stdout is a terminal, and no log file is written. `RUST_LOG` sets the level in every mode.
