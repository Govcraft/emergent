# Emergent Implementation Templates

## Marketplace Primitive Patterns (Zero Code)

Every block declares each topic its primitive publishes on, so these run
unchanged under `enforce_declarations = "strict"`. `exec-source` publishes
stdout, stderr and the exit status, in that order, and `exec-handler` publishes
its output and its error.

### Basic Pipeline: Poll → Transform → Print

```toml
[engine]
name = "basic-pipeline"
socket_path = "auto"

[[sources]]
name = "ticker"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "date", "--interval", "3000"]
publishes = ["time.read", "time.stderr", "time.exited"]

[[handlers]]
name = "transform"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "time.read", "--", "jq", "-c", ". + {transformed: true}"]
subscribes = ["time.read"]
publishes = ["data.transformed", "transform.failed"]

# Print each result, and any failure.
[[sinks]]
name = "printer"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "data.transformed", "-s", "time.stderr", "-s", "transform.failed", "--", "jq", "."]
subscribes = ["data.transformed", "time.stderr", "transform.failed"]
```

### API Polling → Filter → Alert

```toml
[engine]
name = "api-monitor"
socket_path = "auto"

# Poll an API every 30 seconds. `pipefail` makes a failed curl a non-zero exit
# instead of an empty success.
[[sources]]
name = "api-poll"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--shell", "bash", "--interval", "30000", "--command",
  '''set -o pipefail; curl -sf https://api.example.com/status | jq -c .''']
publishes = ["api.status", "api.poll-stderr", "api.poll-exited"]

# Filter: only pass through errors. `unwrap_stdout` hands the handler the
# parsed status instead of the exec-source envelope.
[[handlers]]
name = "error-filter"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "api.status", "--", "jq", "-c", 'select(.status != "ok")']
unwrap_stdout = true
subscribes = ["api.status"]
publishes = ["api.error", "filter.failed"]

# Alert via webhook
[[sinks]]
name = "alerter"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "api.error", "--", "bash", "-c",
  '''set -o pipefail; jq -c . | curl -sf -X POST -H 'Content-Type: application/json' -d @- https://hooks.slack.com/services/YOUR/WEBHOOK/URL''']
subscribes = ["api.error"]
```

### HTTP Webhook → LLM → Response

A plain model request needs no CLI agent and no shell. `llm-handler` reads
`ANTHROPIC_API_KEY` from the engine's environment and exits at startup without
it, which the engine reports as `system.error.answer`.

```toml
[engine]
name = "ai-webhook"
socket_path = "auto"

[[sources]]
name = "webhook"
path = "~/.local/share/emergent/primitives/bin/http-source"
args = ["--port", "8080"]
publishes = ["http.request"]

# Shape the request. llm-handler refuses unknown top-level fields, so anything
# to carry through goes inside `context`.
[[handlers]]
name = "extract"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "http.request", "--", "jq", "-c",
        '{prompt: (.body.question // .body.text // (.body | tostring)), context: {path: .path}}']
subscribes = ["http.request"]
publishes = ["ai.requested", "ai.request-invalid"]

[[handlers]]
name = "answer"
path = "~/.local/share/emergent/primitives/bin/llm-handler"
args = ["-s", "ai.requested", "--provider", "anthropic", "--model", "claude-haiku-5-5",
        "--max-tokens", "1024", "--timeout", "60000"]
subscribes = ["ai.requested"]
publishes = ["ai.answered", "ai.failed"]

# The reply is in `.text`. Failures arrive with `.error.kind`.
[[sinks]]
name = "printer"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "ai.answered", "-s", "ai.failed", "-s", "ai.request-invalid", "--", "jq", "."]
subscribes = ["ai.answered", "ai.failed", "ai.request-invalid"]
```

### WebSocket Bridge

```toml
[engine]
name = "ws-bridge"
socket_path = "auto"
api_port = 0

# Emit the connect command.
[[sources]]
name = "connector"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "echo", "--args", '{"url":"wss://example.com/ws"}']
publishes = ["ws.connect", "connector.stderr", "connector.exited"]

# `unwrap_stdout` reads the URL out of the source's stdout. The handler always
# subscribes to its connect, send and disconnect topics, so declare all three.
[[handlers]]
name = "ws"
path = "~/.local/share/emergent/primitives/bin/websocket-handler"
args = ["--prefix", "ws"]
unwrap_stdout = true
subscribes = ["ws.connect", "ws.send", "ws.disconnect"]
publishes = ["ws.connected", "ws.frame", "ws.closed", "ws.disconnected", "ws.error"]

# React to connection: send a message. The whole payload is sent as the frame.
[[handlers]]
name = "on-connect"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "ws.connected", "--", "jq", "-c", "-n", '{hello: "world"}']
subscribes = ["ws.connected"]
publishes = ["ws.send", "send.failed"]

# Print frames and failures
[[sinks]]
name = "printer"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "ws.frame", "-s", "ws.error", "-s", "ws.disconnected",
        "-s", "connector.stderr", "-s", "send.failed", "--", "jq", "."]
subscribes = ["ws.frame", "ws.error", "ws.disconnected", "connector.stderr", "send.failed"]
```

### Self-Seeding Feedback Loop

The startup event seeds the first pass, a counter in the payload bounds the
loop, and the delay between passes is an event from `timer-handler`, not a
`sleep`.

```toml
[engine]
name = "ouroboros"
socket_path = "auto"
api_port = 0

[[sources]]
name = "webhook"
path = "~/.local/share/emergent/primitives/bin/http-source"
args = ["--port", "8088"]
publishes = ["http.request"]

[[handlers]]
name = "count-pass"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "http.request", "--", "jq", "-c", ".body.count += 1 | .body.timestamp = now"]
subscribes = ["http.request"]
publishes = ["loop.iteration", "loop.error"]

# Two exclusive routers: the loop continues below ten and ends at ten.
[[handlers]]
name = "below-limit"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "loop.iteration", "--", "jq", "-c", "select(.body.count < 10)"]
subscribes = ["loop.iteration"]
publishes = ["loop.unfinished", "loop.error"]

[[handlers]]
name = "at-limit"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "loop.iteration", "--", "jq", "-c", "select(.body.count >= 10)"]
subscribes = ["loop.iteration"]
publishes = ["loop.finished", "loop.error"]

# Wait one second between passes.
[[handlers]]
name = "pace"
path = "~/.local/share/emergent/primitives/bin/timer-handler"
args = ["--arm-on", "loop.unfinished", "--key", ".body.message",
        "--delay-ms", "1000", "--publish-as", "loop.due"]
subscribes = ["loop.unfinished"]
publishes = ["loop.due", "handler.error"]

# One act: post the message back to the source. curl prints the status, so a
# post always publishes loop.posted or loop.error, and --retry-connrefused
# covers a webhook that has been spawned but has not bound its port yet.
[[handlers]]
name = "loopback"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "loop.due", "-s", "system.started.webhook", "--", "bash", "-c", '''
set -o pipefail
jq -c '.body // {count: 0, message: "hello ouroboros"}' \
  | curl -fsS --retry 5 --retry-connrefused --retry-delay 1 -o /dev/null \
      -w '{"http_status":%{http_code}}' -X POST \
      -H 'Content-Type: application/json' -d @- http://127.0.0.1:8088
''']
subscribes = ["loop.due", "system.started.webhook"]
publishes = ["loop.posted", "loop.error"]

[[sinks]]
name = "printer"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "loop.iteration", "-s", "loop.finished", "-s", "loop.error",
        "-s", "handler.error", "--", "jq", "."]
subscribes = ["loop.iteration", "loop.finished", "loop.error", "handler.error"]
```

### Fan-In Metrics with Live Dashboard

```toml
[engine]
name = "metrics"
socket_path = "auto"
api_port = 0

[[sources]]
name = "cpu"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "echo", "--args", '{"metric":"cpu","value":42}', "--interval", "1000"]
publishes = ["metric.cpu", "cpu.stderr", "cpu.exited"]

[[sources]]
name = "memory"
path = "~/.local/share/emergent/primitives/bin/exec-source"
args = ["--command", "echo", "--args", '{"metric":"memory","value":64}', "--interval", "2000"]
publishes = ["metric.memory", "memory.stderr", "memory.exited"]

# Fan-in: one handler subscribes to all metric types
[[handlers]]
name = "normalize"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "metric.cpu", "-s", "metric.memory", "--", "jq", "-c", ". + {timestamp: now}"]
unwrap_stdout = true
subscribes = ["metric.cpu", "metric.memory"]
publishes = ["monitor.metric", "normalize.failed"]

# Fan-out: SSE dashboard + console
[[sinks]]
name = "dashboard"
path = "~/.local/share/emergent/primitives/bin/sse-sink"
args = ["--port", "8081"]
subscribes = ["monitor.metric"]

[[sinks]]
name = "console"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "monitor.metric", "-s", "normalize.failed", "--", "jq", "-c", "."]
subscribes = ["monitor.metric", "normalize.failed"]
```

## Custom SDK Templates (When Exec Isn't Enough)

Use these when you need **persistent state**, **complex computation**, or **custom protocols**.

### C# stateful handler

Use a direct SDK primitive for an accumulator. Declare the input topic in
`subscribes` and one output such as `sample.counted` in `publishes`. This
counter lasts for one process lifetime.

```csharp
#:package Govcraft.Emergent@0.18.1

using Govcraft.Emergent;
using System.Text.Json.Nodes;

long count = 0;
await Handler.RunAsync((message, handler, stop) =>
    handler.PublishAsync(new JsonObject { ["count"] = ++count }, stop));
```

Save the file as `counter.cs`. Build once using `dotnet build counter.cs`.
On Linux, WSL 2 and macOS the engine launches the file with
`path = "dotnet"` and `args = ["run", "--file", "counter.cs", "--no-build"]`.
To distribute a native executable use `dotnet publish counter.cs -c Release`.
See [C# file-based apps](sdk-api.md#c-file-based-apps) for typed payloads.

### Rust: Stateful Handler

This uses the low-level loop rather than `run_handler`, because the loop owns
its state outright and so needs no `Arc` or `Mutex`. On emergent-client 0.13.1
and earlier the loop was the only option for a handler that publishes at all:
the helper's bound rejected a closure that borrows `handler` across an `.await`
(Govcraft/emergent#41, see `sdk-api.md`). From 0.14.0 `run_handler` takes the
handler by value and a publishing closure compiles.

```rust
use emergent_client::{EmergentHandler, EmergentMessage};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut handler = EmergentHandler::connect("counter_handler").await?;
    let mut stream = handler.subscribe(["input.event"]).await?;

    let mut count = 0u64;

    // Ends when the engine sends system.shutdown or the connection closes.
    while let Some(msg) = stream.next().await {
        count += 1;
        let output = EmergentMessage::new("output.counted")
            .with_causation_from_message(msg.id())
            .with_payload(json!({"count": count, "input": msg.payload()}));
        handler.publish(output).await?;
    }

    handler.disconnect().await?;
    Ok(())
}
```

If state must be shared with another task, never hold a `std::sync::MutexGuard`
across an `.await` (the future stops being `Send`). Take the value out in a
block first: `let n = { let mut c = counter.lock().map_err(|e| e.to_string())?; *c += 1; *c };`.

### Python: Stateful Handler

```python
from emergent import run_handler, create_message

state = {"count": 0, "history": []}

async def process(msg, handler):
    data = msg.payload_as(dict)
    state["count"] += 1
    state["history"].append(data)

    # Keep only last 100 entries
    if len(state["history"]) > 100:
        state["history"] = state["history"][-100:]

    await handler.publish(
        create_message("data.enriched")
        .caused_by(msg.id)
        .payload({
            **data,
            "total_seen": state["count"],
            "history_length": len(state["history"])
        })
    )

import asyncio
asyncio.run(run_handler("enricher", ["data.raw"], process))
```

### Rust: Custom Source (using helpers)

```rust
use emergent_client::helpers::run_source;
use emergent_client::EmergentMessage;
use serde_json::json;
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_source(Some("my_source"), |source, mut shutdown| async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        let mut seq = 0u64;

        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = interval.tick() => {
                    seq += 1;
                    let msg = EmergentMessage::new("sensor.reading")
                        .with_payload(json!({"sequence": seq, "value": 42.0}));
                    source.publish(msg).await.map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    }).await?;
    Ok(())
}
```

### Rust: Custom Sink (using helpers)

```rust
use emergent_client::helpers::run_sink;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_sink(
        Some("my_sink"),
        &["sensor.reading"],
        |msg| async move {
            let payload = msg.payload();
            println!("[{}] {}: {}", msg.message_type().as_str(), msg.source().as_str(), payload);
            Ok(())
        }
    ).await?;
    Ok(())
}
```

## Cargo.toml for Custom Primitives

```toml
[package]
name = "my_primitive"
version = "0.1.0"
edition = "2024"

[dependencies]
emergent-client = "0.18"  # match the engine's minor; `emergent scaffold` renders this line for you
tokio = { version = "1", features = ["full"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"

# For custom errors
# thiserror = "2"

# For HTTP sources/sinks
# axum = "0.8"       # HTTP server (sources)
# reqwest = "0.13"   # HTTP client (sinks)

# For publish_stream from a channel
# tokio-stream = "0.1"
```
