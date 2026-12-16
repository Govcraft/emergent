# Emergent

Compose AI-powered automations from CLI tools -- no framework required.

Any command-line tool -- an LLM, a classical ML model, a curl call to an API, a jq transformation -- becomes a composable building block. Wire them together in a TOML file. Emergent handles process lifecycle, message routing, and graceful shutdown. No Python framework. No boilerplate servers. No lock-in.

## New in 0.17.0

**Connect Claude Code to a running workflow.** The `mcp-server` handler
exposes only the topics you choose. Clients receive IDs and provenance,
fetch bodies separately and can propose an action for policy handlers to
decide. A [private replay grant](docs/event-replay.md) lets the bridge
recover retained events after a subscription ends.

**Turn telemetry into a decision.** The new `otel-source` receives local
OpenTelemetry logs, spans and metric points. The
[agent events example](docs/primitives/agent-events.md) counts distinct
failed tool calls and sends one alert to an MCP client. Prompts and raw
logs stay out of the alert.

**Verify publishers and recover connections.** Bind an
[Agent URI](docs/agent-identity.md) to an authenticated connection.
Rust, Python, TypeScript and Go also offer [opt-in retries](docs/sdks/reconnect.md)
for primitives that need to keep their state in memory.

**Limit stored history.** Set a time window, a target byte count or both.
You can [disable the second JSONL copy](docs/configuration.md#event-store-section)
and detect when older events have expired. See the
[upgrade notes](docs/releases/0.17.0.md) before changing retention or
upgrading Rust code that constructs configuration structs.

## More in marketplace 0.17.0

**Subscribe to MCP events.** Use `mcp-source` to receive a polling feed,
a push stream or signed webhooks. Route replay gaps and errors separately.
The [local tracker example](docs/primitives/mcp-events.md) runs on Emergent
0.16.0 with Python 3 and no external account.

**Alert once per burst.** [`threshold-handler`](docs/primitives/mcp-events.md#count-distinct-issues-with-threshold-handler)
counts distinct items per key. Set a minimum count, then optionally compare
it with the previous window to detect growth.

**Detect a stalled feed.** [`websocket-handler`](docs/primitives/mcp-events.md#detect-a-quiet-websocket-feed)
can signal a disconnect when inbound messages stop. Idle detection is opt-in.

## New in 0.16.0

**Watch results arrive.** A Source or Handler can stream parts of one result
on an ordinary topic. Subscribers can report gaps, idle timeouts and interrupted
runs. In the [test-progress example](docs/streaming.md#try-it-with-a-live-test-run),
a Python handler sends each line of Rust test output to a TypeScript sink.

**Diagnose missed messages.** All four SDKs count accepted, rejected and
unanswered publishes and bound socket writes by the request deadline.
[Configure per-connection rate limits](docs/configuration.md#ipc-rate-limits-and-streaming)
and distinguish a full broker mailbox from a full subscriber push queue.

**Check a deployment before launch.** [Validate TOML](docs/configuration.md#validation)
without starting any processes, route [logs to stdout](docs/configuration.md#logging)
and [query the live SQLite store](docs/configuration.md#event-store-section)
while the engine writes events.

See the [release notes](docs/releases/0.16.0.md) for upgrade instructions and
the Rust `EngineConfig` migration.

## What Makes This Different

| | LangChain / CrewAI | N8N / Make.com / Zapier | Bash scripts | Emergent |
|---|---|---|---|---|
| Add a new tool | Learn framework abstractions | Wait for a connector or write a custom node | Edit fragile glue code | If it has a CLI, it already works |
| Add a new model | Write an integration class | Use their AI node (limited models) | Change one command | Change one `args` line |
| Process crashes | Takes down the chain | Node fails, workflow retries from scratch | Silent failure, zombie processes | Isolated -- rest of pipeline stays alive |
| Graceful shutdown | Framework-dependent | Platform-managed (no control) | `kill -9` and hope | Three-phase drain with configurable shutdown deadlines |
| Language lock-in | Python only | JavaScript snippets (N8N) or none (Zapier/Make) | Bash only | Any language, any tool |
| Persistent connections | Custom async code | Not supported (trigger-and-run) | Manual backgrounding | WebSocket handler as a marketplace primitive |
| Feedback loops | Impossible (DAG) | Impossible (DAG) | Fragile (named pipes) | Native pub-sub routing |
| Version control | Python files in git | JSON blobs in a database | Shell scripts in git | TOML in git -- `git diff` shows topology changes |
| Infrastructure | Python runtime | Docker + PostgreSQL (N8N) or SaaS-only (Make/Zapier) | None, but no lifecycle | Single binary, no dependencies |
| Cost model | Free / API costs | Per-execution pricing or seat licenses | Free | Free |

## Patterns Other Frameworks Can't Express

Most workflow tools are DAG-based: directed acyclic graphs where data flows one way through a fixed sequence. Emergent uses pub-sub routing instead, which removes structural constraints that DAGs impose. Combined with process-per-primitive isolation and system event broadcasting, this enables patterns that are difficult or impossible in other tools.

### Feedback Loops

The [ouroboros example](config/examples/ouroboros-loop.toml) subscribes to its own output and feeds it back to the input — an infinite loop with an incrementing counter. DAG-based systems (Airflow, Step Functions, LangChain chains, N8N, Make.com, Zapier) forbid cycles by definition. Emergent's pub-sub routing has no such restriction: any primitive can subscribe to any message type, including those produced downstream.

```
http-source ──> handler (increment) ──> sink (print)
     ^                                └─> sink (curl back to source)
     └────────────────────────────────────┘
```

### System Events as Application Triggers

The engine broadcasts lifecycle events (`system.started.*`, `system.stopped.*`, `system.error.*`) into the same pub-sub fabric as application messages. Primitives can subscribe to them like any other event. The ouroboros loop seeds itself from `system.started.webhook` — no manual trigger, no external scheduler, no health-check polling. A handler could start processing only after a database sink reports ready, or alert when a source fails.

In Kubernetes you'd need readiness probes, init containers, and a separate monitoring stack. In Airflow you'd need an ExternalTaskSensor. Here it's one subscription line.

### Bidirectional Protocol Bridging

The [slack-bot](config/examples/slack-bot.toml) maintains a persistent WebSocket connection to Slack and bridges it into the pub-sub fabric. Inbound WebSocket frames become events. Publishing to a topic sends frames back over the same connection. This bridges WebSocket ↔ pub-sub ↔ HTTP in one TOML file.

This pattern works for any persistent-connection protocol: MQTT, gRPC streams, SSE. The websocket-handler is a reusable marketplace primitive — not custom integration code. In LangChain or CrewAI you'd need a separate WebSocket server, a queue, and glue code to connect them. In Airflow, Step Functions, N8N, Make.com, and Zapier, persistent connections are impossible — they're trigger-and-run systems that execute a workflow and exit. They cannot maintain a WebSocket that stays open across messages.

### Heterogeneous Fan-In Without Coordination

The [system-monitor](config/advanced-examples/system-monitor/) runs six sources polling different metrics at different intervals (CPU every 1s, disk every 2s). All converge on one handler with no merge node, no barrier, no synchronization — just subscription matching. Add a seventh metric source by adding one `[[sources]]` block. The handler and sinks don't change.

In Step Functions this requires a Parallel state with explicit branches and a join. In Airflow you need a join task. In N8N or Make.com you'd need a Merge node and carefully ordered branches. In bash you need background processes writing to named pipes. Here the engine handles routing.

### Polyglot Per-Step, Same Pipeline

The advanced examples use three different handler implementations in one project:

- **jq** via exec-handler for trivial JSON transforms (basic-pipeline)
- **Python** SDK handler for stateful computation (game-of-life, system-monitor)
- **Rust** script handler with rayon parallelism for compute-heavy simulation (reaction-diffusion)

All share the same message fabric, the same lifecycle management, the same event store. Pick the right tool for each step. AI frameworks are Python-only. N8N limits custom code to JavaScript snippets inside Code nodes. Make.com and Zapier limit you to their built-in connectors — if a connector doesn't exist, you're stuck with an HTTP request node and custom parsing. Container orchestrators can do polyglot but add per-step overhead (image pulls, container startup, networking). Emergent primitives are processes connected by Unix sockets — startup is instant.

### Process Crash Isolation

Each primitive runs as its own process. If step 7 (the LLM call) in the slack-bot hangs for 60 seconds, steps 1–6 and 8 keep running. The WebSocket stays connected. Slack envelopes keep getting acknowledged. Other messages queue up. When the LLM responds, the pipeline resumes.

In LangChain, a hung API call blocks the entire chain. In a bash pipeline, a hung command blocks the pipe. In Emergent, crash isolation is structural — you get it for free from the process-per-primitive model.

### Configuration as Complete Topology

The TOML file is the entire pipeline architecture. Every source, handler, sink, subscription, and publication is declared in one file. `git diff` shows exactly what changed. Code review covers both logic and topology in the same PR. There is nothing else to check — no scattered service configs, no class hierarchies, no DAG builder API.

N8N stores workflows as JSON in a PostgreSQL database. Make.com and Zapier store them in their cloud — you cannot export, diff, or version-control them meaningfully. Emergent workflows are plain text files that live in your repository alongside your code.

## Quick Start

```bash
# Arch Linux (AUR)
yay -S emergent-bin

# Cargo (any platform with Rust toolchain)
cargo install emergent-engine

# Or download a pre-built binary (Linux, macOS)
curl -LO https://github.com/Govcraft/emergent/releases/latest/download/emergent-x86_64-unknown-linux-gnu.tar.gz
tar xzf emergent-x86_64-unknown-linux-gnu.tar.gz
sudo mv emergent /usr/local/bin/

# Install pre-built primitives from the marketplace
emergent marketplace install exec-source exec-handler exec-sink
```

## The Slack Bot: An AI Chatbot in Pure TOML

This is an 8-step Claude-powered Slack chatbot. It connects via WebSocket, receives messages, sends them to Claude, and posts responses back. Zero application code -- just TOML, jq, curl, and a model call.

```
slack-connect ──> url-extractor ──> slack-ws ──> slack-ack (auto-ack envelopes)
                                       │
                                       └──> slack-extract ──> prepare-prompt ──> claude-respond ──> slack-poster
```

The key step -- sending a message to Claude -- is one exec-handler:

```toml
[[handlers]]
name = "claude-respond"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = [
    "-s", "slack.prompt",
    "--timeout", "60000",
    "--",
    "sh", "-c",
    "input=$(cat) && channel=$(echo \"$input\" | jq -r .channel) && text=$(echo \"$input\" | jq -r .text) && response=$(echo \"$text\" | claude -p 2>/dev/null) && jq -nc --arg channel \"$channel\" --arg text \"$response\" '{channel: $channel, text: $text}'"
]
subscribes = ["slack.prompt"]
publishes = ["slack.post"]
```

Want to use Ollama instead of Claude? Change one line:

```toml
# Claude
"... response=$(echo \"$text\" | claude -p 2>/dev/null) ..."

# Ollama (local)
"... response=$(echo \"$text\" | curl -s http://localhost:11434/api/generate -d \"{\\\"model\\\": \\\"llama3\\\", \\\"prompt\\\": \\\"$text\\\", \\\"stream\\\": false}\" | jq -r .response) ..."

# OpenAI-compatible API
"... response=$(echo \"$text\" | curl -s https://api.openai.com/v1/chat/completions -H \"Authorization: Bearer $OPENAI_API_KEY\" -H 'Content-Type: application/json' -d \"{\\\"model\\\": \\\"gpt-4\\\", \\\"messages\\\": [{\\\"role\\\": \\\"user\\\", \\\"content\\\": \\\"$text\\\"}]}\" | jq -r '.choices[0].message.content') ..."
```

The model behind the handler is incidental. Emergent manages the process, routes the messages, and handles the lifecycle. It does not know or care whether a handler runs a 400B parameter LLM or a hand-tuned regex.

[Full slack-bot config](config/examples/slack-bot.toml) | [Setup instructions](docs/examples.md#slack-bot)

## Tool-Agnostic by Design

The exec-handler pipes event payloads through any executable's stdin and publishes stdout as a new event. The tool is your choice:

```toml
# LLM: Claude CLI
args = ["--", "claude", "-p", "Summarize this JSON data"]

# LLM: Local Ollama via curl
args = ["--", "sh", "-c", "curl -s http://localhost:11434/api/generate -d '{\"model\":\"llama3\",\"prompt\":'$(cat)',\"stream\":false}' | jq .response"]

# Classical ML: Python scikit-learn model
args = ["--", "python3", "predict.py"]

# Data transformation: jq
args = ["--", "jq", ".data | map(select(.score > 0.8))"]

# System utility: any Unix command
args = ["--", "wc", "-l"]
```

Every tool gets the same lifecycle management, message routing, graceful shutdown, and event sourcing. Add a new step to your pipeline by adding a few lines of TOML. Remove a step by deleting them.

## Judgment as a Pipeline Step: jev-handler

Some steps are a judgment, not a transformation: is this message unwanted, which folder fits, how urgent is it. An LLM call answers in prose, and a confident-sounding answer looks the same as a guess. The marketplace `jev-handler` asks [TypeSafe System One](https://docs.typesafe.ai) (Jev) a fixed set of typed questions about each event and publishes answers with calibrated confidence, so your topology can route on a number.

```toml
# Ask the questions. One API call per event.
[[handlers]]
name = "judge"
path = "~/.local/share/emergent/primitives/bin/jev-handler"
args = ["-s", "mail.fetched", "--questions", "./questions.toml",
        "--state-pointer", "/body", "--publish-as", "mail.judged", "-e", "mail.judge-failed"]
subscribes = ["mail.fetched"]
publishes = ["mail.judged", "mail.judge-failed"]

# The policy is a jq selector. Changing a threshold is a config edit.
[[handlers]]
name = "route-confident"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "mail.judged", "--publish-as", "triage.confident",
        "--", "jq", "-c", "select(.answers.kind.confidence >= 0.9)"]
subscribes = ["mail.judged"]
publishes = ["triage.confident"]
```

The questions live in one TOML file, in three types: `noul` (yes/no, answered as a probability), `choice` (one option from a set, with the full distribution), and `score` (a position on an ordered rubric).

```toml
[questions.kind]
type = "choice"
instructions = "What kind of message is this?"
criteria = { phish = "Credential theft under a false identity.", cold_pitch = "Unsolicited sales.", personal = "Ordinary correspondence." }
```

- **The handler never decides.** It publishes the answers in the API's own shape, and `jq` routers turn confidence into behavior. The raw judgments stay reusable by any later subscriber.
- **Failure is an event.** A failed call publishes an error whose `error.kind` (`billing`, `rate_limited`, `invalid_request`, ...) tells a router whether to requeue, quarantine, or page a human.
- **The key stays out of your config.** It is read from the `TYPESAFE_API_KEY` environment variable only. There is no `--api-key` flag.

```bash
emergent marketplace install exec-source jev-handler exec-handler exec-sink
export TYPESAFE_API_KEY="..."
emergent --config ./config/examples/jev-triage/emergent.toml
```

[jev-handler guide](docs/primitives/jev-handler.md) | [Runnable triage example](config/examples/jev-triage/) | [Flag reference](https://github.com/Govcraft/emergent-primitives#jev-handler)

## How It Works: Three Primitives

```
Source ──publish──> Handler ──transform──> Sink
  │                    │                     │
  publish only         sub + publish         subscribe only
```

| Primitive | Subscribe | Publish | Purpose |
|-----------|-----------|---------|---------|
| Source    | No        | Yes     | Ingress: emit events (timers, webhooks, APIs) |
| Handler   | Yes       | Yes     | Transform: process and re-emit (filter, enrich, model call) |
| Sink      | Yes       | No      | Egress: consume events (logs, dashboards, API calls) |

That is the entire model. Every workflow is a composition of these three types. Sources cannot receive messages. Sinks cannot produce them. Handlers do both. This constraint makes pipelines predictable: you can read the TOML config and understand exactly what data flows where.

## Marketplace: Pre-Built Primitives

Install pre-built primitives and compose pipelines without writing code:

```bash
emergent marketplace list
emergent marketplace install exec-handler
emergent marketplace install exec-handler --version 0.12.0
emergent marketplace info exec-handler
```

The catalog is `index.toml` and `manifests.toml`, published as assets of the
[emergent-primitives](https://github.com/Govcraft/emergent-primitives/releases)
release and fetched over HTTPS. Installing a pinned version reads that release's
manifest and verifies the archive against that release's `checksums.txt`. Both
files are cached, so `list` and `info` still answer when you are offline, saying
how old the cached copy is. git is not required.

To host your own catalog, serve those two files and set `registry_url` in
`~/.config/emergent/marketplace.toml`. A URL ending in `/releases` is read as a
GitHub release page; anything else is read as a static host, where a pinned
version lives under `v<version>/`.

| Primitive | Kind | Description |
|-----------|------|-------------|
| `exec-source` | Source | Run any shell command on an interval, emit output as events |
| `http-source` | Source | Receive HTTP webhooks |
| [`otel-source`](docs/primitives/agent-events.md) | Source | Receive local OTLP/HTTP logs, spans and metric points |
| [`mcp-source`](docs/primitives/mcp-events.md) | Source | Subscribe to MCP events by polling, push stream or signed webhook |
| `exec-handler` | Handler | Pipe event payloads through any executable |
| [`join-handler`](docs/primitives/durable-handlers.md) | Handler | Collect distinct results and route incomplete joins separately |
| [`timer-handler`](docs/primitives/durable-handlers.md) | Handler | Detect silence with a per-key deadline that progress can extend |
| [`once-handler`](docs/primitives/durable-handlers.md) | Handler | Forward the first occurrence of a key within a retention window |
| [`threshold-handler`](docs/primitives/mcp-events.md#count-distinct-issues-with-threshold-handler) | Handler | Report count or growth crossings in adjacent sliding windows |
| `jev-handler` | Handler | Ask TypeSafe System One (Jev) typed questions about each payload, publish calibrated answers |
| [`llm-handler`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/llm-handler/) | Handler | Run one model inference per message and publish text, tool calls and usage |
| [`budget-handler`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/budget-handler/) | Handler | Check a per-key inference budget before dispatch and record model usage in SQLite |
| [`sandbox-handler`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/sandbox-handler/) | Handler | Run one trusted, fixed JSON tool in a fresh process per call |
| [`mcp-server`](docs/primitives/agent-events.md) | Handler | Expose approved events, replay and action proposals to MCP clients |
| [`mcp-handler`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/mcp-handler/) | Handler | Discover or call allowlisted MCP tools on a configured stdio or HTTP server |
| [`cedar-handler`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/cedar-handler/) | Handler | Evaluate Cedar authorization and distinguish default denial from explicit forbids |
| [`permission-handler`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/permission-handler/) | Handler | Find explicit permissions for a proposed action |
| [`prohibition-handler`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/prohibition-handler/) | Handler | Find prohibitions for a proposed action |
| [`obligation-handler`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/obligation-handler/) | Handler | Track duties through fulfillment, release, missed deadlines and late evidence |
| [`violation-handler`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/violation-handler/) | Handler | Report observed actions that breach a prohibition |
| `stream-runner` | Handler | Emit a JSON collection one item at a time with ack-based flow control |
| `websocket-handler` | Handler | Bidirectional WebSocket bridge with optional frame batching and idle detection |
| `exec-sink` | Sink | Pipe event payloads through any executable (fire-and-forget) |
| [`audit-sink`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/audit-sink/) | Sink | Record redacted events in a tamper-evident JSON Lines trail and verify it offline |
| `sse-sink` | Sink | Send events, stream chunks and gap reports to browsers via Server-Sent Events |
| `topology-viewer` | Sink | Real-time D3.js pipeline visualization |

## Zero-Code Pipeline Examples

### Basic Pipeline

Run `date` every 3 seconds, transform with jq, pretty-print the result:

```toml
[engine]
name = "basic-pipeline"
socket_path = "auto"

[[sources]]
name = "ticker"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "date", "--interval", "3000"]
publishes = ["exec.output"]

[[handlers]]
name = "transform"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "exec.output", "--publish-as", "data.transformed", "--", "jq", "-c", ". + {transformed: true}"]
subscribes = ["exec.output"]
publishes = ["data.transformed"]

[[sinks]]
name = "printer"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "data.transformed", "--", "jq", "."]
subscribes = ["data.transformed"]
```

```bash
emergent marketplace install exec-source exec-handler exec-sink
emergent --config ./config/examples/basic-pipeline.toml
```

### AI Chatbot (Slack)

Eight marketplace primitives, zero custom code. See [slack-bot.toml](config/examples/slack-bot.toml).

### Jev Triage

Reads a message, asks Jev three typed questions about it, and routes the verdict into a confidence band with `jq` selectors. Needs a `TYPESAFE_API_KEY`. See [jev-triage/](config/examples/jev-triage/) and the [jev-handler guide](docs/primitives/jev-handler.md).

### Calendar Agent

Runs a tool-using agent against a local Qwen model in five steps, from a single lookup to a graded regression test. The calendars and booking desk are `jq` fixtures, so the agent's tool calls never reach a real system. A grader subscribes to the final answer and checks the ordered tool results. See [calendar-agent/](config/examples/calendar-agent/).

### Self-Seeding Loop

Subscribes to its own startup event, bootstraps a loop that circulates forever with an incrementing counter. See [ouroboros-loop.toml](config/examples/ouroboros-loop.toml).

### WebSocket Echo

Connects to a WebSocket echo server, sends a message, prints the round-trip response. See [websocket-echo.toml](config/examples/websocket-echo.toml).

## Advanced Examples

Pipelines demonstrating fan-in, fan-out, stateful transformation, and real-time browser visualization.

| Example | What It Demonstrates |
|---------|---------------------|
| [Liquidity Ocean](config/advanced-examples/liquidity-ocean/) | Replay the moment a large order shrinks while two live order books keep moving |
| [Weather radar](config/advanced-examples/radar/) | Draw live NOAA radar scans as chunks arrive, replay a recorded sweep and see a missing sector |
| [Starfield](config/advanced-examples/bluesky-live/) | Detect bursts on Bluesky, map posts by topic and check which bursts last |
| [Parcel sorter](config/advanced-examples/parcel-sorter/) | Run three conveyor belts to see duplicate filtering, delay warnings and timed joins in action |
| [WikiPulse](config/advanced-examples/wikipulse/) | Watch Wikipedia edits by language as a Python source streams revisions to a browser through the SSE sink |
| [system-monitor](config/advanced-examples/system-monitor/) | Six metric sources fan into a stateful Python handler, fan out to an SSE dashboard and console |
| [game-of-life](config/advanced-examples/game-of-life/) | Conway's Game of Life as a pub-sub pipeline -- gliders emerge from four rules applied to a message stream |
| [reaction-diffusion](config/advanced-examples/reaction-diffusion/) | Gray-Scott Turing patterns computed by a parallel Rust handler, streamed to a browser canvas via SSE |

[![Starfield showing a burst of reactions to a Bluesky post with the text hidden](docs/images/bluesky-starfield.png)](https://starfield.govcraft.ai/)
*Each star is a Bluesky post. [Watch Starfield live](https://starfield.govcraft.ai/) or [follow one burst through the topology](config/advanced-examples/bluesky-live/#follow-one-burst-through-the-topology).*

![A striped wedge marks missing radar coverage in the Oregon replay](docs/images/radar.png)
*A missing sector stays visible even when the stream ends successfully.*

![WikiPulse showing the size and direction of Wikipedia edits](docs/images/wikipulse.png)
*Each trail represents one revision. Larger changes reach deeper rings.*

![System Monitor Dashboard](docs/images/system-monitor.png)
*Six metric sources fan into a stateful handler, fan out to a live SSE dashboard*

![Game of Life](docs/images/game-of-life.png)
*Gliders and oscillators emerge from four rules applied to a pub-sub message stream*

![Reaction-Diffusion](docs/images/reaction-diffusion.png)
*Gray-Scott Turing patterns computed by a parallel Rust handler*

```bash
emergent marketplace install exec-source exec-sink sse-sink
emergent --config ./config/advanced-examples/game-of-life/emergent.toml
# Open http://localhost:8082 to watch
```

See the [Examples Guide](docs/examples.md) for full setup instructions and pattern explanations.

## Topology Viewer

See your running pipeline -- nodes, subscriptions, and process state -- in real time:

![Emergent Topology Viewer](docs/images/topology-viewer.png)

```bash
emergent marketplace install topology-viewer
```

## Verify who published an event

With [Agent URI verification](docs/agent-identity.md) enabled, a managed
primitive or external client proves its identity on each new connection.
The engine records the verified publisher in `metadata.verified_agent` before
delivery and storage. Rust, Python, TypeScript and Go expose that record directly.

Keep authority in the topology. An assistant can have a signed identity and
permission to publish `action.proposed` while `authorization.granted` stays
with a policy handler. The [setup guide](docs/agent-identity.md) walks through
issuing a credential and checking both outcomes on a private socket.

## Write Your Own Primitives

When exec primitives are not enough -- you need persistent state across messages, custom protocols, or high-performance processing -- write a custom primitive in any supported language. The SDKs for Rust, TypeScript, Python, and Go expose identical patterns.

### Scaffold a Primitive

```bash
# Interactive wizard
emergent scaffold

# Or use flags
emergent scaffold -t handler -n my_filter -l python -S timer.tick -p timer.filtered
```

### TypeScript

```typescript
import { runSink } from "jsr:@govcraft/emergent";

await runSink("my_sink", ["sensor.reading"], async (msg) => {
  const data = msg.payloadAs<{ temperature: number }>();
  console.log(`Temperature: ${data.temperature}`);
});
```

### Python

```python
from emergent import run_handler, create_message

async def enrich(msg, handler):
    data = msg.payload_as(dict)
    enriched = {**data, "processed_by": "python"}
    await handler.publish(
        create_message("data.enriched").caused_by(msg.id).payload(enriched)
    )

import asyncio
asyncio.run(run_handler("enricher", ["data.raw"], enrich))
```

### Rust

```rust
use emergent_client::{EmergentSource, EmergentMessage};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = EmergentSource::connect("my_source").await?;

    let message = EmergentMessage::new("sensor.reading")
        .with_payload(json!({"temperature": 72.5}));

    source.publish(message).await?;
    Ok(())
}
```

### Go

```go
package main

import (
    "context"
    emergent "github.com/govcraft/emergent/sdks/go"
)

func main() {
    emergent.RunSource("my_source", func(ctx context.Context, source *emergent.EmergentSource) error {
        msg, _ := emergent.NewMessage("sensor.reading")
        msg.WithPayload(map[string]any{"temperature": 72.5})
        return source.Publish(msg)
    })
}
```

### Recovering an SDK connection

A primitive that loads an expensive model or cache can keep it in memory
across a short connection loss. The opt-in [reconnecting runners](docs/sdks/reconnect.md)
in Rust, Python, TypeScript and Go share a bounded retry budget across the run.
Handlers and sinks can restore their original subscriptions. Events missed
during a gap stay missed, and the SDK never resends an unacknowledged publish.
Use SDK 0.17.0 or later. Existing clients keep their current lifecycle.

## Building with a Coding Agent

A coding agent left to its defaults will wrap your whole workflow in one `exec-handler` and call it a pipeline. It runs, and it throws away everything the engine gives you: nothing inside that step is observable, extensible, resumable, or swappable.

The [Emergent skill](skills/emergent/) helps coding agents choose primitives, define events and keep routing in the topology. It includes [the flag index](skills/emergent/references/marketplace.md), [payload contracts](skills/emergent/references/primitives.md) and [agent, evaluation and policy patterns](skills/emergent/references/agents.md).

Starting with marketplace v0.16.0, [marketplace releases](https://github.com/Govcraft/emergent-primitives/releases) include `emergent-skill.zip` and `emergent-skill.zip.sha256`. Verify the checksum and extract the archive into your skills directory. It contains one `emergent/` folder. To use the source checkout instead, copy the directory below.

Install it where your agent looks for skills. For Claude Code:

```bash
git clone --depth 1 https://github.com/govcraft/emergent /tmp/emergent

cp -r /tmp/emergent/skills/emergent ~/.claude/skills/   # every project
cp -r /tmp/emergent/skills/emergent .claude/skills/     # or this project only
```

The skill is a plain directory with a `SKILL.md` and a `references/` folder, so any agent that reads the Agent Skills format can use it from its own skills directory. It activates on its own when Emergent, `emergent.toml`, or a pipeline that will run on Emergent comes up.

## Features

- **Tool-agnostic composition**: Any CLI tool or API call becomes a pipeline building block via exec primitives
- **TOML-as-architecture**: Your config file is your entire pipeline topology -- readable, auditable, versionable
- **Built-in marketplace**: Install pre-built primitives as binaries with `emergent marketplace install`
- **Calibrated judgment**: `jev-handler` turns typed questions about an event into confidence-scored answers you route on with `jq`
- **Process isolation**: Each primitive runs as its own process -- a crashed model call cannot take down the pipeline
- **[Event history](docs/configuration.md#event-store-section)** in SQLite with optional JSON Lines logs, age and size limits, and an eviction marker for readers
- **Graceful lifecycle management**: Three-phase shutdown (sources stop, handlers drain, sinks drain)
- **Polyglot SDKs**: Write custom primitives in Rust, TypeScript, Python, or Go when exec is not enough
- **Simple IPC protocol**: MessagePack over Unix sockets -- no distributed systems setup

## Documentation

- [0.17.0 release notes](docs/releases/0.17.0.md) for identity, replay, storage limits, SDK recovery and the new marketplace primitives
- [0.16.0 release notes](docs/releases/0.16.0.md) for streaming, publish outcomes, operational changes and migration
- **[Getting Started](docs/getting-started.md)** -- Install, run your first pipeline, extend it
- **[Examples](docs/examples.md)** -- Zero-code pipelines and advanced patterns
- **[Concepts](docs/concepts.md)** -- Architecture, message flow, event sourcing
- **[Primitives](docs/primitives/)** -- Reference for Sources, Handlers, Sinks
- **[Durable handlers](docs/primitives/durable-handlers.md)** for joins, deadlines, deduplication and restart behavior
- **[Private event replay](docs/event-replay.md)** for managed subscribers and the local MCP server
- **[Agent events](docs/primitives/agent-events.md)** for OpenTelemetry intake, alert rules and MCP subscriptions
- **[Event storage](docs/configuration.md#event-store-section)** for retention, byte targets and expiry markers
- **[MCP events and alerts](docs/primitives/mcp-events.md)** for subscriptions, threshold crossings and WebSocket idle detection
- **[jev-handler](docs/primitives/jev-handler.md)** -- Typed questions, calibrated answers, routing on confidence
- **[Streaming delivery](docs/streaming.md)** for incremental results, gap detection and a live test runner
- **[Configuration](docs/configuration.md)** -- All configuration options
- **[Verified agent identities](docs/agent-identity.md)** for connection proofs, topic grants and publisher provenance
- **[SDK connection recovery](docs/sdks/reconnect.md)** for retry limits, subscription recovery and gaps in delivery
- **[SDKs](docs/sdks/)** -- Rust, TypeScript, Python, Go
- **[Agent Skill](skills/emergent/)** -- Teach a coding agent to build idiomatic topologies

## Requirements

The engine is a single pre-built binary. No Rust toolchain required.

To write custom primitives, install the SDK for your language:
- **TypeScript**: Deno 1.40+
- **Python**: Python 3.11+ with uv
- **Rust**: Rust 1.75+
- **Go**: Go 1.23+

## License

MIT
