# Examples

Emergent ships with two sets of examples: **zero-code pipelines** built entirely from marketplace primitives and TOML configuration, and **advanced examples** demonstrating fan-in, fan-out, stateful handlers, and real-time browser visualization.

---

[Open Starfield](https://starfield.govcraft.ai/) to watch a live Bluesky feed with no setup.
[Follow a burst through the pipeline](../config/advanced-examples/bluesky-live/#follow-one-burst-through-the-topology)
to see how Emergent measures what happens in the next ten seconds.

For a first SDK example, [watch a test run in progress](streaming.md) or
[run a source, handler and sink as single C# files](../config/examples/csharp/).
The [connection recovery guide](sdks/reconnect.md) shows a source, handler and sink in each SDK.
[Validate the topology](configuration.md#validation) before startup.
[Release notes](releases/0.16.0.md) explain how to monitor publish outcomes,
tune rate limits, collect stdout logs and back up the SQLite store.

## Explain what happened in an agent run

[Run the publishing rules example](../config/examples/deontic/README.md).
An editor can have permission to publish and still face an embargo.
[Compare proposals with decisions and receipts](primitives/tally.md),
[trace a refused publish](refusals.md) to the proposal that preceded it,
and [check the process behind a launcher](configuration.md#running-a-primitive-through-a-launcher).
The verifier runs eight local cases without a model or an account.

## Send a workflow alert to Claude Code

[Receive OpenTelemetry and serve MCP events](primitives/agent-events.md)
on a private socket. Two distinct failed tool calls trigger one alert.
The [example](../config/examples/agent-events/) has a local check that
needs no model or account. Choose [how much history to retain](configuration.md#event-store-section)
and [which subscribers can replay it](event-replay.md).

## MCP events and alerts

Use the [local tracker](../config/examples/mcp-events/) to turn two issues
into a single alert. The [walkthrough](primitives/mcp-events.md) covers
MCP delivery modes, sliding count thresholds and WebSocket idle detection.
It uses Python 3 and marketplace 0.17.0.

## Zero-Code Pipelines

These pipelines require no application code. Install the marketplace primitives, point the engine at a TOML file, and run.

### Prerequisites

```bash
emergent marketplace install exec-source exec-handler exec-sink \
  http-source websocket-handler topology-viewer join-handler \
  timer-handler once-handler llm-handler
```

---

### Durable handlers

One worker finishes and the other falls silent. The timer supplies the
second outcome, the join collects both, and the once handler forwards the
first completion for this run. Follow the [guide](primitives/durable-handlers.md)
to run the [topology](../config/examples/durable-handlers/emergent.toml)
and try a partial join. It needs `jq` and emergent-primitives 0.13.0 or later.

---

### Recursive harnessing

A model writes an `emergent.toml` from a plain requirement. The topology
runs each written config in a sandbox, proposes three one-rule edits to the
model's instructions, reruns the task once per edit and keeps the rules whose
run was better. Lessons that cite an adopted experiment are stored, and the
next task starts from them. Follow the
[walkthrough](../config/examples/recursive-harness/README.md). It needs
`bwrap`, `sqlite3`, `jq` and an OpenAI-compatible model server.

---

### slack-bot

A Slack bot that answers messages with Claude over Socket Mode, so it needs no public URL. Every step is a marketplace primitive or one `jq` or `curl` command, and every failure has its own topic.

**Topology:**

```
start ──> open-connection ──> route-socket-url ──> slack-socket ──> ack-envelope ──> slack-socket
            ▲                └─> route-connection-refused  │
            │                                              └──> extract-message ──> dedupe-message
            │                                                    ──> compose-request ──> draft-reply
            │                                                    ──> compose-reply ──> post-reply
            │                                                    ──> route-posted / route-post-failed
            └── reconnect-backoff <── route-connection-lost <── slack.socket.disconnected
```

**What each part does:**

1. **start** (source): publishes `bot.started` once at startup
2. **open-connection** (handler): POSTs `apps.connections.open` at startup and after each reconnect delay. Two routers split Slack's answer on `.ok` into the socket URL or `slack.connection.refused`
3. **slack-socket** (`websocket-handler`): holds the Socket Mode connection and publishes each frame
4. **ack-envelope** (handler): sends `{"envelope_id": ...}` back for every envelope, within Slack's 3-second window
5. **extract-message** (handler): a `jq select()` that keeps human messages and drops bot messages and subtypes, so the bot never answers itself
6. **dedupe-message** (`once-handler`): passes the first delivery of each `event_id` and reports redeliveries on `message.redelivered`
7. **compose-request**, **draft-reply** (`llm-handler`), **compose-reply**: build one inference request, call Claude and shape the reply. The model has no tools or shell, so the Slack text is only ever a user message
8. **post-reply** (handler): POSTs `chat.postMessage`. Slack answers HTTP 200 with `ok: false` for most failures, so two routers on `.ok` publish `reply.posted` or `reply.post-failed`
9. **route-connection-lost**, **reconnect-backoff** (`timer-handler`): when a socket that had opened ends, wait two seconds and open a new one. Slack closes the socket periodically after a `disconnect` frame, and this feedback edge keeps the bot connected. A socket that never opened ends the loop on `slack.connection.failed`
10. **log-failures** (sink): prints every failure topic and `system.error.*` as one JSON line

**The model is interchangeable.** `draft-reply` takes `--provider anthropic`. Switch it to `ollama`, `openai` or `openai-compatible` with a `--base-url` and nothing else changes.

**Running it:**

```bash
emergent marketplace install exec-source exec-handler exec-sink \
  websocket-handler once-handler timer-handler llm-handler
export SLACK_APP_TOKEN="xapp-..."
export SLACK_BOT_TOKEN="xoxb-..."
export ANTHROPIC_API_KEY="..."
emergent --config ./config/examples/slack-bot.toml
```

Set `SLACK_API_URL` (default `https://slack.com/api`) to test against a local stub instead of Slack.

**Slack App Setup:**

1. Create an app at https://api.slack.com/apps
2. Enable Socket Mode and create an App-Level Token with `connections:write`
3. Under OAuth & Permissions, add scopes: `chat:write`, `channels:history`, `im:history`
4. Under Event Subscriptions, subscribe to: `message.channels`, `message.im`
5. Install the app to your workspace and invite the bot to a channel

Never hardcode tokens in TOML. See [Configuration > Secrets](configuration.md#secrets) for production patterns (systemd-creds, macOS Keychain).

[View the full config](../config/examples/slack-bot.toml)

---

### basic-pipeline

The simplest possible pipeline. Runs `date` every 3 seconds, pipes through jq to transform, pretty-prints the result. Includes the topology viewer for a live visualization of the dataflow.

```
exec-source (date) ──> exec-handler (jq transform) ──> exec-sink (pretty-print)
                                                    └─> topology-viewer (port 8009)
```

```bash
emergent --config ./config/examples/basic-pipeline.toml
# Open http://localhost:8009 to see the topology
```

**What this demonstrates:** The three-primitive model in its simplest form. Source produces events, Handler transforms them, Sink consumes them. Every more complex pipeline follows this same pattern.

---

### jev-triage

Reads one message from disk, asks [TypeSafe System One](https://docs.typesafe.ai) (Jev) three typed questions about it, and routes the verdict into a confidence band. The thresholds are `jq` selectors in the TOML file.

```
exec-source (cat message.txt) ──> jev-handler ──> route-confident ──> exec-sink
                                       │      ├─> route-uncertain ──> exec-sink
                                       │      └─> route-review    ──> exec-sink
                                       └─ mail.judge-failed ────────> exec-sink
```

```bash
emergent marketplace install exec-source jev-handler exec-handler exec-sink
export TYPESAFE_API_KEY="..."   # from https://console.typesafe.ai

emergent --config ./config/examples/jev-triage/emergent.toml
```

Each run makes one API call and prints one verdict, shaped like this with your own numbers:

```json
{
  "band": "confident",
  "kind": "phish",
  "confidence": 0.97,
  "lure": 0.95,
  "pressure": 2.0
}
```

Edit `config/examples/jev-triage/message.txt` and run it again to watch the answers move, or lower the `0.9` threshold in `emergent.toml` and watch the same verdict land in a different band. If the call fails, the failure sink prints `error.kind`, for example `transport` when the API cannot be reached or `billing` when the organization is out of credit.

**What this demonstrates:** Judgment as a pipeline step. The handler publishes calibrated answers and makes no decision; the policy is topology. See the [jev-handler guide](primitives/jev-handler.md).

---

### ouroboros-loop

A self-seeding feedback loop. When the HTTP source starts, the loopback posts the first message to it. Each pass increments a counter. Two exclusive routers decide what happens next: below ten, `timer-handler` waits one second and the loopback posts the message again; at ten the loop publishes `loop.finished` and stops. A failed post publishes `loop.error`.

```
http-source ──> count-pass ──> below-limit ──> pace (timer) ──> loopback (curl) ──┐
     ^                    └──> at-limit ──> loop.finished                          │
     └─────────────────────────────────────────────────────────────────────────────┘
```

```bash
emergent --config ./config/examples/ouroboros-loop.toml
```

**What this demonstrates:** System events as application triggers. The loop bootstraps itself from `system.started.webhook` -- no manual curl needed. This pattern is useful for self-initializing pipelines and health-check loops.

---

### websocket-echo

Connects to the public echo server at `wss://echo.websocket.org`, sends a test message, prints the echoed response. Demonstrates the websocket-handler's bidirectional bridge: publish to `ws.send` to transmit an outbound frame, receive inbound frames as `ws.frame` events. The handler sends an event's whole payload as the frame.

```
exec-source (URL) ──> websocket-handler ──> exec-sink (print frames and closes)
                          ^       |
                          |       └─> exec-handler (send test message on connect)
                          └───────────┘
```

```bash
emergent --config ./config/examples/websocket-echo.toml
```

**What this demonstrates:** Bidirectional real-time communication. The WebSocket handler bridges the pub-sub world with the WebSocket world. This is the same pattern the slack-bot uses for Socket Mode.

---

## Advanced Examples

These examples combine SDK primitives with marketplace tools. Each guide lists the prerequisites for its pipeline.

### test-progress

Watch a Python handler publish each line of a live Rust test run to a
TypeScript sink. One run shares a trace from the trigger to the final status.
The sink reports missing lines separately from test failures. Follow the
[local setup and run guide](streaming.md#try-it-with-a-live-test-run).

---

### Bluesky Live

[Watch Starfield](https://starfield.govcraft.ai/) or [run it locally](../config/advanced-examples/bluesky-live/).
Each post gets a star. Replies orbit the star and reposts send out rings.
Switch to **Topic map** to explore related posts or **Flow** to compare
the volume of likes, replies, reposts and new posts.

When five or more distinct accounts react in ten seconds and the count
at least doubles from the previous ten seconds, the detector flags the post.
The once, join and timer handlers suppress duplicate alerts, match public
previews and trigger a follow-up against the recorded stream.
[Read how the ten-second check works](https://www.rodriguez.today/articles/starfield-next-ten-seconds).

![Bluesky Starfield with post text hidden](images/bluesky-starfield.png)

---

### Liquidity Ocean

[Run Liquidity Ocean](../config/advanced-examples/liquidity-ocean/) to
watch live bids and asks form two ridges over twelve seconds. WebSocket
handlers batch Coinbase and Kraken frames into ordered chunks. TypeScript
handlers track each order book and stream price bands to the SSE sink.
When a large price level shrinks, a separate handler reads twelve seconds
from the event store and streams a slow-motion replay beside the live view.

![A recorded Kraken ask drop plays beside the live BTC market](images/liquidity-replay.png)

---

### Weather radar

[Run the radar dashboard](../config/advanced-examples/radar/) to watch
a scan arrive through the 0.16.0 Python streaming API and the marketplace
SSE sink. The built-in Oregon replay lets you compare a full sweep with
the same sweep missing 120 rays.

![The Oregon replay with a missing radar sector](images/radar.png)

---

### Parcel sorter

[Open the sorting hall](../config/advanced-examples/parcel-sorter/) to see
how `once-handler`, `timer-handler` and `join-handler` handle duplicate,
delayed and missing scans. The browser sends the inputs and displays real
handler decisions from the SSE sink.

![The parcel sorter with two delayed parcels](images/parcel-sorter.png)

---

### WikiPulse

[Run WikiPulse](../config/advanced-examples/wikipulse/) to watch article
edits move from a Python source through the marketplace SSE sink to a
browser. Filter by language, hide bot edits and open any listed revision.
Each event carries a complete revision summary. A built-in recording also
lets you explore the dashboard offline.

![WikiPulse showing recorded Wikipedia edits by language](images/wikipulse.png)

---

### system-monitor

Six exec-sources poll system metrics (CPU, memory, load, disk usage, disk I/O, network I/O) on independent intervals. All converge on a stateful Python handler that computes per-second rates from cumulative counters, then fan out to a live SSE dashboard and console output.

```
exec-source (cpu)     ──┐
exec-source (memory)  ──┤
exec-source (load)    ──┤
exec-source (disk)    ──┼─> Python handler (stateful deltas) ──┬─> sse-sink (browser dashboard)
exec-source (disk-io) ──┤                                      └─> exec-sink (console)
exec-source (net-io)  ──┘
```

```bash
emergent marketplace install exec-source exec-sink sse-sink
emergent --config ./config/advanced-examples/system-monitor/emergent.toml
# Open http://localhost:8080 to see live metrics with sparkline charts
```

![System Monitor Dashboard](images/system-monitor.png)

**Patterns demonstrated:**

- **Fan-in**: Six independent sources converge on one handler. No routing logic needed -- they all publish metric types, the handler subscribes to all of them.
- **Fan-out**: One handler's output goes to multiple sinks simultaneously. Add a third sink (Slack alerts, file logging) by adding one `[[sinks]]` block.
- **Stateful handler**: The Python handler maintains state across messages to compute per-second deltas from cumulative OS counters. This is why it uses a custom SDK primitive instead of a stateless exec-handler.
- **Independent intervals**: Each source polls at its own rate. No orchestrator coordinating timing.
- **Decoupled extensibility**: Add a new metric source by adding one `[[sources]]` block. The handler and sinks do not change.

---

### game-of-life

Conway's Game of Life as an event-driven pipeline. A one-shot source seeds the grid, a timer drives generations, and a stateful Python handler evolves the world. Complex patterns -- gliders, oscillators, spaceships -- emerge from four simple rules applied to a pub-sub message stream.

```
exec-source (seed, one-shot) ──> Python handler (world state + rules) ──┬─> sse-sink (canvas)
exec-source (clock, 150ms)   ──┘                                        └─> exec-sink (console)
```

```bash
emergent --config ./config/advanced-examples/game-of-life/emergent.toml
# Open http://localhost:8082 to watch
```

![Game of Life](images/game-of-life.png)

Switch patterns with an environment variable:

```bash
LIFE_PATTERN=gosper-gun emergent --config ./config/advanced-examples/game-of-life/emergent.toml
```

Available patterns: `glider`, `blinker`, `pulsar`, `r-pentomino`, `acorn`, `gosper-gun`.

**Patterns demonstrated:**

- **Stateful transformation**: The Python handler maintains a full grid across messages, applying Game of Life rules on each tick.
- **One-shot seeding**: The seed source fires once and exits. The timer continues driving the simulation.
- **Real-time streaming**: The SSE sink pushes every generation to the browser. The canvas renders incrementally.
- **Environment-driven configuration**: `LIFE_PATTERN` selects the seed pattern without changing config or code.

---

### reaction-diffusion

The Gray-Scott model: two chemicals diffuse and react on a grid, creating Turing patterns -- the same math behind animal skin markings. A Rust script handler (using `cargo -Zscript`, no build step) computes the simulation with rayon parallelism across CPU cores, publishing each frame via SSE to a browser canvas.

```
exec-source (seed, one-shot) ──> Rust handler (Gray-Scott + rayon) ──> sse-sink (canvas)
exec-source (clock, 30ms)    ──┘
```

```bash
emergent --config ./config/advanced-examples/reaction-diffusion/emergent.toml
# Open http://localhost:8084 to watch patterns emerge
```

![Reaction-Diffusion](images/reaction-diffusion.png)

Switch presets:

```bash
RD_PRESET=maze emergent --config ./config/advanced-examples/reaction-diffusion/emergent.toml
```

Available presets: `mitosis`, `coral`, `maze`, `holes`, `ripple`, `spots`, `worms`.

Requires Rust nightly for `cargo -Zscript` (single-file scripts with inline dependencies).

**Patterns demonstrated:**

- **Rust script handler**: A single `.rs` file with inline `Cargo.toml` dependencies, run via `cargo +nightly -Zscript`. No workspace entry, no build step.
- **Parallel computation**: Rayon parallelizes the simulation across CPU cores. Each row of the 100x140 grid is computed independently.
- **Multi-SDK showcase**: The three advanced examples use three different handler approaches -- marketplace exec-handler (jq), Python SDK, and Rust script. Same engine, same protocol, best tool for each job.

---

## Composing Your Own Pipelines

The examples above demonstrate patterns you can combine:

| Pattern | How to Apply |
|---------|-------------|
| **Linear chain** | Source -> Handler -> Sink (basic-pipeline) |
| **Fan-in** | Multiple sources -> one handler (system-monitor) |
| **Fan-out** | One handler -> multiple sinks (system-monitor) |
| **Self-seeding loop** | System events trigger application logic (ouroboros-loop) |
| **Bidirectional bridge** | WebSocket/SSE handler bridges protocols (slack-bot) |
| **Stateful handler** | Custom SDK primitive maintains state (game-of-life) |
| **Model call** | llm-handler runs one inference per event (slack-bot) |

Start with exec primitives. When you need persistent state, custom protocols, or high-performance processing, reach for a custom SDK primitive. The mental model is the same either way: Sources publish, Handlers transform, Sinks consume.

---

## Secrets

Never hardcode tokens in TOML. Use environment variables -- the engine forwards the parent process environment to all primitives:

```bash
export SLACK_APP_TOKEN="xapp-..."
export SLACK_BOT_TOKEN="xoxb-..."
emergent --config ./emergent.toml
```

For production deployments, see [Configuration > Secrets](configuration.md#secrets) for systemd-creds (Linux) and Keychain (macOS) patterns.

---

## See Also

- [Verify an agent](agent-identity.md) with a short-lived credential, publish a proposal and check who signed in.

- [Getting Started](getting-started.md) -- Install, run your first pipeline, extend it
- [Concepts](concepts.md) -- Architecture, message flow, event sourcing
- [jev-handler](primitives/jev-handler.md) -- Typed questions, calibrated answers, routing on confidence
- [Configuration](configuration.md) -- All configuration options
