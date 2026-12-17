# Marketplace flags

Generated from the marketplace manifests. Follow a primitive's link for
payloads and composition rules. Topic lists are example declarations.
Check the installed binary for differences when targeting older releases.

## [audit-sink](primitives.md#audit-sink-sink)

Record redacted events in a tamper-evident JSON Lines trail and verify it offline

**subscribes** `*`

- `--path` (required)  JSON Lines trail in an existing directory
- `--subscribe`, `-s`  Message type to record, repeatable and required unless verifying offline
- `--redact-key`  Additional case-insensitive key substring to redact in payload and metadata, repeatable
- `--verify`  Verify a stopped trail offline and print its head as JSON

## [budget-handler](primitives.md#budget-handler-handler)

Check a per-key inference budget before dispatch and record model usage in SQLite

**subscribes** `budget.requested`, `llm.completed`

**publishes** `llm.requested`, `budget.denied`, `budget.recorded`, `handler.error`

- `--key` (required)  Scalar payload field for the budget key, repeatable in order
- `--provider` (required)  Expected provider on every completion
- `--model` (required)  Expected model on every completion
- `--limit-usd` (required)  Spending cap per key in USD
- `--input-per-mtok` (required)  Uncached input rate in USD per million tokens
- `--output-per-mtok` (required)  Output rate in USD per million tokens
- `--cache-read-per-mtok`  Cache read rate in USD per million tokens, defaults to input rate
- `--cache-creation-per-mtok`  Cache write rate in USD per million tokens, defaults to input rate
- `--warn-at`  Warning percentage, default 80 or use 0 to disable
- `--subscribe`, `-s`  Request topic (default budget.requested)
- `--record-on`  Usage topic (default llm.completed)
- `--publish-as`  Admitted requests (default llm.requested)
- `--denied-as`  Denied requests (default budget.denied)
- `--recorded-as`  Usage updates (default budget.recorded)
- `--error-as`  Malformed inputs (default handler.error)
- `--state`  SQLite database path, defaults to the user state directory

## [cedar-handler](primitives.md#cedar-handler-handler)

Evaluate Cedar authorization and distinguish default denial from explicit forbids

**subscribes** `action.proposed`

**publishes** `authorization.granted`, `authorization.denied`, `handler.error`

- `--subscribe`, `-s` (required)  Trusted input topic (repeatable)
- `--policies` (required)  Static Cedar policy file
- `--schema` (required)  Human-readable Cedar schema
- `--entities` (required)  Trusted entity data in JSON
- `--permit-as`  Topic for authorized requests
- `--deny-as`  Topic for denied requests
- `--error-as`  Invalid input topic (default handler.error)

## [exec-handler](primitives.md#exec-handler-handler)

Subscribe to events, pipe payloads through an executable, publish results

**subscribes** `*`

**publishes** `exec.output`, `exec.error`

- `--subscribe`, `-s` (required)  Message types to subscribe to (can be repeated)
- `--publish-as`  Message type for successful output (default: exec.output)
- `--error-as`, `-e`  Message type for error output (default: exec.error)
- `--timeout`, `-t`  Per-execution timeout in milliseconds (default: 30000)
- `--kill-grace-ms`  Milliseconds a timed-out command may run after SIGTERM before SIGKILL (default: 5000)
- `--max-concurrent`  Maximum commands running at once (default: 1; above 1, outputs publish in completion order)
- `--silent-exit-codes`  Exit codes treated as a silent filter when stderr is empty, comma-separated (default: none, so every failure publishes an error event)

## [exec-sink](primitives.md#exec-sink-sink)

Pipe event payloads through any executable (fire-and-forget)

**subscribes** `*`

- `--subscribe`, `-s` (required)  Message types to subscribe to (can be repeated)
- `--timeout`, `-t`  Per-execution timeout in milliseconds (default: 30000)
- `--kill-grace-ms`  Milliseconds a timed-out command may run after SIGTERM before SIGKILL (default: 5000)
- `--max-concurrent`  Maximum commands running at once (default: 1)
- `--silent-exit-codes`  Exit codes not reported as failures, comma-separated (default: none; timeouts and spawn failures are always reported)

## [exec-source](primitives.md#exec-source-source)

Execute shell commands and emit output as events

**publishes** `exec.output`, `exec.error`, `exec.exit`

- `--command`, `-c` (required)  Command to execute
- `--args`, `-a`  One space-separated argument string. A leading hyphen is allowed.
- `--interval`, `-i`  Interval in milliseconds between executions (default: run once)
- `--working-dir`, `-d`  Working directory for command execution
- `--shell`, `-s`  Optional shell to interpret the command line. By default the source runs the executable directly.
- `--correlate`  Mint one correlation ID at startup and stamp it on every published message
- `--correlation-id`  Adopt an existing cor_<uuid_v7> instead of minting one (env: EMERGENT_CORRELATION_ID), so a run spanning several engines stays one trail

## [http-source](primitives.md#http-source-source)

Generic HTTP webhook receiver

**publishes** `http.request`

- `--port`, `-p`  Port to listen on (default: 8080)
- `--host`  Host to bind to (default: 127.0.0.1)
- `--path`  URL path to listen on (default: /); no ? or #, and characters a request carries percent-encoded must be written encoded, such as /h%C3%BCk
- `--secret`  Optional HMAC secret for signature verification
- `--trust-forwarded-for`  Boolean flag. Report remote_addr from X-Forwarded-For instead of the socket peer. Use only behind a reverse proxy that overwrites the header (default: off)

## [jev-handler](primitives.md#jev-handler-handler)

Subscribe to events, ask TypeSafe System One (Jev) a fixed set of typed questions about each payload, publish the calibrated answers

**subscribes** `*`

**publishes** `jev.answered`, `jev.error`

- `--subscribe`, `-s` (required)  Message types to subscribe to (can be repeated)
- `--questions` (required)  Path to the questions file (.toml or .json), read once at startup and asked about every message
- `--publish-as`  Message type for an answered message (default: jev.answered)
- `--error-as`, `-e`  Message type for a failed message (default: jev.error)
- `--model`  Model alias or pinned model id (default: jev-latest)
- `--state-pointer`  JSON pointer to the part of the payload sent as state (default: the whole payload)
- `--timeout`, `-t`  Total budget for one message in milliseconds, retries included (default: 120000)
- `--request-timeout`  Timeout for a single HTTP attempt in milliseconds (default: 30000)
- `--max-concurrent`  Maximum messages in flight at once (default: 1; a task in retry backoff holds its slot)
- `--max-attempts`  Total attempts per message, including the first (default: 4)
- `--retry-base-ms`  First backoff step in milliseconds, doubled per attempt (default: 500)
- `--retry-max-delay-ms`  Ceiling on a computed backoff in milliseconds (default: 30000)
- `--max-retry-after-ms`  Ceiling on a server-supplied Retry-After in milliseconds (default: 60000)
- `--endpoint`  Evaluation endpoint to post to (default: https://api.typesafe.ai/v1/systemone)

## [join-handler](primitives.md#join-handler-handler)

Join distinct results per key and route incomplete joins to a separate timeout topic

**subscribes** `shard.approved`, `shard.failed`, `stage.split`

**publishes** `stage.closed`, `stage.partial`, `stage.late`, `stage.conflict`, `stage.changed`, `handler.error`

- `--subscribe`, `-s` (required)  Item topic, repeat for each source of results
- `--key` (required)  Payload path for one component of the join key, repeat in order
- `--item-key`  Item identity path, required for declared sets and otherwise defaults to the message ID
- `--expect`  Fixed positive number of distinct items to collect
- `--expect-field`  Path to the positive count each item must agree on
- `--arm-on`  Topic declaring a set of expected item keys, instead of a count
- `--expect-items-field`  Required with --arm-on, path to an array of distinct item keys
- `--timeout-ms` (required)  Milliseconds from the arm or first counted item until the join times out
- `--closed-ttl-ms`  Milliseconds to remember a closed key, defaults to --timeout-ms
- `--publish-as` (required)  Topic for complete joins
- `--timeout-as` (required)  Separate topic for incomplete joins at the deadline
- `--late-as`  Topic for arrivals on closed keys, defaults to --error-as
- `--conflict-as`  Topic for unexpected items or conflicting declarations, defaults to --error-as
- `--changed-as`  Optional topic for buffering, arming and counting progress
- `--error-as`  Topic for invalid inputs, defaults to handler.error
- `--state`  Path to the SQLite file for this handler instance

## [llm-handler](primitives.md#llm-handler-handler)

Run one model inference per message and publish text, tool calls and usage

**subscribes** `*`

**publishes** `llm.completed`, `llm.error`

- `--subscribe`, `-s` (required)  Input topic, repeatable
- `--model` (required)  Model name accepted by the provider
- `--provider`  Choose ollama (default), openai, anthropic or openai-compatible
- `--base-url`  HTTP(S) API root, required for openai-compatible
- `--max-tokens`  Output token limit (default 4096)
- `--timeout`, `-t`  Inference deadline in milliseconds (default 120000)
- `--max-concurrent`  Maximum requests in flight (default 1)
- `--publish-as`  Completion topic (default llm.completed)
- `--error-as`, `-e`  Failure topic (default llm.error)
- `--stream-as`  Stream incremental text on this additional topic (disabled by default)

## [mcp-handler](primitives.md#mcp-handler-handler)

Discover or call allowlisted MCP tools on a configured stdio or HTTP server

**subscribes** `*`

**publishes** `mcp.completed`, `mcp.error`

- `--subscribe`, `-s` (required)  Input topic, repeatable
- `--command`  Trusted stdio MCP executable, mutually exclusive with --url
- `--arg`  One literal argument for --command, repeat as --arg=VALUE
- `--url`  Streamable HTTP(S) endpoint, required unless --command is set
- `--auth-token-env`  Environment variable containing a bearer token for --url
- `--allow-tool` (required)  Exact tool name to allow for discovery and calls, repeatable
- `--timeout`, `-t`  Deadline in milliseconds including initialization (default 60000)
- `--publish-as`  Success topic (default mcp.completed)
- `--error-as`, `-e`  Failure topic (default mcp.error)

## [mcp-server](primitives.md#mcp-server-handler)

Expose approved Emergent events and action proposals to local MCP clients

**subscribes** `triage.confident`, `authorization.granted`

**publishes** `action.proposed`, `agent.subscribed`, `agent.unsubscribed`, `agent.delivered`, `agent.disconnected`

- `--socket` (required)  Unix socket in a private directory shared with the local stdio relay
- `--principal`  Cedar principal assigned by the operator, required in managed mode
- `--stdio`  Relay one local MCP session to the managed endpoint
- `--checkpoint`  Private per-client cursor file for --stdio

## [mcp-source](primitives.md#mcp-source-source)

Receive MCP events by polling, push stream or signed webhook

**publishes** `mcp.event`, `mcp.gap`, `mcp.error`

- `--command`  Trusted stdio MCP executable, mutually exclusive with --url
- `--arg`  One literal argument for --command, repeat as --arg=VALUE
- `--url`  Streamable HTTP(S) MCP endpoint, required unless --command is set
- `--auth-token-env`  Environment variable containing the HTTP bearer token
- `--list-events`  Print the server event catalog as JSON and exit without an engine
- `--event`  Exact event name from events/list, required unless --list-events is set
- `--arguments`  Subscription arguments as a JSON object (default {})
- `--mode`  Delivery preference, auto (prefer push, then poll), poll, push or webhook
- `--max-age-ms`  Maximum replay age in milliseconds on resumption
- `--max-events`  Requested maximum number of events per poll
- `--poll-floor-ms`  Minimum interval between polls while caught up (default 1000 ms)
- `--cursor-file`  Private file for the last acknowledged cursor, one per source
- `--webhook-url`  Public HTTPS callback URL for webhook mode
- `--webhook-listen`  Loopback IP and port behind the HTTPS proxy for webhook mode
- `--webhook-ttl-ms`  Suggested webhook subscription lifetime in milliseconds
- `--publish-as`  Event topic (default mcp.event)
- `--gap-as`  Replay gap topic (default mcp.gap)
- `--error-as`  Failure topic (default mcp.error)

## [obligation-handler](primitives.md#obligation-handler-handler)

Track duties through fulfillment, release, missed deadlines and late evidence

**subscribes** `duty.assigned`, `action.observed`, `duty.waived`, `action.proposed`

**publishes** `obligation.opened`, `obligation.assessed`, `obligation.fulfilled`, `obligation.released`, `obligation.violated`, `obligation.late`, `handler.error`

- `--key` (required)  Business key path (repeatable), automatically scoped by principal, action and resource
- `--open-on` (required)  Duty creation topic
- `--fulfill-on` (required)  Topic carrying evidence of completion
- `--within-ms` (required)  Time to complete a duty in milliseconds
- `--state`  Path to the SQLite database for this instance
- `--release-on`  Topic for authorized releases
- `--check-on`  Topic for read-only status requests
- `--opened-as`  Duty opened topic
- `--assessed-as`  Duty status topic
- `--released-as`  Released duty topic
- `--fulfilled-as`  On-time completion topic
- `--late-as`  Late completion topic
- `--violated-as`  Missed deadline topic
- `--error-as`  Invalid input topic (default handler.error)

## [once-handler](primitives.md#once-handler-handler)

Forward the first occurrence of each key within a fixed window and optionally report duplicates

**subscribes** `stage.ready`, `stage.failed`

**publishes** `stage.first`, `stage.duplicate`, `stage.changed`, `handler.error`

- `--subscribe`, `-s` (required)  Candidate input topic (repeatable)
- `--ttl-ms` (required)  Remember a key for this many milliseconds after the first occurrence, or 0 until forgotten or evicted
- `--publish-as` (required)  Topic for the first occurrence
- `--duplicate-as`  Topic for duplicates (silent by default)
- `--forget-on`  Forget the key in messages on this topic (repeatable)
- `--changed-as`  Topic for forgotten and expired keys
- `--max-keys`  Maximum number of keys to retain, evicting the least recently used first (default 100000)
- `--key` (required)  Payload field or array-index path to a scalar key component (repeat in order)
- `--state`  SQLite file for this instance (defaults to a file in the user state directory)
- `--error-as`  Topic for invalid messages (default handler.error)

## [otel-source](primitives.md#otel-source-source)

Receive OTLP logs, traces and metric points on a private HTTP endpoint

**publishes** `otel.log`, `otel.span`, `otel.metric`

- `--host`  Loopback IP address to bind (default 127.0.0.1)
- `--port`  Local OTLP/HTTP port (default 4318)
- `--bearer-token-env`  Read the required HTTP bearer token from this environment variable
- `--attribute`  Retain this exact scalar record attribute, repeat for each key (default none)
- `--resource-attribute`  Retain this exact scalar resource attribute, repeat for each key (default none)
- `--log-as`  Topic for log records (default otel.log)
- `--span-as`  Topic for spans (default otel.span)
- `--metric-as`  Topic for metric data points (default otel.metric)

## [permission-handler](primitives.md#permission-handler-handler)

Find explicit permissions for a proposed action

**subscribes** `action.proposed`

**publishes** `permission.assessed`, `handler.error`

- `--subscribe`, `-s` (required)  Trusted input topic (repeatable)
- `--norms` (required)  JSON file of explicit rules
- `--publish-as` (required)  Topic for findings
- `--error-as`  Invalid input topic (default handler.error)

## [prohibition-handler](primitives.md#prohibition-handler-handler)

Find prohibitions for a proposed action

**subscribes** `action.proposed`

**publishes** `prohibition.assessed`, `handler.error`

- `--subscribe`, `-s` (required)  Trusted input topic (repeatable)
- `--norms` (required)  JSON file of explicit rules
- `--publish-as` (required)  Topic for findings
- `--error-as`  Invalid input topic (default handler.error)

## [sandbox-handler](primitives.md#sandbox-handler-handler)

Run one trusted, fixed JSON tool in a fresh process per call

**subscribes** `*`

**publishes** `sandbox.completed`, `sandbox.error`

- `--subscribe`, `-s` (required)  Input topic, repeatable
- `--tool` (required)  Exact tool name to accept. Supply -- followed by the absolute executable path and fixed arguments
- `--timeout`, `-t`  Sandbox deadline in milliseconds (default 30000)
- `--max-output-bytes`  Maximum stdout size in bytes (1 to 1048576, default 1048576)
- `--publish-as`  Completion topic (default sandbox.completed)
- `--error-as`, `-e`  Failure topic (default sandbox.error)

## [sse-sink](primitives.md#sse-sink-sink)

Push pipeline events to browsers via Server-Sent Events

**subscribes** `*`

- `--host`  Address to serve the SSE stream on (default: 127.0.0.1; use 0.0.0.0 to expose it on every interface)
- `--port`, `-p`  HTTP port for SSE connections (default: 8080)
- `--allow-origin`  Browser origin allowed to read the stream, such as http://localhost:3000 (repeatable; default: none, so no page on another origin can read it; '*' allows every origin)
- `--allow-host`  Host name the sink answers to besides IP addresses and localhost, such as the public name of a reverse proxy in front of it (repeatable; a request naming any other host gets 421, which is what stops DNS rebinding)
- `--stream-timeout-ms`  Enable SDK stream frames, gap detection and per-stream idle timeout in milliseconds (default: disabled)

## [stream-runner](primitives.md#stream-runner-handler)

Emit a JSON collection one item at a time, waiting for downstream ack before advancing

**subscribes** `stream.load`, `stream.ack`

**publishes** `stream.item`, `stream.end`, `stream.rejected`, `stream.item-timed-out`

- `--load-topic`  Event carrying the JSON collection to stream (default: stream.load)
- `--publish-as`  Topic on which to emit each item (default: stream.item)
- `--ack-topic`  Topic to wait for before advancing to the next item (default: stream.ack)
- `--end-topic`  Topic published when the run finishes (default: stream.end)
- `--rejected-topic`  Topic published when a load is dropped, with reason busy or bad_shape (default: stream.rejected)
- `--timed-out-topic`  Topic published when an ack does not arrive in time (default: stream.item-timed-out)
- `--items-key`  JSON object key containing the array to stream (default: items)
- `--ack-key`  Field that must agree between an item and its ack (default: unset, any message on the ack topic advances)
- `--ack-timeout-ms`  How long an item may wait for its ack, in milliseconds (default: unset, it waits forever)
- `--on-timeout`  skip the item or end the run when an ack times out (default: skip, needs --ack-timeout-ms)

## [tally-handler](primitives.md#tally-handler-handler)

Count live events across topics per correlation ID or composite key

**subscribes** `action.proposed`, `authorization.*`, `system.error.*`, `action.observed`

**publishes** `tally.closed`, `handler.error`

- `--subscribe`, `-s` (required)  Input topic or trailing wildcard, repeated for each subscription
- `--key`  Payload path, repeated in key order (defaults to the envelope correlation ID)
- `--count-by`  Also break down each topic by these payload paths in order, with null for missing values
- `--close-on`  Count this exact subscribed topic as the final event for its key
- `--grace-ms`  Keep counting for this many milliseconds after the first final event (default immediate close)
- `--idle-ms`  Close after this many quiet milliseconds unless a final event has arrived
- `--closed-ttl-ms`  Remember closed keys for this many milliseconds to report late events (default 60000)
- `--max-groups`  Maximum open groups and, separately, recently closed keys (default 1024)
- `--max-buckets`  Maximum distinct topics and, separately, breakdown rows per group (1 to 255, default 128)
- `--publish-as`  Summary topic (default tally.closed)
- `--error-as`  Diagnostic topic for invalid, late or excess inputs (default handler.error)
- `--jsonl`  Append acknowledged summary payloads to this JSON Lines file

## [threshold-handler](primitives.md#threshold-handler-handler)

Report each rising count or growth threshold crossing per key in adjacent sliding windows

**subscribes** `traffic.observed`

**publishes** `traffic.surged`, `handler.error`

- `--subscribe`, `-s` (required)  Exact input topic
- `--key` (required)  Path to a scalar group key, repeated in order for a composite key
- `--item-key`  Path to a distinct contributor per group and window (default counts every item)
- `--window-ms` (required)  Width of each of the two adjacent processing-time windows in milliseconds
- `--min-count` (required)  Minimum count in the current window
- `--growth-factor`  Also require at least this multiple of the previous count (positive decimal, up to six fractional digits)
- `--items`  Path to an array in each payload, such as .frames (default uses the whole payload as an item or array)
- `--stream-timeout-ms`  Consume indexed SDK streams only, tracking separate windows per stream with this idle timeout (default ordinary messages)
- `--publish-as` (required)  Topic for rising crossings
- `--error-as`  Topic for invalid inputs and stream discontinuities (default handler.error)

## [timer-handler](primitives.md#timer-handler-handler)

Arm, reset and cancel durable timers by key and publish the arming payload at each deadline

**subscribes** `shard.opened`, `shard.progress`, `shard.finished`

**publishes** `shard.silent`, `shard.late`, `shard.timer`, `handler.error`

- `--subscribe`, `-s`  Explicit list of all arm, reset and cancel topics (repeat once per topic)
- `--arm-on` (required)  Start a timer from this topic (repeatable)
- `--reset-on`  Extend a running timer from this topic (repeatable)
- `--cancel-on`  Cancel a running timer from this topic (repeatable)
- `--delay-ms`  Fixed delay in milliseconds. Choose exactly one of delay-ms, delay-field or at-field.
- `--delay-field`  Path to a delay in milliseconds on each arm or reset
- `--at-field`  Path to an absolute Unix timestamp in milliseconds on each arm or reset
- `--publish-as` (required)  Topic for the arming payload when a timer fires
- `--late-as`  Topic for cancellations and resets received after firing
- `--closed-ttl-ms`  How long to remember fired keys for late reports in milliseconds (default 86400000)
- `--changed-as`  Topic for arms, resets, cancellations and dropped deadlines
- `--on-rearm`  Restart a timer or keep the current one (restart or keep, default restart)
- `--on-missed`  How to handle deadlines missed during downtime (fire or drop, default fire)
- `--key` (required)  Payload field or array-index path to a scalar key component (repeat in order)
- `--state`  SQLite file for this instance (defaults to a file in the user state directory)
- `--error-as`  Topic for invalid messages (default handler.error)

## [topology-viewer](primitives.md#topology-viewer-sink)

Real-time workflow visualization with D3.js force-directed graph

**subscribes** `system.started.*`, `system.stopped.*`, `system.error.*`, `system.response.topology`

- `--host`  Address to serve the visualization on (default: 127.0.0.1; use 0.0.0.0 to expose it on every interface)
- `--port`, `-p`  HTTP port to serve the visualization (default: 8080)
- `--allow-host`  Host name the viewer answers to besides IP addresses and localhost, such as the public name of a reverse proxy in front of it (repeatable; a request naming any other host gets 421, which is what stops DNS rebinding)

## [violation-handler](primitives.md#violation-handler-handler)

Report observed actions that breach a prohibition

**subscribes** `action.observed`

**publishes** `prohibition.violated`, `handler.error`

- `--subscribe`, `-s` (required)  Trusted input topic (repeatable)
- `--norms` (required)  JSON file of explicit rules
- `--publish-as` (required)  Topic for findings
- `--error-as`  Invalid input topic (default handler.error)

## [websocket-handler](primitives.md#websocket-handler-handler)

Bidirectional WebSocket bridge for Emergent pipelines

**subscribes** `ws.connect`, `ws.send`, `ws.disconnect`

**publishes** `ws.connected`, `ws.frame`, `ws.closed`, `ws.disconnected`, `ws.error`

- `--prefix`  Message type prefix (default: ws)
- `--chunk-ms`  Publish ordered SDK streams of decoded frames, batching for 1 to 60000 ms (default: one ordinary event per frame)
- `--idle-timeout-ms`  Disconnect an open socket after 1 to 2147483647 ms without an inbound text or binary message (default: disabled)
