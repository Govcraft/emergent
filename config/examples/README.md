# Example Pipelines

Zero-code pipelines built entirely from marketplace primitives and TOML configuration. Each example runs a complete workflow without writing any application code.

## Prerequisites

Install the engine and the primitives used by these examples:

```bash
# Install all primitives used across examples
emergent marketplace install exec-source exec-handler exec-sink \
  http-source websocket-handler topology-viewer llm-handler join-handler
```

## Examples

### [agent-events/](agent-events/)

Receive local OpenTelemetry logs and expose one alert for two distinct failed
tool calls. The [walkthrough](../../docs/primitives/agent-events.md) checks
the MCP server with a local client and synthetic input.

### [mcp-events/](mcp-events/)

Run a local Python 3 tracker, subscribe to its MCP events and write an alert
when two distinct issues arrive in one minute. Follow the
[walkthrough](../../docs/primitives/mcp-events.md) to install the three primitives
and inspect the result.

### [calendar-agent/](calendar-agent/)

Build a tool-using calendar agent with a local Qwen model. Five standalone configurations cover a single lookup, a bounded loop, parallel calendar checks, a failed hold and a regression test. The calendars are simulated. See the [walkthrough](calendar-agent/README.md) for setup and expected results.

### basic-pipeline.toml

Runs `date` every 3 seconds, pipes through `jq` to add a field, pretty-prints the result. Includes the topology viewer on port 8009 for a live visualization of the dataflow.

```bash
emergent --config ./config/examples/basic-pipeline.toml
# Open http://localhost:8009 to see the topology
```

### ouroboros-loop.toml

A self-seeding infinite loop. The loopback sink subscribes to `system.started.webhook` to seed the first iteration, then `loop.iteration` keeps it going. The counter increments on every pass.

```bash
emergent --config ./config/examples/ouroboros-loop.toml
```

### websocket-echo.toml

Connects to a WebSocket echo server, sends a test message, prints the echoed response. Demonstrates the websocket-handler's bidirectional bridge.

```bash
emergent --config ./config/examples/websocket-echo.toml
```

### jev-triage/

Reads one message from disk, asks TypeSafe System One (Jev) three typed questions about it, and routes the verdict into a confidence band with `jq` selectors. Each run makes one API call. Edit `message.txt` or the thresholds in `emergent.toml` and run it again. See the [jev-handler guide](../../docs/primitives/jev-handler.md).

```bash
emergent marketplace install exec-source jev-handler exec-handler exec-sink
export TYPESAFE_API_KEY="..."
emergent --config ./config/examples/jev-triage/emergent.toml
```

### slack-bot.toml

A Claude-powered Slack chatbot using Socket Mode (no public URL needed). Receives messages via WebSocket, auto-acks envelopes within Slack's 3-second window, sends message text to Claude, and posts the response back to the channel.

Requires a Slack app configured with Socket Mode, `chat:write`, and message event subscriptions. See the comments in the TOML file for full setup steps.

```bash
export SLACK_APP_TOKEN="xapp-..."
export SLACK_BOT_TOKEN="xoxb-..."
emergent --config ./config/examples/slack-bot.toml
```

### [deontic/](deontic/)

An editor has access to publish a report and a duty to do so while an embargo is in force. [Run eight scenarios](deontic/README.md) to see how Cedar authorization, explicit permissions, prohibitions and deadlines interact. The verifier compares each run’s live counts with the event store.

## Secrets

Never hardcode tokens in TOML. Use environment variables: the engine forwards the parent process environment to all primitives. Set secrets via `export` or `source .env` before running.

For production deployments, see [docs/configuration.md](../../docs/configuration.md#secrets) for systemd-creds (Linux) and Keychain (macOS) patterns.
