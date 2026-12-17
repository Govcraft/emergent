# Emergent

Emergent is an event-driven workflow engine for Linux and macOS. You connect
command-line tools, services and AI agents in a TOML file by naming the
events each one publishes and the events it listens for. Emergent starts
a process for each step and delivers events to subscribers.

[Explore use cases](#when-to-use-emergent) · [Try it locally](#try-the-issue-tracker) · [Read the docs](docs/README.md)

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

## When to use Emergent

Consider Emergent when several tools react to the same event, results arrive
at different times or a tool's answer changes what an agent tries next.

| Example | What to look for |
| --- | --- |
| [Bluesky activity map](config/advanced-examples/bluesky-live/) | [Watch Starfield live](https://starfield.govcraft.ai/). When a post takes off, Emergent checks whether people keep reacting over the next ten seconds. |
| [Parcel sorter](config/advanced-examples/parcel-sorter/) | Scan a label twice and it counts once. If the seal scan is still missing after eight seconds, the sorter holds the parcel. |
| [Calendar agent](config/examples/calendar-agent/) | Two calendars show an opening at 11 a.m. Someone else takes the room. The booking tool reports the conflict so the agent can try noon. |
| [Publishing rules](config/examples/deontic/) | One receipt can show that an editor met a deadline and broke an embargo. |
| [Live test results](docs/streaming.md#try-it-with-a-live-test-run) | Python streams test output to a TypeScript console that flags gaps in the log even when all the tests pass. |

The engine runs on **one machine**. It uses Unix sockets for delivery and
SQLite for event history, so you can inspect a run without setting up a
message broker or database server. For a job that runs a fixed sequence of
commands once and exits, a shell pipeline is usually simpler.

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
