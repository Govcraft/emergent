# Emergent

**Give an AI agent real tools without letting the model decide what it is
allowed to do.**

Emergent takes that decision out of the prompt. The agent proposes each
action as an event. A Cedar policy, the agent's verified identity and the
duties and deadlines in force decide whether it happens, and the engine
refuses any event the agent was not declared to publish, however the model
was persuaded.

Enforcement can hide an agent's mistakes from an eval that checks only
outcomes. A blocked attempt never reaches anyone, so the run looks clean.
Emergent keeps the attempts. Its SQLite history records proposals,
decisions and [redacted attempts](docs/refusals.md) to publish events
outside the agent's permissions. With a run ID you can count what the
agent tried in each conversation.

Agents are one kind of step. Command-line tools, services and programs in
Rust, Python, TypeScript or Go connect the same way: each one names the
events it publishes and the events it listens for in a single TOML file.
It all runs on one Linux or macOS machine with no broker or database server
to set up.

[Explore use cases](#when-to-use-emergent) · [Try it locally](#try-the-issue-tracker) · [Read the docs](docs/README.md)

## Agents propose, the topology decides

```text
Agent ── action.proposed ─► Cedar policy ─┬─ authorization.granted ─► Tool
                                          └─ authorization.denied ──► Log
```

The agent declares that it publishes `action.proposed` and nothing else.
[`cedar-handler`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/cedar-handler)
checks each proposal against a Cedar policy and is the only process declared
to publish `authorization.granted`. The tool listens for that event alone.
The [publishing rules example](config/examples/deontic/) wires this under
strict enforcement. You can see how a guest denied access by Cedar differs
from a publisher whose message the engine refused.

With `enforce_declarations = "strict"` in the
[engine section](docs/configuration.md#engine-section), those declarations
bind. Suppose a prompt injection persuades the agent to publish
`authorization.granted` itself. The agent receives `ACCESS_DENIED`. No grant
reaches the tool or the event history. The engine records the attempt locally
and publishes `system.error.<name>` with the reason and the IDs the agent
supplied. On Linux the engine identifies each connection by
tracing it to a process it started, not from anything the agent sends, so
the agent cannot pass itself off as the policy.
On macOS that holds for a process the engine starts directly; one behind a
launcher such as `uv run` falls back to the name it reports.
[Verified Agent URIs](docs/agent-identity.md) extend the check to agents that
run outside the engine.

## When to use Emergent

Consider Emergent when an agent's actions need a decision the agent cannot
make for itself, several tools react to the same event or results arrive at
different times.

| Example | What to look for |
| --- | --- |
| [Calendar agent](config/examples/calendar-agent/) | Two calendars show an opening at 11 a.m. Someone else takes the room. The booking tool reports the conflict so the agent can try noon. |
| [Publishing rules](config/examples/deontic/) | One receipt can show that an editor met a deadline and broke an embargo. |
| [Bluesky activity map](config/advanced-examples/bluesky-live/) | [Watch Starfield live](https://starfield.govcraft.ai/). When a post takes off, Emergent checks whether people keep reacting over the next ten seconds. |
| [Parcel sorter](config/advanced-examples/parcel-sorter/) | Scan a label twice and it counts once. If the seal scan is still missing after eight seconds, the sorter holds the parcel. |
| [Live test results](docs/streaming.md#try-it-with-a-live-test-run) | Python streams test output to a TypeScript console that flags gaps in the log even when all the tests pass. |

The engine runs on **one machine**. It uses Unix sockets for delivery and
SQLite for event history, so you can inspect a run without setting up a
message broker or database server. For a job that runs a fixed sequence of
commands once and exits, a shell pipeline is usually simpler.

## One event, two responses

Your team gets one alert when two issues arrive for the same project
within a minute. Now you want to log each new issue, even on quiet days.
**Add a second subscriber to `tracker.opened`.** The tracker and the alert
rule stay the same.

```text
                           ┌─► Log each issue
Tracker ── tracker.opened ─┤
                           └─► Counter ── tracker.surge ─► Log one alert
```

Emergent calls these processes *primitives*. The tracker is a **source**
that publishes one event per issue. The counter is a **handler** that
subscribes to those events and publishes `tracker.surge` when the count
reaches two. Both file writers are **sinks**. They consume events without
publishing any.

## Try the issue tracker

The simulated tracker opens issues 41 and 42 in the `docs` project on each
run. [Install Emergent](docs/getting-started.md#1-install-the-engine) and
make sure you have Python 3 and `awk`. The example needs no account or API key.

Open a terminal in [`config/examples/mcp-events/`](config/examples/mcp-events/)
in your checkout or the extracted [source ZIP](https://github.com/Govcraft/emergent/archive/refs/heads/main.zip).
On macOS or with a custom Linux data directory, replace the default Linux
paths in `emergent.toml` and the snippet below with your
[marketplace paths](docs/getting-started.md#2-install-marketplace-primitives).

```sh
emergent marketplace install mcp-source threshold-handler exec-sink
emergent validate --config emergent.toml
emergent --config emergent.toml --log-stdout
```

Look for two `tracker.opened` events followed by one `tracker.surge`.
Press Ctrl+C and run `tail -n 1 alerts.jsonl`. The alert shows
`"key":["docs"]` and `"current":2` inside `threshold`.

Now append this block to [`emergent.toml`](config/examples/mcp-events/emergent.toml).

```toml
[[sinks]]
name = "history"
path = "~/.local/share/emergent/primitives/bin/exec-sink"
args = ["-s", "tracker.opened", "--", "awk", '{ print >> "issues.log" }']
subscribes = ["tracker.opened"]
```

The new sink passes each issue to `awk` on standard input. Run the last
`emergent` command again, wait for `tracker.surge` and press Ctrl+C. Run
`cat issues.log` to see both issues. Only one new line appears in `alerts.jsonl`.

## Connect your own tools

The [marketplace](https://github.com/Govcraft/emergent-primitives#available-primitives)
includes adapters for existing commands. For example,
[`exec-handler`](docs/primitives/handlers.md) sends an event's JSON payload
to a command on standard input and publishes its output as a new event.
You can also [send workflow alerts to Claude Code](docs/primitives/agent-events.md)
or [stream results to a browser](docs/streaming.md).

For a custom protocol or a process that keeps state between events, write
a primitive in [Rust](docs/sdks/rust.md), [Python](docs/sdks/python.md),
[TypeScript](docs/sdks/typescript.md) or [Go](docs/sdks/go.md). You can
mix languages in the same workflow.

[More examples](docs/examples.md) · [Configuration](docs/configuration.md) · [Agent skill](skills/emergent/SKILL.md) · [Release notes](https://github.com/Govcraft/emergent/releases)

Licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE).
