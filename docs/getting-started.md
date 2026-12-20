# Getting Started

Run a command every five seconds, then change how its output appears.
This tutorial uses `date` and [jq](https://jqlang.org/) on Linux or macOS.
For the [issue tracker](../README.md#try-the-issue-tracker), install the engine,
check the paths in step 2 and return to the tracker instructions.

## 1. Install the Engine

Choose one installation method.

- **Prebuilt binary.** Open the [latest release](https://github.com/Govcraft/emergent/releases/latest).
  Download the `.tar.gz` for your platform and its matching `.sha256` file.
  Verify the archive, then extract the `emergent` executable into a directory
  on your `PATH`.
- **Arch Linux.** Install [`emergent-bin`](https://aur.archlinux.org/packages/emergent-bin)
  from the AUR.
- **Cargo.** With a stable Rust toolchain, run `cargo install --locked emergent-engine`.
- **Source checkout.** Run `cargo build --locked --release -p emergent-engine`
  at the repository root. The executable is `target/release/emergent`.

For a prebuilt binary, match the end of the archive name to your platform.

| Platform | Filename ending |
| --- | --- |
| Linux on Intel or AMD | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux on ARM64 | `aarch64-unknown-linux-gnu.tar.gz` |
| macOS on Apple silicon | `aarch64-apple-darwin.tar.gz` |
| macOS on Intel | `x86_64-apple-darwin.tar.gz` |

Run `emergent --version` to check that your shell can find the engine.

## 2. Install Marketplace Primitives

The examples use the default Linux paths. When your installation differs,
replace the directory in each `path` entry, keeping the executable name.

| System | Marketplace binary directory |
| --- | --- |
| Linux | `~/.local/share/emergent/primitives/bin/` |
| Linux with `XDG_DATA_HOME` set | `$XDG_DATA_HOME/emergent/primitives/bin/` (use the expanded path in TOML) |
| macOS | `~/Library/Application Support/ai.govcraft.emergent/primitives/bin/` |

For the command-line tutorial, install the three primitives that run commands.

```sh
emergent marketplace install exec-source exec-handler exec-sink
```

Run `emergent marketplace list` to [browse the catalog](https://github.com/Govcraft/emergent-primitives#available-primitives).
The [issue tracker](primitives/mcp-events.md) and [Claude Code alerts](primitives/agent-events.md)
examples have their own installation commands.

<details>
<summary>Version pinning, offline use and private catalogs</summary>

Pass `--version` when installing a single primitive to select a release.
The engine reads that release's manifest and verifies the download against
its `checksums.txt`. The `list` and `info` commands can use cached data
offline and report its age.

To host a catalog, serve `index.toml` and `manifests.toml` over HTTPS and set
`registry_url` in the marketplace configuration file. On Linux the default
location is `~/.config/emergent/marketplace.toml`. A base URL ending in
`/releases` selects GitHub release assets. A static host serves the current
catalog at its root and pinned catalogs under `v<version>/`.

</details>

## 3. Run Your First Pipeline

In an empty directory, save this as `emergent.toml`. The source runs
`date` every five seconds. The sink passes its output to `jq` for display.

```toml
[engine]
name = "my-pipeline"
socket_path = "auto"
api_port = 0

[[sources]]
name = "ticker"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "date", "--interval", "5000"]
publishes = ["exec.output", "exec.error", "exec.exit"]

[[sinks]]
name = "printer"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "exec.output", "--", "jq", "."]
subscribes = ["exec.output"]
```

Check the configuration, then start the engine.

```sh
emergent validate --config emergent.toml
emergent --config emergent.toml
```

You should see a record like this every five seconds.

```json
{
  "command": "date",
  "exit_code": 0,
  "stdout": "Thu Mar 13 17:23:50 UTC 2025\n"
}
```

Press Ctrl+C to stop. The engine stops the source first so the sink can
finish processing events already in flight.

## 4. Add a Transformation Step

Add this handler to `emergent.toml`. With `unwrap_stdout = true`, the
handler receives the date string. The `jq` expression removes the trailing
newline and builds a new object.

```toml
[[handlers]]
name = "transform"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "exec.output", "--publish-as", "data.transformed",
        "--", "jq", "-c", '{date: rtrimstr("\n"), processed: true}']
unwrap_stdout = true
subscribes = ["exec.output"]
publishes = ["data.transformed", "exec.error"]
```

In the existing `printer` sink, replace the `args` and `subscribes` lines
so the printer listens for the handler's result.

```toml
args = ["-s", "data.transformed", "--", "jq", "."]
subscribes = ["data.transformed"]
```

Validate and run the workflow again. Each record now has two fields.

```json
{
  "date": "Thu Mar 13 17:23:50 UTC 2025",
  "processed": true
}
```

---

## 5. Build an AI Pipeline

Here is a concrete example: a pipeline that generates data and sends it through an LLM for analysis.

```toml
[engine]
name = "ai-pipeline"
socket_path = "auto"

# Generate system stats every 30 seconds
[[sources]]
name = "stats"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--shell", "sh", "--command", "uptime | jq -Rc '{uptime: .}'", "--interval", "30000"]
publishes = ["system.stats"]

# Send to an LLM for analysis
[[handlers]]
name = "analyzer"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = [
    "-s", "system.stats",
    "--publish-as", "analysis.result",
    "--timeout", "30000",
    "--",
    "sh", "-c", "jq -r .uptime | claude -p 'Briefly analyze this system load. Flag anything concerning.' 2>/dev/null"
]
subscribes = ["system.stats"]
publishes = ["analysis.result"]

# Print the analysis
[[sinks]]
name = "output"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "analysis.result", "--", "jq", "-r", "."]
unwrap_stdout = true
subscribes = ["analysis.result"]
```

Swap the LLM by changing the handler's command:

```toml
# Use local Ollama instead of Claude
args = ["--", "sh", "-c", "input=$(cat) && curl -s http://localhost:11434/api/generate -d '{\"model\":\"llama3\",\"prompt\":'\"$input\"',\"stream\":false}' | jq -r .response"]

# Use a Python ML model instead of an LLM
args = ["--", "python3", "analyze.py"]

# Use a simple heuristic
args = ["--", "sh", "-c", "jq -r '.uptime' | awk '{if ($NF > 2.0) print \"HIGH LOAD\"; else print \"OK\"}'"]
```

The model or tool behind the handler is your choice. Emergent does not know or care what runs inside -- it manages the process, routes the messages, and handles the lifecycle.

### When the Step Is a Judgment

An LLM answers in prose, which you then have to parse and trust. When the step is a judgment (is this unwanted, which category fits, how urgent is it), the marketplace `jev-handler` asks [TypeSafe System One](https://docs.typesafe.ai) a fixed set of typed questions and publishes answers with calibrated confidence. A `jq` selector then routes on the number:

```toml
[[handlers]]
name = "judge"
path = "~/.local/share/emergent/primitives/bin/jev-handler"
args = ["-s", "exec.output", "--questions", "./questions.toml", "--state-pointer", "/stdout"]
subscribes = ["exec.output"]
publishes = ["jev.answered", "jev.error"]

[[handlers]]
name = "route-confident"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "jev.answered", "--publish-as", "triage.confident",
        "--", "jq", "-c", "select(.answers.kind.confidence >= 0.9)"]
subscribes = ["jev.answered"]
publishes = ["triage.confident"]
```

The API key comes from the `TYPESAFE_API_KEY` environment variable. The [jev-handler guide](primitives/jev-handler.md) explains the questions file and the answer shapes, and [`config/examples/jev-triage/`](../config/examples/jev-triage/) is a complete topology you can run.

---

## 6. Understanding the Configuration

**The configuration file is your architecture diagram.** Everything about your pipeline lives in one TOML file: which processes run, what they publish and subscribe to, how they connect. New team members can read this file and understand your entire workflow -- no code diving required.

### Engine Settings

```toml
[engine]
name = "emergent"
socket_path = "auto"              # XDG-compliant default
api_port = 8891                   # HTTP topology API (0 to disable)
```

### Event Store

```toml
[event_store]
json_log_dir = "./logs"           # Append-only JSON logs (one per day)
sqlite_path = "./events.db"       # Structured storage for queries
retention_days = 30                # Days of events to keep (0 keeps everything)
```

Use the event store to trace causation chains and inspect recorded messages. A broker reply alone cannot confirm storage or subscriber delivery. Day-based retention runs at startup and once a day.

For a fast feed, replace `retention_days` with `retention = "15m"`, add `max_size = "1GiB"` and set `json_log = false` if you only need SQLite. The [event store guide](configuration.md#event-store-section) covers version requirements, disk space and detecting expired history.

### The Three Primitive Types

```toml
# Sources: publish only. Bring data into the system.
[[sources]]
name = "timer"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "date", "--interval", "5000"]
publishes = ["timer.tick"]

# Handlers: subscribe and publish. Transform data.
[[handlers]]
name = "filter"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "timer.tick", "--publish-as", "timer.filtered", "--", "jq", "."]
subscribes = ["timer.tick"]
publishes = ["timer.filtered"]

# Sinks: subscribe only. Consume data (output, store, forward).
[[sinks]]
name = "console"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "timer.filtered", "--", "jq", "."]
subscribes = ["timer.filtered"]
```

The `path` field points to any executable: a marketplace binary, a compiled Rust program, `python3`, `deno`, or any other command. The engine spawns each primitive as a child process.

See the [Configuration Reference](configuration.md) for all options.

---

## 7. The Three Primitives: Mental Model

Every component fits one of three roles:

- **Source**: Publishes events into the system. Cannot receive messages. Examples: timers, webhooks, file watchers, API pollers.
- **Handler**: Subscribes to events, processes them, publishes new events. This is where transformation logic lives -- filtering, enrichment, model inference, routing.
- **Sink**: Subscribes to events, produces side effects. Cannot publish. Examples: console output, file logging, HTTP calls, database writes, Slack posts.

**Startup order**: Sinks start first (ready to receive), then Handlers, then Sources (produce only when pipeline is ready).

During an orderly shutdown, sources stop first, handlers drain pending work and sinks flush remaining output. A process or connection failure can still interrupt delivery.

Rust, TypeScript, Python, Go and C# use the same three roles.

---

## 8. When to Write Custom Primitives

The exec primitives handle most use cases: any CLI tool becomes a pipeline building block. Write a custom primitive when you need:

- **Persistent state across messages**: exec-handler is stateless (each message spawns a fresh process). A custom handler can maintain state in memory.
- **Custom protocols**: Binary protocols, streaming connections, or anything beyond stdin/stdout piping.
- **High-performance processing**: Eliminate per-message process spawn overhead for high-throughput workloads.
- **Complex async logic**: Long-running connections, concurrent processing, backpressure.

For expensive in-memory state, [opt into connection recovery](sdks/reconnect.md) to survive short socket interruptions. Handlers and sinks can restore their subscriptions. Check for gaps if you need a complete history.

### Scaffold a Custom Primitive

```bash
# Interactive wizard -- pick language, type, message types
emergent scaffold

# Or script it
emergent scaffold -t handler -n my_filter -l python -S timer.tick -p timer.filtered

# Generate a C# file with an inline NuGet dependency
emergent scaffold -t sink -n tick_log -l csharp -S timer.tick
```

### Install an SDK

For C#, [build and run the single-file example](../config/examples/csharp/)
with the Linux or macOS .NET 10 SDK. On Windows, install the Linux SDK
in the same WSL 2 distribution as Emergent.

```bash
# TypeScript (Deno)
deno add jsr:@govcraft/emergent

# Python
pip install emergent-client    # or: uv add emergent-client

# Rust
cargo add emergent-client tokio serde_json --features tokio/full

# Go
go get github.com/govcraft/emergent/sdks/go
```

### Quick Examples

**Python Handler** (stateful -- maintains a running average):

```python
from emergent import run_handler, create_message

readings = []

async def process(msg, handler):
    data = msg.payload_as(dict)
    readings.append(data["value"])
    avg = sum(readings) / len(readings)
    await handler.publish(
        create_message("sensor.average")
        .caused_by(msg.id)
        .payload({"average": avg, "count": len(readings)})
    )

import asyncio
asyncio.run(run_handler("averager", ["sensor.reading"], process))
```

**TypeScript Sink**:

```typescript
import { runSink } from "jsr:@govcraft/emergent";

await runSink("my_sink", ["analysis.result"], async (msg) => {
  const data = msg.payloadAs<{ summary: string }>();
  console.log(`Analysis: ${data.summary}`);
});
```

The SDK helpers (`run_source`, `run_handler`, `run_sink`) handle connection, signal handling, and graceful shutdown. You write only the business logic.

See the full [SDK documentation](sdks/) for API references in all five languages.

---

## 9. Next Steps

[Run a live test stream](streaming.md#try-it-with-a-live-test-run) to see
one result arrive across two SDKs. Before deployment, [validate the config](configuration.md#validation),
[choose a logging destination](configuration.md#logging) and
[plan a consistent backup](configuration.md#event-store-section).
The [0.16.0 upgrade guide](releases/0.16.0.md) covers request deadlines,
publish counters and rate limits.

**Explore the examples:**
- [Weather radar](../config/advanced-examples/radar/) draws live NOAA scans in chunks and includes a recorded sweep.
- [WikiPulse](../config/advanced-examples/wikipulse/) displays Wikipedia edits in a browser through the SSE sink.
- [Examples Guide](examples.md) -- Zero-code pipelines (including the full Slack bot) and advanced patterns (fan-in, fan-out, stateful handlers, real-time visualization)

**Learn the architecture:**
- [Verify an agent](agent-identity.md) and grant it only the topics it needs.
- [Concepts](concepts.md) -- Three-primitive model, message format, event sourcing, lifecycle management

**Reference:**
- [Configuration](configuration.md) -- All TOML options, secrets management, multi-language paths
- [Primitives](primitives/) -- Source, Handler, and Sink reference
- [SDKs](sdks/) for Rust, TypeScript, Python, Go and C#

**Start building:** identify your Sources (where does data come from?), Handlers (what processing is needed?), and Sinks (where does output go?). Start with exec primitives. Reach for custom SDK primitives only when you need persistent state, custom protocols, or high-performance processing.
