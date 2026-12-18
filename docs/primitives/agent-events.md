# Send a workflow alert to Claude Code

Let a workflow decide when a tool failure deserves attention. In this
[example](../../config/examples/agent-events/), two distinct failed
`Read` calls within a minute produce one `tool.alert`. An MCP client can
subscribe to the alert and inspect the count. It cannot subscribe to
the raw telemetry.

## Run the local check

Use Emergent and marketplace 0.17.0 or later on Linux, Python 3.10+, jq
and an unused loopback port 4318. The example uses the default Linux
installation paths. Open a terminal in
[config/examples/agent-events](../../config/examples/agent-events/).

```sh
emergent marketplace install otel-source exec-handler threshold-handler mcp-server
emergent validate --config emergent.toml
python3 check.py
```

The check starts a temporary engine and a local MCP client. It sends a
successful call, a failed call, a duplicate of that failure and a second
failure. It checks the publisher and fetches the count with `get_event`.
Expect a message ID followed by `tool.alert from burst, 2 distinct failed Read calls`.
The check needs no Claude account, model call or live telemetry.

## Follow the data

| Step | What reaches the next step |
| --- | --- |
| `otel-source` | One `otel.log` per record. Only the four selected attributes and the service name pass through alongside log metadata. The log body is dropped. |
| `exec-handler` | A `jq` filter in [emergent.toml](../../config/examples/agent-events/emergent.toml) checks the claimed service, event, tool and failure status. It emits a fixed tool name and a nonempty call ID. |
| `threshold-handler` | The first crossing of two distinct IDs in 60 seconds emits `tool.alert`. The result contains a count, a group key, timing and a source reference. Call IDs stay upstream. |
| `mcp-server` | The client sees the event ID and provenance. A separate `get_event` call can retrieve the alert payload. The tool marks that payload untrusted. |

The threshold groups all matching calls to this receiver together. Isolate
exporters or add a trusted grouping key before using it across teams.
A bearer token limits who can submit telemetry. Anyone who holds it can
supply a false service name, result or tool ID. Use the alert to request
review. Keep decisions about authority in the topology.

## Connect a local exporter

The [topology](../../config/examples/agent-events/emergent.toml) expects
`AGENT_OTLP_TOKEN` to contain a private bearer token. Supply it in the engine
environment and only give it to trusted exporters. In the example directory,
create `.state` with mode 0700 before starting the persistent topology.

```sh
mkdir -m 700 .state
emergent --config emergent.toml --log-stdout
```

Reuse the private directory on subsequent runs. The example keeps up to an
hour of history with a 64 MiB live-data target. See
[retention and disk usage](../configuration.md#event-store-section).

For [Claude Code telemetry](https://code.claude.com/docs/en/monitoring-usage),
set these variables for a new session. Supply the same private token there.
Keep unrelated prompt, response and tool detail logging disabled.
The exporter sends complete records to the local endpoint before the source
selects fields.

```sh
export CLAUDE_CODE_ENABLE_TELEMETRY=1
export OTEL_LOGS_EXPORTER=otlp
export OTEL_METRICS_EXPORTER=otlp
export OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
export OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer $AGENT_OTLP_TOKEN"
```

Use a literal space after `Bearer` with Claude Code. The receiver also
supports `http/json`. See [otel-source](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/otel-source)
for signal formats, limits and retry behavior.

## Subscribe from Claude Code

Follow the [local MCP setup](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/mcp-server#connect-claude-code)
using the installed `mcp-server` binary and the absolute path to
`.state/mcp.sock`. Ask Claude to subscribe to `tool.alert` and approve the
subscription. Use a different observer session from the exporter to avoid
alert loops. Anyone able to use that socket can act as the configured
`Agent::"observer"` principal.

The [replay grant](../event-replay.md) gives the managed handler access to
**all retained payloads on its declared topics**. Filters only narrow
delivery. A client can fetch other retained alerts by ID. For independent
access policies, run separate bridges with different grants and protect
each socket from other users.

Claude Code ends the subscription on `/clear` or exit. Without a saved
cursor, a new subscription starts with new arrivals. To recover missed
alerts on resubscription, give the stdio relay a private `--checkpoint`
file for that client and reuse the same topic and arguments. A checkpoint
records what the relay wrote. Deduplicate by event ID and check for gaps
when the server reports `truncated: true`.

## Escalate a missed response

An `agent.delivered` event records a write to the client. Deduplicate by
case and principal with `once-handler` before opening a deadline in
`obligation-handler`. A successful tool call is evidence that a tool ran.
For a duty to deliver a reply, require an independent receipt tied to the
same case, principal, action and resource. Route a missed deadline to a
person or a second model with its own permissions. The
[response duty check](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/mcp-server#track-response-duties)
shows the timer and late-response path.

The example has no action executor. A client can call `propose_action`,
which publishes only `action.proposed`. To act on it, add separate
authorization and execution handlers.
