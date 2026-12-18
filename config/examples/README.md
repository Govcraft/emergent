# Example Pipelines

Zero-code pipelines built entirely from marketplace primitives and TOML configuration. Each example runs a complete workflow without writing any application code.

## Prerequisites

Install the engine and the primitives used by these examples:

```bash
# Install all primitives used across examples
emergent marketplace install exec-source exec-handler exec-sink \
  http-source websocket-handler topology-viewer llm-handler join-handler \
  once-handler timer-handler
```

## Examples

### [agent-events/](agent-events/)

Receive local OpenTelemetry logs and expose one alert for two distinct failed
tool calls. The [walkthrough](../../docs/primitives/agent-events.md) checks
the MCP server with a local client and synthetic input.

### [mcp-events/](mcp-events/)

Run a local Python 3 tracker, subscribe to its MCP events and write an alert
when two distinct issues arrive in one minute. Follow the
[walkthrough](../../docs/primitives/mcp-events.md) to install the four primitives
and inspect the result.

### [calendar-agent/](calendar-agent/)

Build a tool-using calendar agent with a local model (Qwen in Ollama, or any OpenAI-compatible server). Five standalone configurations cover a single lookup, a bounded loop, parallel calendar checks, a failed hold and a regression test that scores every run, including runs that fail or stall. The calendars are simulated. See the [walkthrough](calendar-agent/README.md) for setup and expected results.

### [durable-handlers/](durable-handlers/)

One worker finishes and the other falls silent. A timer supplies the second outcome, a join collects both, and a once handler forwards the first completion for the run. Follow the [guide](../../docs/primitives/durable-handlers.md) to run it and try a partial join.

```bash
emergent marketplace install exec-source exec-handler exec-sink join-handler timer-handler once-handler
emergent --config ./config/examples/durable-handlers/emergent.toml
```

### [recursive-harness/](recursive-harness/)

A model writes an `emergent.toml` from a plain requirement, and the topology improves the model's instructions from what each written config does when it runs in a sandbox. It proposes three one-rule edits, reruns the task once per edit, keeps the rules whose run was better, and stores lessons that later tasks start from. Needs `bwrap`, `sqlite3`, `jq` and an OpenAI-compatible model server. See the [walkthrough](recursive-harness/README.md).

### basic-pipeline.toml

Runs `date` every 3 seconds, pipes through `jq` to add a field, pretty-prints the result. Includes the topology viewer on port 8009 for a live visualization of the dataflow.

```bash
emergent --config ./config/examples/basic-pipeline.toml
# Open http://localhost:8009 to see the topology
```

### ouroboros-loop.toml

A self-seeding feedback loop. The loopback subscribes to `system.started.webhook` to seed the first pass and posts the message back to the HTTP source. Each pass increments a counter. Below ten, `timer-handler` waits one second before the next post. At ten the loop publishes `loop.finished` and stops.

```bash
emergent --config ./config/examples/ouroboros-loop.toml
```

### websocket-echo.toml

Connects to the public echo server at `wss://echo.websocket.org`, sends a test message and prints the echoed response. Demonstrates the websocket-handler's bidirectional bridge. websocket-handler sends an event's whole payload as the frame, so the payload is the message itself.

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

A Slack bot that answers messages with Claude over Socket Mode, so it needs no public URL. Every envelope is acknowledged at once. Bot messages and Slack redeliveries are dropped before the model call. `llm-handler` drafts the reply and the bot posts it with `chat.postMessage`. A refused post lands on `reply.post-failed`. When Slack closes the socket, the bot opens a new one after two seconds. Declarations are enforced in `strict` mode.

It needs a Slack app with Socket Mode, `chat:write` and message event subscriptions. The comments in the TOML file list the setup steps.

```bash
emergent marketplace install exec-source exec-handler exec-sink \
  websocket-handler once-handler timer-handler llm-handler
export SLACK_APP_TOKEN="xapp-..."
export SLACK_BOT_TOKEN="xoxb-..."
export ANTHROPIC_API_KEY="..."
emergent --config ./config/examples/slack-bot.toml
```

Set `SLACK_API_URL` to point both Slack calls at a local stub for testing.

### [deontic/](deontic/)

An editor has access to publish a report and a duty to do so while an embargo is in force. [Run eight scenarios](deontic/README.md) to see how Cedar authorization, explicit permissions, prohibitions and deadlines interact. The verifier compares each run’s live counts with the event store.

## Secrets

Never hardcode tokens in TOML. Use environment variables: the engine forwards the parent process environment to all primitives. Set secrets via `export` or `source .env` before running.

For production deployments, see [docs/configuration.md](../../docs/configuration.md#secrets) for systemd-creds (Linux) and Keychain (macOS) patterns.
