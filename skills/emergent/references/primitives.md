# Marketplace Primitive Reference

Install with `emergent marketplace install <name>...` (accepts multiple names;
so does `remove`). Everything lands in `~/.local/share/emergent/primitives/bin/`.
From 0.14.0 the catalog is fetched over HTTPS from the
emergent-primitives release and cached, so `list` and `info` answer offline and
git is not needed; `--version X.Y.Z` installs from that release, reading its
manifest and its checksums. On 0.10.10 and earlier the engine cloned the
emergent-registry repository with git, and a pinned install asked the old
release for a filename only the current one has.

These primitives exist so that most topologies need no custom code at all. Before
writing a primitive with an SDK, check whether a composition of these expresses
the step. Usually it does.

Use the [complete flag index](marketplace.md) for the matching marketplace build. Engine and marketplace versions advance independently. Check the installed binary and its release when targeting earlier versions.

## Contents

- [exec-source](#exec-source-source)
- [exec-handler](#exec-handler-handler)
- [exec-sink](#exec-sink-sink)
- [http-source](#http-source-source)
- [websocket-handler](#websocket-handler-handler)
- [stream-runner](#stream-runner-handler)
- [tally-handler](#tally-handler-handler)
- [threshold-handler](#threshold-handler-handler)
- [Durable handlers](#durable-handlers)
- [llm-handler](#llm-handler-handler)
- [budget-handler](#budget-handler-handler)
- [sandbox-handler](#sandbox-handler-handler)
- [mcp-handler](#mcp-handler-handler)
- [mcp-server](#mcp-server-handler)
- [mcp-source](#mcp-source-source)
- [otel-source](#otel-source-source)
- [audit-sink](#audit-sink-sink)
- [cedar-handler](#cedar-handler-handler)
- [permission-handler](#permission-handler-handler)
- [prohibition-handler](#prohibition-handler-handler)
- [violation-handler](#violation-handler-handler)
- [obligation-handler](#obligation-handler-handler)
- [jev-handler](#jev-handler-handler)
- [sse-sink](#sse-sink-sink)
- [topology-viewer](#topology-viewer-sink)
- [Envelope environment variables](#envelope-environment-variables)
- [Primitive config fields](#primitive-config-fields)

---

## exec-source (Source)

Run any shell command, emit its output as events. Handles polling, one-shot
seeding, and timers.

```toml
[[sources]]
name = "ticker"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "date", "--interval", "3000"]
publishes = ["exec.output"]
```

**Flags**

| Flag | Meaning |
|---|---|
| `-c, --command <CMD>` | Command to execute (required) |
| `-a, --args <ARGS>` | One string of arguments. Split on whitespace with no quote handling, unless `--shell` is set, in which case `<shell> -c "<command> <args>"` runs |
| `-i, --interval <MS>` | Repeat interval; omit or 0 to run once. Runs never overlap, and a run that outlasts the interval is followed immediately by the next |
| `-s, --shell <SHELL>` | Shell to run through (`sh`, `bash`) |
| `-d, --working-dir <DIR>` | Working directory |
| `--correlate` | Mint one correlation ID at startup, stamp it on every published message |
| `--correlation-id <ID>` | Adopt an existing `cor_<uuid_v7>` instead (env: `EMERGENT_CORRELATION_ID`). Wins over `--correlate`. A malformed ID exits 1 before connecting |

Every flag except `--correlate` also reads an environment variable:
`EXEC_SOURCE_COMMAND`, `_ARGS`, `_INTERVAL`, `_WORKING_DIR`, `_SHELL`. Because
`--correlation-id` reads `EMERGENT_CORRELATION_ID`, a value already present in
the engine's own environment is adopted silently, even without `--correlate`.

From primitives 0.13.0 `--args "-h"` passes the flag to the executable.
Use `--args=-h` for compatibility with older versions.

Without `--shell`, `--command` is executed directly, so a pipe or a redirect in
it fails with "No such file or directory". Pass `--shell sh` for anything that
is more than a program name.

The command has to exit. `exec-source` collects all output and publishes after
the process ends, so a streaming command (`inotifywait -m`, `tail -f`) never
publishes. Poll on `--interval`, or write a small SDK source for a true stream.

**Publishes:** `exec.output` (stdout), `exec.error` (stderr), `exec.exit`

The three topics come from the `publishes` array in order, so
`publishes = ["invoice.listed", "invoice.list-failed", "invoice.list-done"]`
renames all three. There is no `--publish-as` flag; the config *is* the mapping.
Give each source its own topic names rather than letting several sources share
`exec.output`, which otherwise forces downstream handlers to disambiguate by
inspecting the payload.

**Payloads**, one shape per topic:

| Topic (position in `publishes`) | Published when | Payload |
|---|---|---|
| first, stdout | stdout is non-blank | `{"command", "stdout", "exit_code"}` |
| second, stderr | stderr is non-blank | `{"command", "stderr", "exit_code"}` |
| third, exit | always | `{"command", "exit_code"}` |

`command` is the bare `--command` value without `--args`. `exit_code` is `-1`
when the process was killed by a signal. A command that prints nothing publishes
only the exit event, so subscribe to the third topic when "it ran" matters.

**One execution publishes at most one stdout event.** `stdout` is a single
string holding all output, however many lines it has. Printing ten JSON objects
does not publish ten events. See "Turning a collection into events" in
`patterns.md`, because assuming otherwise is the most common way an otherwise
sound topology fails on its first run.

Set `unwrap_stdout = true` on a downstream handler or sink and the SDK extracts
and parses `.stdout` for you, removing the dedicated jq unwrap step.

`--correlate` is how a run gets an identity. Every `exec-handler` downstream
carries the ID forward, so the whole flow is one query against the event store's
`correlation_id` column, and shell steps can read it from
`EMERGENT_CORRELATION_ID`.

Scope matters: the ID is resolved **once at process startup**, not per message.
A one-shot source therefore gets one ID per run, which is what you want. An
`--interval` source stamps that same ID on every poll for its entire lifetime,
so `correlation_id` groups the poller, not the item. Key per-item joins on
something from the payload instead. See `patterns.md`, "Choosing the join key".

---

## exec-handler (Handler)

Pipe an event payload through any executable's stdin and publish its stdout as a
new event. This is the workhorse of idiomatic topologies.

```toml
[[handlers]]
name = "transform"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "input.topic", "--publish-as", "output.topic", "--", "jq", "-c", ". + {processed: true}"]
subscribes = ["input.topic"]
publishes = ["output.topic"]
```

**Flags**

| Flag | Meaning |
|---|---|
| `-s, --subscribe <TOPIC>` | Message type to subscribe to (required, repeatable) |
| `--publish-as <TOPIC>` | Message type for successful output (default `exec.output`) |
| `-e, --error-as <TOPIC>` | Message type for errors (default `exec.error`) |
| `-t, --timeout <MS>` | Per-execution timeout (default 30000). On expiry the command's whole process group gets SIGTERM |
| `--kill-grace-ms <MS>` | How long a timed-out command may run after SIGTERM before SIGKILL (default 5000) |
| `--max-concurrent <N>` | Commands running at once (default 1). At 1, strict arrival order. Above 1, outputs publish in completion order |
| `--silent-exit-codes <CODES>` | Comma-separated exit codes treated as a silent filter when stderr is blank (default none) |
| `-- <cmd> [args...]` | The command to run |

**The `publishes` array overrides the topic flags, by position.** The engine
passes the config's `publishes` to the primitive, and `publishes[0]` replaces
`--publish-as` while `publishes[1]` replaces `--error-as`. Always order it
`[success, error]`. Written the other way round, the topics swap silently.

**Exit-code semantics, which are the basis of several idioms:**

| Command result | Effect |
|---|---|
| exit 0, stdout non-empty | Publishes stdout as the success message |
| exit 0, stdout empty | Silent. Nothing published. |
| non-zero exit, code listed in `--silent-exit-codes`, stderr blank | Silent filter. Nothing published. |
| any other non-zero exit | Publishes the error message |
| timeout, or the command could not be spawned | Publishes the error message |

The exit-0-empty-stdout case is load-bearing, and it is the only silence you get
by default. `jq -c 'select(...)'` prints nothing and **exits 0** when its
predicate is false, which is what makes routers and filters zero-code. Do not
write `jq -e` in a router: it exits 4 on no output, which publishes an error
event unless you also pass `--silent-exit-codes 4`.

A non-zero exit is never silent by default, so a failure cannot vanish. That
matters for shell idioms: `[ cond ] && cmd` exits 1 when the condition is false,
which is an error event, not a filter. When a false condition is a normal
outcome, declare it: `--silent-exit-codes 1`.

**Error payload.** The inbound payload's fields are spread at the top level and a
reserved `error` object is added: `{"exit_code", "stderr", "command"}`. An
inbound payload that is not a JSON object is carried under `input` instead, and
an inbound key named `error` is overwritten. A timeout gives
`exit_code: null, stderr: "process timed out"`. Because the original fields
survive, a retry handler can republish the item from the error event alone.

**One execution publishes exactly one event.** stdout is parsed as a *single*
JSON value; if that parse fails it is wrapped as `{"output": "<all stdout>"}`.
So a command printing several JSON objects produces one event containing a
blob, not one event per object. `jq -c '.[] | ...'` and
`split("\n") | .[] | fromjson` look like fan-out and are not. To turn a
collection into per-item events, see "Turning a collection into events" in
`patterns.md`.

**Topic collision to avoid:** `--error-as` defaults to `exec.error`, which is
also the topic `exec-source` uses for stderr. Left at the default, two unrelated
failure meanings land on one topic and neither is declared in `publishes`. Give
handler errors a domain name (`--error-as invoice.extract-failed`) and declare
it.

Published messages, success and error alike, inherit the inbound
`correlation_id` and set `causation_id` to the message they came from, so
tracing works without any effort on your part.

A message is pulled only when a slot is free, so a slow command backpressures
the engine rather than queueing unboundedly inside the handler. On SIGTERM,
in-flight executions drain and publish before the handler disconnects.

A long `-t` value is the standard tell for a merged step. If you are reaching
for minutes, ask what events should be flowing during that time.

---

## exec-sink (Sink)

Pipe an event payload through an executable. Nothing is published; this is
fire-and-forget egress. The command's stdout and stderr are not captured: they
pass through to the engine's terminal or journal.

```toml
[[sinks]]
name = "printer"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "data.processed", "--", "jq", "."]
subscribes = ["data.processed"]
```

**Flags:** `-s, --subscribe <TOPIC>` (required, repeatable),
`-t, --timeout <MS>` (30000), `--kill-grace-ms <MS>` (5000),
`--max-concurrent <N>` (1), `--silent-exit-codes <CODES>`, `-- <cmd> [args...]`

A failing command publishes nothing. The sink writes
`exec-sink: <cmd>: exit code N (caused by <message id>)` to its stderr and moves
on, and codes listed in `--silent-exit-codes` are not reported at all. If a
failed delivery must be reactable, use an `exec-handler` instead and route its
error topic.

Common uses that replace dedicated primitives entirely:

```bash
exec-sink -s timer.tick   -- jq .                                   # console
exec-sink -s alert.fired  -- curl -s -X POST -d @- https://hooks…   # webhook
exec-sink -s data.done    -- tee -a /var/log/events.jsonl           # file log
```

stdin carries only the payload. When a sink needs to know which topic fired
(for example when fanning several topics into one forwarder), read
`$EMERGENT_MESSAGE_TYPE`. See "Envelope environment variables" below.

---

## http-source (Source)

Receive HTTP requests as events. Every method is accepted, not only POST.

```toml
[[sources]]
name = "webhook"
path = "~/.local/share/emergent/primitives/bin/http-source"
args = ["--port", "8080"]
publishes = ["http.request"]
```

**Flags:** `-p, --port <PORT>` (8080), `--host <HOST>` (`127.0.0.1` from
primitives 0.12.0, `0.0.0.0` on 0.11.0 and earlier; pass `0.0.0.0` only when the
caller is remote), `--path <PATH>` (`/`),
`--secret <SECRET>` for signature validation. Each reads an environment
variable: `HTTP_SOURCE_PORT`, `HTTP_SOURCE_HOST`, `HTTP_SOURCE_PATH`,
`HTTP_SOURCE_SECRET`. Prefer the variable for the secret so it stays out of
`emergent.toml`. From primitives 0.12.0 there is also `--trust-forwarded-for`
(off), described below.

`--path` is an exact axum route, not a prefix: `--path /inject` answers
`/inject` and returns `404` for `/inject/extra`. Captures use braces,
`/hook/{id}` or a final `/files/{*rest}`, and the published `path` is the
concrete requested path. From primitives 0.12.0 an invalid value (no leading
`/`, the old `:id` or `*rest` syntax, a wildcard that is not last) prints one
line naming the value and the rule and exits 1. On 0.11.0 and earlier the same
value panics at startup, which the engine reports as exit status 101. A `?` or
`#` in the literal part of the path is refused the same way after 0.11.0,
because the query string is never part of the route (it is published in the
`query` field) and a fragment never reaches the server; on 0.11.0 and earlier
such a route loads, reports `running`, and answers `404` to everything.

The same refusal covers literal text a request can only carry percent-encoded:
a space, a control character, `<`, `>`, a backtick, or anything non-ASCII. The
router compares the route with the request path as it arrived, so write the
encoded form the client sends, `--path /hook%20with%20space` or
`--path /h%C3%BCk`; the error line prints that spelling for you. Escapes match
byte for byte (`%C3%BC` is not `%c3%bc`), so when clients may differ use a
capture (`/hook/{name}`) and compare the published `path` downstream. Capture
names are never part of a request and may be written as you like.

With a secret set, a request must carry an `X-Signature` header holding the hex
HMAC-SHA256 of the raw body, with an optional `sha256=` prefix. A missing or
wrong signature gets `401`. A published request gets `202`.

**Publishes:** the first entry of `publishes` (default `http.request`) with
`{"method", "path", "query", "headers", "body", "remote_addr"}`. `body` is the
parsed JSON, or the raw body as a string when it is not JSON.

- On primitives 0.11.0 and earlier `path` is always `"/"`, `remote_addr` is
  always `null` and there is no `query`, so do not route on any of them.
- After 0.11.0 `path` is the requested path without the query string, so
  `select(.path == "/inject")` is a stable route. `query` is the raw, undecoded
  query string, or `null`. `remote_addr` is the IP of the socket peer, with no
  port.

`remote_addr` ignores `X-Forwarded-For` by default, because a direct caller can
write anything in that header. Pass `--trust-forwarded-for` only when the source
sits behind a reverse proxy that overwrites the header; the leftmost hop is then
reported, and a malformed header falls back to the socket peer. On a directly
exposed port the flag lets every caller name itself, so leave it off.

The request body never becomes an event of its own type. It arrives nested under
`.body`, with no `correlation_id` and no `causation_id`, so the first handler
downstream is normally a `jq -c .body` unwrap.

Beyond real webhooks, an `http-source` is the standard way to make a topology
injectable: you can POST any event into it by hand, which is exactly what the
injection test in Gate 2 asks for.

---

## websocket-handler (Handler)

Bidirectional WebSocket bridge. Inert until it receives a connect message, which
means the connection itself is event-driven rather than configured.

```toml
[[handlers]]
name = "ws"
path = "~/.local/share/emergent/primitives/bin/websocket-handler"
args = ["--prefix", "ws"]
subscribes = ["ws.connect", "ws.send", "ws.disconnect"]
publishes = ["ws.connected", "ws.frame", "ws.closed", "ws.disconnected", "ws.error"]
```

Use `--prefix <PREFIX>` to change the fallback topic prefix (default `ws`).
Set `--chunk-ms` to batch inbound messages into an indexed stream.

**Subscribes:** `{prefix}.connect` (payload `{url}`), `{prefix}.send`,
`{prefix}.disconnect`

**Publishes:**

| Topic | Payload |
|---|---|
| `{prefix}.connected` | `{url}` |
| `{prefix}.frame` | `{data}`. A text frame is JSON-parsed, falling back to the raw string. A binary frame is base64 from primitives 0.12.0; on 0.11.0 and earlier it arrived as the literal string `[object Blob]` |
| `{prefix}.closed` | The handler was asked to end the connection. Payload below |
| `{prefix}.disconnected` | The connection ended and nobody asked. From primitives 0.12.0 only. Payload below |
| `{prefix}.error` | `{url, error}`. Diagnostic, never terminal |

From primitives 0.12.0 every connection publishes exactly one terminal event,
decided by intent rather than by close code:

| Event | `cause` | Reconnect? |
|---|---|---|
| `{prefix}.closed` | `disconnect` (a disconnect message), `reconnect` (a newer connect replaced it), `shutdown` (the handler is stopping) | No |
| `{prefix}.disconnected` | `remote_close` (the peer sent a close frame), `connection_lost` (dropped with no close frame), `connect_failed` (never opened), `idle_timeout` (inbound messages stopped) | Yes, if you want it back |

Both carry `{url, code, reason, was_clean, cause, opened, error}`. An ending
with no close frame is always `code` 1006. `opened` is false when the
connection failed before it was established. `error` is the first socket error
seen, or null.

For a feed with a regular application heartbeat, set `--idle-timeout-ms`
above its longest expected gap. For example, use `45000` for a feed that
sends a message every 15 seconds. The clock starts when the socket opens.
Each inbound text or binary message resets it, even during batching.
Outbound writes and protocol pings and pongs do not reset it. Expiry emits
`{prefix}.disconnected` with cause `idle_timeout`. Omit the flag for a feed
that can legitimately stay quiet. The timeout defaults to disabled and
requires marketplace 0.17.0 or later.

To reconnect, subscribe to `{prefix}.disconnected` and publish
`{prefix}.connect` after a delay. Limit retries for repeated refusals.
Keep `{prefix}.error` for diagnostics so a failure that produces both events
triggers only one retry.

On 0.11.0 and earlier there is no `disconnected`: `closed` carried only
`{url, code, reason}` and covered remote closes too, a handler shutdown
published nothing, and a connect while connected published `closed` with the
new URL and orphaned the new socket. Do not build reconnection on those
versions.

Topic names are resolved by suffix (`.connect`, `.send`, `.frame`, and so on)
from the config's `subscribes` and `publishes`, falling back to `--prefix`, so
the config wins over the flag. A topology that declares `slack.closed` and no
`disconnected` type gets `slack.disconnected`, which nothing routes until you
declare and subscribe to it. One connection at a time: a new connect closes the
old one. A send with no open socket publishes an error event, and a non-string
send payload is JSON-stringified. Every event of a connection carries the
connect message's id as `causation_id` but does **not** propagate
`correlation_id`, so carry a key in the payload if you need to trace across the
bridge.

With `--chunk-ms 50` (range 1 to 60000), each opened connection publishes an SDK stream on the frame topic. Read `payload.frames` in arrival order. A JSON array frame is a single element. The first frame starts the interval. Batches can flush early at 1024 frames or 1 MiB. A replacement connection gets a fresh stream ID. Handle interrupted streams and reconnect on the ordinary disconnect event. For paced collections use the handler below.

## stream-runner (Handler)

Use this for paced collection processing. For partial output from a single
operation, see [progressive output](patterns.md#progressive-output).

Emit a JSON collection one item at a time, waiting for a downstream ack before
advancing. This is how a batch payload becomes a paced stream without a sleep
anywhere.

```toml
[[handlers]]
name = "streamer"
path = "~/.local/share/emergent/primitives/bin/stream-runner"
args = ["--load-topic", "batch.load", "--publish-as", "work.item",
        "--ack-topic", "work.done", "--end-topic", "batch.complete",
        "--items-key", "items"]
subscribes = ["batch.load", "work.done"]
publishes = ["work.item", "batch.complete"]
```

As with `exec-handler`, the `publishes` array overrides the topic flags by
position: keep it `[item, end]`, or from primitives 0.12.0
`[item, end, rejected, timed out]`.

**Flags**

| Flag | Default | Meaning |
|---|---|---|
| `--load-topic` | `stream.load` | Event carrying the collection |
| `--publish-as` | `stream.item` | Topic for each item |
| `--ack-topic` | `stream.ack` | Topic that advances the stream |
| `--end-topic` | `stream.end` | Published when exhausted, payload `{"count": N}` |
| `--items-key` | `items` | Object key holding the array (ignored for a bare array) |
| `--rejected-topic` | `stream.rejected` | After 0.11.0. Published when a load is dropped |
| `--timed-out-topic` | `stream.item-timed-out` | After 0.11.0. Published when an ack does not arrive in time |
| `--ack-key` | unset | After 0.11.0. Field that must agree between an item and its ack |
| `--ack-timeout-ms` | unset | After 0.11.0. How long an item may wait for its ack |
| `--on-timeout` | `skip` | After 0.11.0. `skip` the item or `end` the run; needs `--ack-timeout-ms` |

This is **the splitter**: the one marketplace primitive that turns a collection
into per-item events. It is also the pacing mechanism, because those are the
same behavior: one item in flight until the ack fires.

What to design around depends on the version, because through primitives
0.11.0 every one of these failures was silent.

- **One collection at a time.** A `load` arriving while a stream is still
  running is dropped, not queued. With an interval source, gate the poll on the
  end topic or size the interval so a batch drains first. On 0.11.0 and earlier
  the drop is only logged at `RUST_LOG=warn` or lower, so by default it is
  silent. After 0.11.0 it is published on the rejected topic with
  `reason: "busy"` and the dropped load intact under `.payload`. Do not wire
  that straight back to the load topic: the stream is still busy and the
  rejection would loop. Park it and replay it on the end event.
- **A malformed load.** A payload missing `--items-key`, or whose key is not an
  array, publishes nothing on 0.11.0 and earlier. After 0.11.0 it is published
  on the rejected topic with `reason: "bad_shape"`, and a raw `exec-source`
  envelope gets a `hint` to unwrap it first. An empty collection publishes the
  end event with `count: 0` immediately on every version.
- **Acks and items.** Without `--ack-key`, any message on the ack topic advances
  the stream, so a duplicate or late ack puts two items in flight; make sure
  exactly one ack fires per item across all paths. After 0.11.0,
  `--ack-key <field>` advances only when `ack[field]` equals the same field on
  the item in flight. The field must be present and non-null on both sides, so
  a collection of bare strings cannot use it. A mismatched ack is logged at WARN
  and not published.
- **A missing ack.** On 0.11.0 and earlier it stalls the stream until restart,
  and every later load is dropped too, so the ack topic must be published on the
  failure path as well as the success path. After 0.11.0, `--ack-timeout-ms`
  bounds the wait: the item is published on the timed-out topic under `.item`,
  and `--on-timeout` either skips it or ends the run with `incomplete: true`.
  Pair it with `--ack-key`, or an ack that arrives after its item timed out
  advances the stream a second time.

After 0.11.0 the end event is
`{"count", "total", "timed_out", "incomplete"}`; `count` and `total` differ only
when a run ended early. Route the rejected and timed-out topics with `jq`
selectors on `.reason`, the same way `jev-handler` error kinds are routed.

The ack topic is normally the downstream stage's own output, so consumption rate
sets the pace. The load message's `correlation_id` is replayed onto every item
and onto the end event, and each carries `causation_id` of the load message, because acks are separate messages and cannot be trusted
to carry it.

Use this when the consumer is the bottleneck (rate-limited APIs, LLM calls). Use
plain fan-out when it is not.

---

## tally-handler (Handler)

Use this for a live count across topics with no expected number of
responses. Marketplace 0.18.0 adds the handler. Engine 0.18.0 supplies
the correlation ID on refused publishes.

```toml
[[handlers]]
name = "count-run"
path = "~/.local/share/emergent/primitives/bin/tally-handler"
args = [
  "-s", "action.proposed", "-s", "authorization.*",
  "-s", "system.error.*", "-s", "action.observed",
  "--count-by", ".kind", "--count-by", ".operation",
  "--idle-ms", "750", "--error-as", "tally.error"
]
subscribes = ["action.proposed", "authorization.*", "system.error.*", "action.observed"]
publishes = ["tally.closed", "tally.error"]
```

The summary contains `tally.key` (an array), `counts` by topic, optional
`breakdown` rows with ordered field values, `first_ms`, `last_ms`,
`skipped` and `reason`. Route `tally.error` to the same observer as
`tally.closed`. Only a report with `kind=rejection` and `operation=publish`
counts as a refused publish. Keep verdicts in a separate subscriber.

Repeat `--key` to group on payload paths instead of the envelope correlation
ID. Choose `--idle-ms` for a quiet interval or `--close-on` for an exact
subscribed topic, optionally with `--grace-ms` for delayed reports.
Shutdown flushes open groups while connected. Recently closed keys produce
a late diagnostic until expiry or eviction. State is local to one process.
Use the event store to reconcile gaps. System topics cannot replay over IPC.

---

## threshold-handler (Handler)

Use a sliding window to report the instant a count crosses a threshold.
For example, publish `traffic.surged` when at least five different clients
report errors on the same endpoint in ten seconds and the count is at least
twice that of the preceding ten seconds. This requires marketplace 0.17.0
or later.

```toml
[[handlers]]
name = "detect-surge"
path = "~/.local/share/emergent/primitives/bin/threshold-handler"
args = ["-s", "traffic.observed", "--key", ".endpoint", "--item-key", ".client",
        "--window-ms", "10000", "--min-count", "5", "--growth-factor", "2",
        "--publish-as", "traffic.surged"]
subscribes = ["traffic.observed"]
publishes = ["traffic.surged", "handler.error"]
```

Both windows use processing time. An empty previous window still requires
the minimum count. A crossing can occur during silence when the earlier
count falls. Read `threshold.key`, `threshold.current` and
`threshold.previous` on the output. The handler emits once when the
condition becomes true and re-arms when it becomes false. Use a separate
`once-handler` for a longer cooldown.

Repeat `--key` for a composite key. Omit `--item-key` to count every item.
An ordinary payload can be one item or an array. Use `--items .frames`
for a nested array. To consume indexed SDK streams, set
`--stream-timeout-ms` and route `handler.error` to an observer. A gap
resets the affected stream. Windows live in memory and restart empty.

---

## Durable handlers

From primitives 0.13.0, install with
`emergent marketplace install join-handler timer-handler once-handler`.
Each instance uses a dedicated SQLite file. Use `--state` for an explicit
location, especially with containers. With automatic sockets the default is
`$XDG_STATE_HOME/emergent/<engine>/<primitive>.db`, with the state root
defaulting to `~/.local/state`. Keep input and output topics disjoint.
Declare every control topic and output, including `handler.error` or the
configured `--error-as`. Use `--changed-as` to observe intermediate changes.

Repeat `--key` for ordered payload components such as `.run_id` and
`.stage_id`. The path syntax supports fields and array indices. Missing,
null and nonscalar components go to the error topic. Outputs preserve
correlation, identify the triggering message as their cause and replace
the corresponding `join`, `timer` or `once` object in the payload.

## join-handler (Handler)

Repeat `-s` for items. Choose `--expect`, `--expect-field` or `--arm-on` with `--expect-items-field` and `--item-key`. Set `--timeout-ms`. `--publish-as` for complete sets, `--timeout-as` for partials. `--late-as` and `--conflict-as` default to the error topic.

## timer-handler (Handler)

`--arm-on`, optional `--reset-on` and `--cancel-on`. Choose `--delay-ms`, `--delay-field` or Unix milliseconds via `--at-field`. `--publish-as` carries the arming payload. Overdue timers fire with `timer.late` on restart unless `--on-missed drop` is set. Use `--late-as` for controls after firing.

## once-handler (Handler)

Repeat `-s` for candidates. Set `--ttl-ms` from first occurrence. Zero retains until `--forget-on` or LRU eviction at `--max-keys` (default 100000). `--publish-as` receives first occurrences. `--duplicate-as` optionally reports repeats.

A committed output can replay with the same message ID after a lost
acknowledgment. Retain an idempotency key at the destination for actions
that must never run twice.

---

## llm-handler (Handler)

Run one inference per event. Supply `--model` and `-s llm.requested`. Ollama is the default. OpenAI and Anthropic use `OPENAI_API_KEY` and `ANTHROPIC_API_KEY` respectively. For `openai-compatible` supply a trusted `--base-url` with the API prefix and optional `LLM_API_KEY`. Defaults are 4096 tokens, 120000 ms and one concurrent request.

Send either `prompt` or nonempty `messages`. Optional `tools` use `{name,description,input_schema}`. `tool_choice` accepts `auto`, `any`, `none` or `{"tool":"name"}`. Sampling is provider dependent. `context` and upstream `budget` stay outside the provider request. Declare completion, error, then optional text stream in order. The declarations override output flags. With `--stream-as llm.tokens`, chunks carry `{"text":"..."}`. Match `stream_id` on the terminal outcome. Tool-only responses can have no text.

`llm.completed` carries `provider`, `model`, `text`, `stop_reason`, `tool_calls`, `usage` and any context. Each proposal is `{id,name,arguments}`. Usage reports input, output, cache read and cache creation tokens. `llm.error` carries `error.{kind,message,retryable}` and optional status and retry delay. There is no automatic retry. See [bounded feedback](agents.md#tool-calls-and-bounded-feedback).

## budget-handler (Handler)

Meter one model and provider per instance. Choose trusted keys such as `--key .context.account` and declare `budget.requested` and `llm.completed`. Use `--provider`, `--model`, `--limit-usd`, `--input-per-mtok` and `--output-per-mtok`. Rates are USD per million tokens. Cache rates default to the input rate. Use a private SQLite file per instance.

The default outputs are `llm.requested`, `budget.denied`, `budget.recorded` and `handler.error`. The original payload gains a replacement `budget` object. Decisions include `spent_microusd`, `limit_microusd` and `incomplete`. Usage updates add `cost_microusd`, `warning` and `exceeded`. Send every completion back for accounting. Incomplete ledgers block admission. Admission reserves no money, so concurrent calls may overspend. Replays of the same message ID cannot double-charge a ledger. New rates, provider, model or key paths require new state.

## sandbox-handler (Handler)

Bind one trusted executable and fixed arguments at startup, for example `-s echo.requested --tool echo -- /bin/cat`. Send `{"id":"c1","name":"echo","arguments":{"text":"hello"}}` with optional `context` only. The exact tool name must match. The child receives the arguments object on stdin and must print one JSON value. The first two output declarations override the defaults `sandbox.completed` and `sandbox.error`. Expect `{id,name,result,context?}` or a non-retryable `error` instead of `result`.

Calls run serially in fresh temporary directories. The default timeout is 30000 ms and maximum stdout is 1 MiB. Linux requires sandbox enforcement. macOS lacks those Linux filesystem and syscall restrictions. Network access remains possible. Use trusted binaries and pass untrusted arguments as data.

## mcp-handler (Handler)

Configure a trusted stdio server with `--command` and repeated `--arg`, or a streamable HTTP server with `--url` and optional `--auth-token-env`. Repeat `--allow-tool` for exact names. The stdio child inherits the handler environment. Use `-s mcp.requested` and declare success and failure in order, normally `mcp.completed` and `mcp.error`.

Send `{"operation":"list_tools"}` to discover allowed `tools`. For execution use the same single-call shape as sandbox-handler. Each call opens a fresh session. A successful call echoes ID, name and context with `content` and optional `structured_content`. On failure inspect `error.kind`. Calls are serial with a default 60000 ms deadline. Check for effects before retrying. Allowlisting a tool name leaves argument validation to the workflow and server.

## mcp-server (Handler)

Use engine and marketplace 0.17.0 or later. Grant the handler access with
`[engine].replay_readers`. Run
the handler under Emergent and attach each local MCP client through the
same binary in stdio mode. Replace both paths and the principal below.

```toml
[engine]
enforce_declarations = "strict"
authenticate_connections = "strict"
replay_readers = ["bridge"]

[[handlers]]
name = "bridge"
path = "/opt/emergent/bin/mcp-server"
args = [
    "--socket", "/home/alex/.local/state/emergent-mcp/bridge.sock",
    "--principal", 'Agent::"reviewer"',
]
subscribes = ["triage.confident", "authorization.granted"]
publishes = [
    "action.proposed", "agent.subscribed", "agent.unsubscribed",
    "agent.delivered", "agent.disconnected",
]
```

Give the client `/opt/emergent/bin/mcp-server --stdio --socket /home/alex/.local/state/emergent-mcp/bridge.sock`.
Keep the directory private (0700). The same OS user can act as the assigned
principal. Give each independent client its own optional `--checkpoint` file.
A resubscription with the same topic and arguments can then recover events
after a session ends. Reconcile `truncated: true` against authoritative state.

Only declare post-policy topics. Every retained payload on them is readable
with `get_event`, even if the client subscribed with a restrictive filter.
Use `events/stream` with `{"name":"triage.confident","arguments":{"fields":{"urgent":true,"/sender/domain":"client.test"}}}`.
The server also accepts an exact `correlation_id` in `arguments`. Each
notification gives the message ID and provenance. Treat fetched data as
untrusted. `trace` follows visible causation links.

`propose_action` accepts `action`, `resource`, optional `parameters` and an
optional visible message ID as `in_reply_to`. Keep authorization and execution
in separate handlers. `agent.delivered` can open a duty keyed by `.case`, the
event ID. Deduplicate deliveries with `once-handler` keyed by `.case`
and `.principal` before opening one duty per principal. Fulfill it only
with independent evidence linked to that case. A late or missed response
can trigger a second reviewer through `timer-handler`.

## otel-source (Source)

Receive OTLP/HTTP exports on loopback. This is an input for workflow
decisions. Use an OpenTelemetry collector for full telemetry storage.
Accept JSON or Protobuf with optional gzip at `/v1/logs`, `/v1/traces`
and `/v1/metrics`. A record, span or data point yields one message.

```toml
[[sources]]
name = "telemetry"
path = "~/.local/share/emergent/primitives/bin/otel-source"
args = [
    "--bearer-token-env", "AGENT_OTLP_TOKEN",
    "--attribute", "event.name", "--attribute", "tool_name",
    "--attribute", "tool_use_id", "--attribute", "success",
    "--resource-attribute", "service.name",
]
publishes = ["otel.log", "otel.span", "otel.metric"]
```

Supply the secret in the environment. The default endpoint is
`http://127.0.0.1:4318`. Set `--log-as`, `--span-as` or `--metric-as`
together with the corresponding publication declaration. No attributes
pass by default. Names and units can contain sensitive data. Treat them
as untrusted. Log bodies never pass through.

For Claude Code, select `.name == "tool_result"`. Check
`.attributes.success` for both strings and booleans. Deduplicate by
`.attributes.tool_use_id`. Correlate with a trusted receipt before
fulfilling a duty. Expose only a downstream decision to an MCP client.

## mcp-source (Source)

Use one source per event and filter with marketplace 0.17.0 or later.
The peer must advertise the SEP-3415
Events extension on MCP 2026-07-28. Run `mcp-source --list-events` with the
server options to see names, schemas and delivery modes before starting the
engine. Keep the server, filter, credentials and topics under operator
control. For tools use [mcp-handler](#mcp-handler-handler).

```toml
[[sources]]
name = "docs_issues"
path = "~/.local/share/emergent/primitives/bin/mcp-source"
args = [
    "--url", "https://tracker.example.org/mcp", "--auth-token-env", "TRACKER_TOKEN",
    "--event", "issue.opened", "--arguments", '{"project":"docs"}',
    "--mode", "auto", "--cursor-file", "./docs-issues.cursor",
]
publishes = ["tracker.opened", "tracker.gap", "tracker.error"]
```

Declare event, gap and failure topics in that order. The defaults are
`mcp.event`, `mcp.gap` and `mcp.error`. An event carries `name`, `event_id`,
`timestamp`, untrusted `data` and optionally `cursor` and `_meta`. Deduplicate
side effects by source and `event_id`. A gap carries `name` and `truncated: true`.
Reconcile with authoritative state. An error carries `name`, a safe `error`
category and `retryable`. Terminal failures stop the source.

Select `push` or `poll` explicitly, or use `auto` to prefer push. For local
stdio replace the URL and token options with `--command` and repeated
`--arg=VALUE`. Only use trusted executables. Use a separate private cursor
file per source to resume across restarts. Sources without replay can lose
events while disconnected.

For `--mode webhook`, use an authenticated MCP server and add
`--webhook-url https://hooks.example.org/issues` and
`--webhook-listen 127.0.0.1:9081`. Forward that exact path through a TLS proxy
without changing headers or body. The source generates the signing key,
verifies Standard Webhooks v1 signatures and renews the grant. It waits
for broker acknowledgment before accepting delivery. Downstream work can
still fail. Protect payloads in the engine event store.

## audit-sink (Sink)

Set `--path` to a private JSONL file and repeat `-s` for each recorded topic. Match the sink declaration. The sink syncs a hash chain of redacted envelopes. Extend recursive, case-insensitive substring redaction with `--redact-key`. The defaults also hide `input_tokens`. Free text can still contain sensitive data. Sink redaction leaves the engine event store unchanged.

Keep the file and its `.trail` identity together. Run `audit-sink --path events.jsonl --verify` on a stopped trail or consistent snapshot. Success reports `trail_id`, `sequence`, `entries` and `hash`. Keep trusted heads elsewhere to detect truncation or wholesale replacement.

## Assessment payloads

The following five handlers use a common scope. The example uses `case` as a business key.

```json
{"case":"daily-1","principal":"Agent::\"editor\"","action":"Action::\"publish\"","resource":"Report::\"daily\"","context":{"embargo":true}}
```

Use exact, nonempty scope strings and an optional object of context facts. Preserve the original payload and reserve `assessment` for findings. Successful assessments include `kind`, `verdict` and `source`. The stateless handlers report the matching `rules` and loaded configuration `revision`. Separate inputs from outputs and declare `handler.error` or its override. Configuration errors stop startup. Invalid requests cannot grant access. See [composition and evidence](agents.md#independent-assessments).

## cedar-handler (Handler)

Use `-s action.proposed --policies access.cedar --schema access.cedarschema --entities entities.json`. Provide static Cedar policies, a human-readable schema and a JSON entity set. Both principal and resource must exist. Use canonical Cedar IDs and context matching the action schema. The handler validates policies strictly at startup and rejects unlinked templates.

`authorization.granted` has verdict `granted` and reason `permit`. `authorization.denied` has verdict `denied` and reason `forbid` or `default_deny`. An evaluation error goes to the error topic even when another policy grants access. Keep authorization and normative results separate.

## Permission and prohibition rules

Load the same JSON array with `--norms norms.json` in the three rule handlers. Each rule has a unique name, a single effect and exact scope. All `when` fields must equal the corresponding context values. Conditions support strings, booleans and signed 64-bit integers. Missing or mistyped facts on a relevant rule route to error. Matches retain file order.

```json
[
  {"name":"mandate","effect":"permit","principal":"Agent::\"editor\"","action":"Action::\"publish\"","resource":"Report::\"daily\""},
  {"name":"embargo","effect":"forbid","principal":"Agent::\"editor\"","action":"Action::\"publish\"","resource":"Report::\"daily\"","when":{"embargo":true}}
]
```

## permission-handler (Handler)

Use `-s action.proposed --norms norms.json --publish-as permission.assessed`. Reports `permitted` for matching `permit` rules and `no_match` otherwise. A positive result can coexist with a prohibition.

## prohibition-handler (Handler)

Use `-s action.proposed --norms norms.json --publish-as prohibition.assessed`. Reports `forbidden` for matching `forbid` rules and `no_match` otherwise. An unmatched rule grants no permission.

## violation-handler (Handler)

Use `-s action.observed --norms norms.json --publish-as prohibition.violated`. Subscribe only to trusted observations. Match facts at the time of the act against the appropriate rule revision. Each matching observation emits one `violated` finding listing all applicable prohibitions. Unmatched observations produce no finding. Deduplicate evidence separately.

## obligation-handler (Handler)

```toml
[[handlers]]
name = "publication-duty"
path = "~/.local/share/emergent/primitives/bin/obligation-handler"
args = ["--key", ".case", "--state", "./publication.db", "--within-ms", "3000",
        "--open-on", "duty.assigned", "--check-on", "action.proposed",
        "--fulfill-on", "action.observed", "--release-on", "duty.waived"]
subscribes = ["duty.assigned", "action.proposed", "action.observed", "duty.waived"]
publishes = ["obligation.opened", "obligation.assessed", "obligation.fulfilled",
             "obligation.violated", "obligation.late", "obligation.released", "handler.error"]
```

The durable key includes principal, action and resource automatically. Opening records `required` and `due_ms`. The optional check returns the status or `no_match` without changing it. On-time evidence or an authorized waiver closes the duty as `fulfilled` or `released`. Only declare assessment and release outputs when the corresponding inputs are configured.

Deadlines use processing time and run before inputs at the same millisecond. Expiry emits `obligation.violated` with `overdue` and `on_restart`. Later evidence emits `obligation.late` and preserves the missed deadline. Closed keys and receipts persist. Use a new key per duty and a private database per instance. An unmatched completion or duplicate assignment under a different message ID is an error.

## jev-handler (Handler)

Ask [TypeSafe System One](https://docs.typesafe.ai) (the Jev model) a fixed set
of typed questions about every payload and publish the answers with calibrated
confidence. One API call per message, typically well under a second. This is the
judge to reach for when the judgment is a yes/no, a pick from a known set, or a
position on a rubric, and volume or latency rules out an LLM call per event.

```toml
[[handlers]]
name = "judge-message"
path = "~/.local/share/emergent/primitives/bin/jev-handler"
args = ["-s", "mail.fetched", "--questions", "./questions.toml",
        "--state-pointer", "/mail",
        "--publish-as", "mail.judged", "-e", "mail.judge-failed",
        "--max-concurrent", "4"]
subscribes = ["mail.fetched"]
publishes = ["mail.judged", "mail.judge-failed"]
```

**Flags**

| Flag | Default | Meaning |
|---|---|---|
| `-s, --subscribe` | required | Message types to judge (repeatable) |
| `--questions` | required | `.toml` or `.json` questions file, read once at startup |
| `--publish-as` | `jev.answered` | Topic for an answered message |
| `-e, --error-as` | `jev.error` | Topic for a failed message |
| `--state-pointer` | whole payload | JSON pointer to the slice of the payload the model reads |
| `--model` | `jev-latest` | Alias or pinned id. Pin it in production so thresholds do not move under you |
| `--max-concurrent` | `1` | Messages in flight. A message in retry backoff holds its slot |
| `-t, --timeout` | `120000` | Whole-message budget in ms, retries included |
| `--request-timeout` | `30000` | Single HTTP attempt in ms |
| `--max-attempts` | `4` | Attempts per message. `429`, `5xx`, and transport failures retry; any other `4xx` is fatal on the first attempt |
| `--retry-base-ms` | `500` | First backoff step, doubled per attempt, with up to 25% jitter subtracted |
| `--retry-max-delay-ms` | `30000` | Ceiling on a computed backoff |
| `--max-retry-after-ms` | `60000` | Ceiling on a server-supplied `Retry-After` |
| `--endpoint` | `https://api.typesafe.ai/v1/systemone` | Evaluation endpoint |

The API key comes from the `TYPESAFE_API_KEY` environment variable and nowhere
else. Let the primitive inherit it from the engine's environment; do not write it
into an `env` table in `emergent.toml`.

**The questions file.** The table name is the question id and becomes the answer
key, so a router can write `.answers.<id>`:

```toml
[questions.unwanted]          # noul: yes/no. criteria optional, keys "true"/"false" only
type = "noul"
instructions = "Is this message unsolicited?"

[questions.kind]              # choice: at least 2 options (the API caps it at 255). criteria required
type = "choice"
instructions = "What kind of message is this?"
criteria = { phish = "Credential theft under a false identity.", vendor_notice = "An operational notice from a service already in use.", other = "None of the above." }

[questions.pressure]          # score: ordered rubric, 2+ levels. criteria required
type = "score"
instructions = "How much time pressure does the message apply?"
criteria = ["None.", "A soft deadline.", "Act now or lose access."]
```

Ids must match `[A-Za-z_][A-Za-z0-9_]*`, unknown keys are rejected, and score
levels must be distinct. The model never sees the ids; all meaning lives in
`instructions` and `criteria`. The file is validated before the engine connection, so a typo stops
the process at startup rather than producing a handler that looks healthy.
Always give a choice an explicit none-of-the-above option, or the model is
forced to pick a wrong one with confidence.

**Payloads**

```json
{"input": {"...": "the inbound payload, nested"},
 "answers": {
   "unwanted": {"type": "noul", "noul": 0.93},
   "kind": {"type": "choice", "choice": "phish", "confidence": 0.99,
            "probabilities": {"phish": 0.99, "vendor_notice": 0.01, "other": 0.0}},
   "pressure": {"type": "score", "score": 2.0, "confidence": 1.0,
                "legend": {"0": "None."}, "probabilities": {"2": 1.0}}},
 "usage": {"input_tokens": 391, "output_tokens": 34},
 "model": "jev-1.13.0", "request_id": "req_..."}
```

A noul carries no `confidence`: the probability is the confidence. Do not reuse a
noul threshold on a choice; they are calibrated differently.

As with `exec-handler`, the `publishes` array overrides the topic flags by
position (`[answered, error]`), and both message types inherit the inbound
`correlation_id` with `causation_id` set to the inbound message. `input` is the
whole inbound payload even when `--state-pointer` narrows what the model reads,
and `usage` may be `null`.

A failure spreads the inbound fields (a non-object payload goes under `input`)
and adds a reserved `error` object:
`{kind, status, attempts, message, endpoint, model, request_id, body, detail}`.
Fields that do not apply are `null`, and `body` is truncated to 2 KiB.
`error.kind` is one of `invalid_request`, `state_not_found` (the item or the
questions are at fault, quarantine); `auth`, `billing`, `bad_response`,
`answer_contract` (the item is fine and only a human can unblock it, hold it);
`rate_limited`, `server_error`, `transport`, `timeout` (transient, requeue).

**The judge publishes one verdict type.** Confidence
bands become message types through exclusive, exhaustive routers on the verdict:

```toml
[[handlers]]
name = "route-settled"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "mail.judged", "--publish-as", "mail.settled", "--",
        "jq", "-c", "select(.answers.kind.confidence >= 0.9)"]
subscribes = ["mail.judged"]
publishes = ["mail.settled"]

[[handlers]]
name = "route-uncertain"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "mail.judged", "--publish-as", "mail.uncertain", "--",
        "jq", "-c", "select(.answers.kind.confidence < 0.9)"]
subscribes = ["mail.judged"]
publishes = ["mail.uncertain"]
```

Combining questions is a router predicate too
(`.answers.unwanted.noul >= 0.5 or .answers.deceptive.noul >= 0.5`), never a
reason to fork the primitive. Route the error topic the same way, with the last
router matching by negation so a kind added later cannot vanish.

Design around the model's limits:

- **It reads literally and does no arithmetic.** It will not count, compare
  dates, or sum. Compute those upstream and put the result in the state.
- **Irrelevant state costs accuracy and money.** Use `--state-pointer` and an
  upstream `jq` projection to send only what the questions need.
- **It is not robust to prompt injection.** Treat the state as untrusted input
  and never let a verdict alone authorize a destructive or trust-raising action.
- **Criteria grounded in real examples beat generic labels** by a wide margin.
  Describe each option by what actually belongs in it.

---

## sse-sink (Sink)

Push events to browsers over Server-Sent Events.

```toml
[[sinks]]
name = "dashboard"
path = "~/.local/share/emergent/primitives/bin/sse-sink"
args = ["--port", "8081"]
subscribes = ["monitor.metric"]
```

**Flags:** `-p, --port <PORT>` (8080), `--host <HOST>` (`127.0.0.1`),
`--allow-origin <ORIGIN>` (repeatable, none by default),
`--allow-host <NAME>` (repeatable, none by default).
**Endpoints:** `GET /events`, and `GET /health` returning `{ok, clients}`.

From primitives 0.12.0 the sink listens on loopback only. A browser on another
machine needs `--host 0.0.0.0` (or a reverse proxy), and the stream has no
authentication, so expose it deliberately. An unknown flag or a malformed
`--port` is an error, and a busy or invalid address prints one line and exits 1.
On 0.11.0 and earlier it bound every interface, had no `--host`, and ignored
flags it did not know.

From primitives 0.12.0 a page served from another origin cannot read the
stream unless that origin is named: `--allow-origin http://localhost:3000`,
once per origin. Scheme, host and port all count, `--allow-origin '*'` opens it
to every page again, and a value that could never match (a path, a wildcard
host, a scheme other than http or https) prints one line and exits 1. The
header binds browsers only; `curl` and other primitives read the stream either
way. On 0.11.0 and earlier every response carried
`Access-Control-Allow-Origin: *`, so any page open in a local browser could
read every event.

From primitives 0.12.0 the sink also looks at the host each request names and
answers `421 Misdirected Request` unless it is an IP address, `localhost`, the
name given to `--host`, or a name listed with `--allow-host`, once per name; the
port is not compared. That is what stops DNS rebinding, where a page on
`attacker.example` re-resolves its own name to 127.0.0.1 and becomes same-origin
with the sink: the browser still sends `Host: attacker.example`. A sink reached
by IP or as `localhost` needs nothing, which covers a published container port
and an SSH forward. A sink reached under a name does: `--allow-host
myhost.local`, or the public name of a reverse proxy that forwards it. A value
is a bare host name: a scheme, a port, a path or a `*` prints one line and exits
1. `--allow-host` names the host the stream is asked for under,
`--allow-origin` names the origin of the page reading it, and a page behind a
proxy may need both. On 0.11.0 and earlier the `Host` was never checked.

```toml
args = ["--port", "8081", "--allow-origin", "http://localhost:3000"]
```

Each event is sent as an unnamed `data:` line holding
`{id, type, source, timestamp, payload}`. With no `subscribes` in the config it
subscribes to `*`.

Set `--stream-timeout-ms` above the longest expected idle interval to expose SDK streams at `/events`. Ordinary events keep their shape. Track `stream.id` and `stream.index` for each result. Handle `start`, `chunk`, `gap`, `end` and `timeout` independently. Inspect `stream.error` on end. A timeout means the outcome is unknown. Without the flag the sink forwards the original event format.

## topology-viewer (Sink)

Live D3 force-directed view of the running pipeline.

```toml
[[sinks]]
name = "topology"
path = "~/.local/share/emergent/primitives/bin/topology-viewer"
args = ["--port", "8009"]
subscribes = ["system.started.*", "system.stopped.*", "system.error.*"]
```

**Flags:** `-p, --port <PORT>` (8080), `--host <HOST>` (`127.0.0.1`),
`--allow-host <NAME>` (repeatable, none by default). Open `/` in a browser. The loopback default, `--host 0.0.0.0` for remote browsers, and
the strict flag parsing are the same as for sse-sink above, with the same
version boundary. From primitives 0.12.0 the viewer sends no
`Access-Control-Allow-Origin` header at all and has no flag to add one: its
page and its API share an origin, so only its own page reads them. A dashboard
on another origin should read the engine through an sse-sink with
`--allow-origin` instead. It also answers `421` to a request that names a host
other than an IP address, `localhost`, the `--host` name or a name listed with
`--allow-host`, exactly as sse-sink does and for the same reason; behind a
reverse proxy that forwards its public name, list that name.

| Route | Returns |
|---|---|
| `GET /api/topology` | `{nodes, edges, health}` as the viewer currently holds it |
| `POST /api/refresh` | From primitives 0.12.0. One re-read of the engine topology, then the same body. `200` when the engine answered, `502` with the held state and the reason when it did not, `405` for other methods |
| `GET /events` | The SSE stream the page uses: `topology:full`, `node:updated`, `edges:updated`, `health:updated` |

From primitives 0.12.0 the viewer reads the engine's own
`GET /api/topology` (on `EMERGENT_API_PORT`, which the engine sets) when it
starts and every 5 seconds, so the graph is complete whatever the viewer missed
while starting. Its wildcard subscriptions carry the live updates in between;
they need an engine from 0.14.0 and a viewer built on an SDK that sends
wildcards, and without them the graph is still right within 5 seconds. `health`
says whether the graph can be trusted: `ok`, `pending` (no answer yet), `empty`
(the engine reported nothing but itself) or `degraded` (the engine could not be
read; `detail` says why). The page shows a banner for anything but `ok`, so
check `health` before believing a sparse graph.

**On 0.11.0 and earlier (Govcraft/emergent-primitives#5)** the viewer asks for
three `system.*.*` wildcards, which no engine release delivers, so the graph
shows the engine node and nothing else, and the refresh button first calls a
hard-coded `localhost:8892` that nothing serves. On those versions read the
graph from the engine instead:

```bash
curl -s 127.0.0.1:<api_port>/api/topology | jq '.primitives[] | {name, kind, publishes, subscribes}'
```

On engine 0.10.10 and earlier, ignore `state` and `pid` in that response:
managed primitives always report `"configured"` and `null`, even while running
(Govcraft/emergent#40). From 0.14.0 both are live, so adding `state` and `pid`
to that filter tells you what is actually running.

Worth checking during design. Seeing the graph makes an under-decomposed topology
obvious at a glance, because it renders as a short chain instead of a web.

---

## Envelope environment variables

Exec primitives pipe only the message *payload* to stdin, so the envelope is
invisible to a jq filter. It arrives in the environment instead:

| Variable | Source |
|---|---|
| `EMERGENT_MESSAGE_ID` | `message.id` |
| `EMERGENT_MESSAGE_TYPE` | `message.message_type` |
| `EMERGENT_MESSAGE_SOURCE` | `message.source` |
| `EMERGENT_CORRELATION_ID` | `message.correlation_id` |
| `EMERGENT_CAUSATION_ID` | `message.causation_id` |

`exec-handler` and `exec-sink` set all five. `exec-source` sets only
`EMERGENT_CORRELATION_ID`, having no inbound message. A field the message does
not carry is *removed* from the child's environment rather than left alone, so
an ambient value cannot leak in and mislabel output.

The engine also sets `EMERGENT_SOCKET`, `EMERGENT_NAME`, `EMERGENT_API_PORT`,
`EMERGENT_PUBLISHES`, and `EMERGENT_SUBSCRIBES` for every primitive. The last
two are how the config's arrays reach the primitive, which is why `publishes`
order overrides the topic flags.

---

## Primitive config fields

| Field | Sources | Handlers | Sinks | Notes |
|---|---|---|---|---|
| `name` | required | required | required | Unique across sources, handlers, and sinks combined |
| `path` | required | required | required | Leading `~/` expands; a bare name with no `/` resolves via PATH. A missing path on an enabled primitive is a load error |
| `args` | optional | optional | optional | Argument array |
| `enabled` | optional | optional | optional | Default true |
| `publishes` | optional | optional | n/a | Declared output types. Drives the topology view **and** overrides the primitive's topic flags by position |
| `subscribes` | n/a | optional | optional | Types to receive. Defaults to `[]`, which parses but receives nothing, so set it |
| `env` | optional | optional | optional | Environment map. Do not put secrets here; primitives inherit the engine's environment |
| `unwrap_stdout` | n/a | optional | optional | Auto-extract and parse `.stdout` from the exec envelope |

Language paths:

```toml
# Rust or Go (compiled binary)
path = "./target/release/my_handler"

# Python (via uv)
path = "uv"
args = ["run", "--with", "emergent-client", "h.py"]

# TypeScript (via Deno)
path = "deno"
args = ["run", "--allow-env", "--allow-net=unix", "h.ts"]
```

### Quoting long commands

A shell one-liner rarely fits on one line, and single-line TOML strings cannot
span lines. Use a multi-line **literal** string (`'''...'''`) with a trailing
backslash for continuation. TOML leaves a literal string untouched, so the shell
receives exactly what you typed, backslash-newline included:

```toml
args = ["-s", "issue.found", "--publish-as", "issue.scored", "--", "bash", "-c",
  '''set -o pipefail; p=$(cat); gh issue view "$(jq -r .number <<< "$p")" --json body \
     | jq -c --argjson orig "$p" '{number: $orig.number, body: .body}' ''']
```

Open every body that contains a pipe with `set -o pipefail`. A pipe reports its
last command's status, so without it a failed `gh` leaves `jq` to exit 0 on empty
input and the handler publishes nothing, not even an error.

Do not use a multi-line basic string (`"""..."""`) for a shell body. TOML
processes escapes in it first: `\"` becomes a bare `"` and closes the shell's
quote, `\n` becomes a real newline, and `\(` is a parse error. Each of those
breaks a prompt or a jq program in a way that still loads and still runs. The
only thing a literal string cannot hold is `'''` itself. End the body with a
space before the closing `'''` when its last character is a single quote.

Leave `[engine] wire_format` unset. The key parses (`"messagepack"` or
`"json"`) but selects nothing: IPC is always MessagePack. On engine 0.10.10 and
earlier it was silently inert; from 0.14.0 setting it earns a warning at
startup. For human-readable inspection, read the event store's JSON logs.
