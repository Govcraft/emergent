# Event replay over IPC

A managed subscriber can catch up after a restart, fetch one retained event by ID
or follow a correlation across its declared topics. The engine answers only the
requesting IPC connection. It keeps the request and result out of pub/sub, the
event log and the HTTP API.

Replay grants cover exact application topics. They exclude all `system.*`
records, including `system.attempt.<name>` and `system.error.<name>`.
To [trace a refused publish](refusals.md), use the local SQLite history.

## Grant a reader

Use engine and marketplace 0.17.0 or later. The
[agent events example](primitives/agent-events.md) grants a local `mcp-server`
handler access to one alert topic. For your own deployment, replace the
paths and Cedar principal before adding it to an existing topology.

```toml
[engine]
enforce_declarations = "strict"
authenticate_connections = "strict"
replay_readers = ["bridge"]

[[handlers]]
name = "bridge"
path = "/opt/emergent/bin/mcp-server"
args = [
    "--socket", "/home/alex/.local/state/emergent-mcp/bridge.sock",
    "--principal", 'Agent::"reviewer"',
]
subscribes = ["triage.confident", "authorization.granted"]
publishes = [
    "action.proposed", "agent.subscribed", "agent.unsubscribed",
    "agent.delivered", "agent.disconnected",
]
```

Configure the MCP client to run `/opt/emergent/bin/mcp-server --stdio --socket /home/alex/.local/state/emergent-mcp/bridge.sock`.
The two processes share a socket in an owner-only directory. Only the
managed handler reads the history. It exposes full bodies through `get_event`
and accepts action proposals for separate policy evaluation. Keep raw input
topics out of its subscriptions. Filters narrow delivery within the grant.

The engine identifies the reader from peer credentials and its own child table.
Run it as a managed primitive on a platform where the engine can identify that
child. Give it only the topics whose entire retained payloads it may read.
A handler has the same read rules as a sink. The grant provides no extra
publish permissions.

A connection without a managed identity cannot query history, even with an
external Agent URI or a matching name in a message. When the topology requires
an [agent proof](agent-identity.md) from the managed reader, authenticate each
socket before using it. Reserve capacity for any extra sockets the reader opens.

## Read one snapshot

Use an Acton IPC request addressed to `message_broker` with type `EventReplay`,
`expects_reply = true` and `expects_stream = false`. Each read uses one committed
SQLite snapshot. This Rust call assumes an already connected Acton client.

```rust
let request = IpcEnvelope::new_request(
    "message_broker",
    "EventReplay",
    serde_json::json!({"topics":["triage.confident"],"after":41,"limit":8}),
);
let response = client.request(request).await?;
```

Check the IPC success flag and reject missing payloads and payloads containing
`error`. An invalid grant or malformed request can produce an IPC refusal or a
private error such as `{"error":"replay unavailable"}`. Keep the previous cursor
when a request fails.

| Payload field | Meaning |
| --- | --- |
| `topics` | Required array of 1 to 64 distinct, exact, authorized topic names. One unauthorized name rejects the entire query. |
| `after` | Exclusive nonnegative sequence number. Pass `0` for the start of retained history. |
| `id` | Exact `msg_…` message ID. Use alone with `topics` and optional `limit`. A hidden or missing ID returns an empty page. |
| `correlation_id` | Exact `cor_…` ID. Combine with `after` to page through a trace. |
| `limit` | Maximum entries, 1 to 64. Defaults to 64. |

Omit `after`, `id` and `correlation_id` to get the current head with an empty
`events` array. Use this to start with new arrivals only. A replay page for the
request above might contain the following payload.

```json
{
  "store_id": "store_01h455vb4pex5vsknk084sn02q",
  "head": 45,
  "evicted_through": 20,
  "events": [
    {
      "sequence": 43,
      "source_verified": true,
      "message": {
        "id": "msg_01h455vb4pex5vsknk084sn02r",
        "message_type": "triage.confident",
        "source": "triage",
        "timestamp_ms": 1800000000000,
        "payload": {"priority": "urgent"}
      }
    }
  ],
  "more": false
}
```

The sequence records SQLite insertion order across all topics. Other topics
and filters can leave holes, so a jump in sequence alone says nothing about
loss. Message IDs identify events for deduplication. Their creation times can
precede the database commit by any amount.

## Resume without skipping a page

1. Save the store ID and checkpoint alongside the exact subscription and its
   filters. Start a fresh checkpoint when the subscription changes.
2. Read after that checkpoint. Treat a changed `store_id`, a head below the
   checkpoint or `evicted_through` above it as a gap. Report the gap before
   accepting the surviving events. On a reset, request retained history from
   zero or explicitly establish a new baseline.
3. Process entries in increasing sequence order. Save each sequence only after
   the reader accepts its event. If `more` is true, fetch again after the last
   processed sequence. When `more` is false and the page has been processed,
   the snapshot's `head` is safe for that same stream or correlation query.
   An individual ID lookup never advances a stream.
4. Use live notifications as wakeups and periodically check the durable head
   to recover from dropped notifications. A reader can receive an event again
   after a crash between accepting it and saving its checkpoint.

A batch targets 2 MiB of MessagePack entries. A larger event gets a page to
itself when its JSON and MessagePack encodings both fit Acton's 16 MiB frame
with 4 KiB reserved for the reply. An individually oversized event fails the
read. The engine does not advance a cursor on behalf of the client.

## History and provenance

The first grant indexes retained events in their existing SQLite insertion
order. A fresh database gets a new store ID. Ordinary restarts, pruning all
rows and SQLite compaction preserve the ID and next sequence. Queries include
only retained data. Each topic's eviction marker records the largest position
removed since the topic was first granted. Replacement of a duplicate ID
removes the old position and allocates a fresh one. A removal can affect a
different correlation or an older timestamp, so treat a gap as conservative.
See [retention and backup](configuration.md#event-store-section) for storage
budgets, failed writes and recovery limits.

Each entry has a required `source_verified` boolean beside `sequence` and
`message`. The engine sets it to true when it bound the exact source name to
a managed process or to a proven Agent URI on the publishing connection. It
is false for older rows, unidentified publishers and mismatched names. This
attribute identifies the publisher. It confers no authorization for an action.

Only an authenticated agent's broker write can carry
`message.metadata.verified_agent` into a replay result. An ordinary managed
publisher can have `source_verified = true` without an Agent URI. The engine
strips unverified claims on replay while preserving other application metadata.
Treat all payloads and sender metadata as untrusted, including any field named
`source_verified` inside the message. Keep the database private and give the
engine exclusive write access.
