# Emergent documentation

[Install Emergent](getting-started.md#1-install-the-engine) and
[try the issue tracker](../README.md#try-the-issue-tracker) to see two
programs react to the same event. To start with a command you already use,
[run a command on an interval](getting-started.md#3-run-your-first-pipeline).

## Design a workflow

| I want to… | Start here |
| --- | --- |
| Decide what to publish and who should listen | [How events move between processes](concepts.md) and [subscription patterns](configuration.md#subscription-patterns) |
| Bring data in, process it or send it somewhere | [Sources](primitives/sources.md), [handlers](primitives/handlers.md) and [sinks](primitives/sinks.md) |
| Finish every task, even when a worker crashes | [Durable subscriptions](durable-subscriptions.md) |
| Handle duplicates, timeouts or missing results | [Durable handlers](primitives/durable-handlers.md) |
| Show partial results as they arrive | [Streaming](streaming.md) |
| Adapt a working configuration | [Example workflows](examples.md) |

The [marketplace catalog](https://github.com/Govcraft/emergent-primitives#available-primitives)
lists the prebuilt primitives. See the [command flags](../skills/emergent/references/marketplace.md)
and [event payloads](../skills/emergent/references/primitives.md) when connecting them.
To write a custom primitive, choose [Rust](sdks/rust.md), [Python](sdks/python.md),
[TypeScript](sdks/typescript.md), [Go](sdks/go.md) or [C#](sdks/csharp.md).

## Connect models and agents

- [Classify incoming mail](primitives/jev-handler.md) and route uncertain results for review.
- [Subscribe to MCP events](primitives/mcp-events.md) and alert on a burst of activity.
- [Send workflow alerts to Claude Code](primitives/agent-events.md) while keeping raw telemetry private.
- [Verify who published an event](agent-identity.md) and [check what that agent may do](../config/examples/deontic/README.md).
- [Count proposals, decisions, refusals and receipts by run](primitives/tally.md).
- [Trace a refused publish](refusals.md) back to a run and the proposal the agent named.
- [Test a tool-using agent](../config/examples/calendar-agent/README.md) with simulated calendars.

For coding assistants, the [Emergent skill](../skills/emergent/SKILL.md) includes
worked examples and design checks. Copy the [skill directory](../skills/emergent/)
into your assistant’s skills directory, or download `emergent-skill.zip` and
its SHA-256 file from the [marketplace release](https://github.com/Govcraft/emergent-primitives/releases/latest).
Verify the checksum before extracting the archive.

## Run and maintain a workflow

| Task | Guide |
| --- | --- |
| Check a configuration before startup | [TOML reference](configuration.md) and [validation](configuration.md#validation) |
| Check the identity of a wrapped primitive on Linux or macOS | [Launcher and startup checks](configuration.md#running-a-primitive-through-a-launcher) |
| Run on a host and inspect live processes | [Local deployment](local-deployment.md) and [topology API](topology.md) |
| Limit disk use or recover missed events | [Event storage](configuration.md#event-store-section) and [private replay](event-replay.md) |
| Keep a process alive across a connection loss | [SDK connection recovery](sdks/reconnect.md) |
| Upgrade an existing installation | [Release notes and migration guides](releases/) |
