# Turn MCP events into alerts

The [example pipeline](../../config/examples/mcp-events/emergent.toml) watches
a local issue tracker. Two issues in the same project within a minute produce
one alert. You can run it with Emergent 0.16.0 and marketplace 0.17.0.
The tracker uses Python 3's standard library and needs no account or network.

## Run the example

Install the four primitives on Linux. Open a terminal in
[`config/examples/mcp-events`](../../config/examples/mcp-events/).
If you use a custom install location, update the three paths in the TOML file.

```sh
emergent marketplace install mcp-source threshold-handler exec-handler exec-sink
~/.local/share/emergent/primitives/bin/mcp-source --command python3 --arg=tracker.py --list-events
emergent validate --config emergent.toml
emergent --config emergent.toml --log-stdout
```

The catalog lists `issue.opened` with `poll` delivery. Watch the engine log
for two `tracker.opened` messages and one `tracker.surge`. Stop the engine
with Ctrl+C, then inspect the file the sink appended to in this directory.

```sh
cat alerts.jsonl
```

On each run, [the `append-alert` handler](../../config/examples/mcp-events/emergent.toml)
appends one JSON line. Look for `threshold.key` equal to `["docs"]`,
`current` equal to 2, `previous` equal to 0 and `trigger` equal to `input`.
The example starts from the beginning on each run.

## Subscribe to a real server

Use [`mcp-source`](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/mcp-source)
for [SEP-3415](https://github.com/modelcontextprotocol/modelcontextprotocol/blob/main/seps/3415-events-extension.md)
subscriptions and `mcp-handler` for tool calls. Discover the server's event
names, argument schemas and delivery modes with `--list-events` before
choosing a subscription. The server must advertise the events extension
on MCP 2026-07-28.

Use one source per event and filter. Keep the command or HTTPS URL, credentials
and output topics in operator-controlled configuration. Treat event data as
untrusted. Automatic delivery prefers a push stream and falls back to polling
when the catalog offers only polling. Signed webhooks require explicit selection,
an authenticated MCP server and a public HTTPS callback. Forward its exact
path, headers and raw body through a TLS proxy to the loopback listener.

Declare three topics in order for occurrences, replay gaps and errors.
For a server that supports replay, give each source a private cursor file.
The source waits for broker acknowledgment before advancing. Deduplicate
side effects by source and `event_id` and reconcile gaps with the upstream system.
A broker acknowledgment cannot guarantee that a downstream job finished.

## Count distinct issues with threshold-handler

The handler groups by `.data.project` and counts each `.data.number` once
in a 60-second window. It fires when the count first reaches two. A third
issue during the same burst leaves the count above the threshold and produces
no extra alert. The handler re-arms when the count drops below two.

To detect growth as well as volume, set `--growth-factor`. The handler then
requires both the minimum count and the specified multiple of the count in
the preceding window. See [threshold-handler](https://github.com/Govcraft/emergent-primitives/tree/main/primitives/threshold-handler)
for expiry triggers and grouping options.

## Detect a quiet WebSocket feed

For a separate WebSocket input with a regular application heartbeat,
`websocket-handler` can report silence. Set `--idle-timeout-ms` above
the longest expected interval between inbound messages. Each incoming text
or binary message restarts the timer. Outgoing messages and protocol pings
do not. On expiry the handler emits `{prefix}.disconnected` with cause
`idle_timeout`. Leave the option unset for feeds that can go quiet
indefinitely. See [WebSocket recovery](../../skills/emergent/references/primitives.md#websocket-handler-handler)
for reconnect routing.
