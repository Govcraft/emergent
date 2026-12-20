# Deliver one result in chunks

Use a push stream when one operation produces useful output before it finishes.
A test runner can show each test result immediately, then report the exit status.
A report generator can publish rows while it is still computing the next page.

Rust, Python, TypeScript and Go support these helpers from 0.16.0. The C# SDK includes them in its first release.

[Watch Starfield](https://starfield.govcraft.ai/) to see streams in a browser.
The [Bluesky example](../config/advanced-examples/bluesky-live/) uses
`websocket-handler --chunk-ms 80` to group incoming frames. Separate handlers
map posts by topic and detect bursts of attention. The `sse-sink` delivers
map updates and individual alerts over the same browser connection.
Both streaming primitives are available from marketplace v0.14.0.

## Choose a delivery pattern

| What the receiver needs | What to use |
|---|---|
| A complete value, such as a sensor reading or simulation frame | Ordinary `publish` |
| Several independent messages with a broker reply for each | `publish_all` or `publish_stream` |
| Parts of one result, with a common identity and explicit completion | `open_stream` and `StreamSubscriber` |
| The next item only after the consumer finishes the previous one | `stream_offer` and `stream_consume`, or the `stream-runner` primitive |

## Try it with a live test run

The [test-progress example](../config/advanced-examples/test-progress/) runs
locally on Linux. It uses the SDKs in this checkout, Rust with cargo-nextest,
Python 3.12 or later via uv, Deno 2 and the marketplace `exec-source` at its
default install path. From the repository root, prepare the dependencies
before starting the one-shot trigger.

```sh
cargo build -p emergent-engine
cargo nextest run -p emergent-client --lib --no-run
uv sync --project sdks/py --frozen
deno install --config sdks/ts/deno.json --frozen
target/debug/emergent marketplace install exec-source
target/debug/emergent --config config/advanced-examples/test-progress/emergent.toml
```

The source runs `date` once and emits `tests.requested`. The
[Python handler](../config/advanced-examples/test-progress/runner.py) starts a
fixed nextest command, merges stdout and stderr and publishes one line per
chunk on `tests.output`. The
[TypeScript sink](../config/advanced-examples/test-progress/progress.ts) prints
each line with its stream ID. A nonzero process status ends the stream with
an error. A missing index marks the log incomplete even if the tests pass.
Two minutes of silence leave the result unknown. Stop the engine with Ctrl+C.

The example enables strict declarations. Only the two application topics and
the source's ordinary status topics need declaring. The broker sees each frame
as a regular message. Existing subscription patterns, publisher identity and
declaration checks apply.

## See the difference between a missing part and a missing frame

The [weather radar example](../config/advanced-examples/radar/) counts
chunks on arrival and draws each ray as the rotating line crosses its bearing. Its **Skip one sector** replay omits an upstream
radar part before publication. The SDK can still deliver every frame in
order. The display checks both sequences and marks the missing coverage.

## Read the frames

A Source or Handler opens a stream on one topic. The publisher creates a
`str_` TypeID and a correlation ID. Pass the triggering message to reuse its
correlation ID when available and set `causation_id` to that message's ID.
Each frame gets a fresh message ID and timestamp. With event storage enabled,
each recorded frame occupies its own row, including the start and end.

| `metadata.stream` | `metadata.index` | Payload | Meaning |
|---|---|---|---|
| `start` | 0 | `{}` | The run opened |
| `chunk` | 1 through N | The value passed to `chunk` | Another part is ready |
| `end` | N + 1 | `{}` | Complete unless `metadata.error` contains a reason |

For example, the first two chunks may carry one test result each. The second
chunk's metadata looks like this.

```json
{
  "stream_id": "str_01h455vb4pex5vsknk084sn02q",
  "stream": "chunk",
  "index": 2
}
```

A subscriber reads one subscription and tracks interleaved stream IDs
independently. It emits each chunk immediately and retains no earlier payloads.
The publisher, topic and correlation ID must stay constant within a stream.
The adapter skips unrelated messages, malformed metadata, identity changes
and indices older than the next expected index. Use the underlying message
stream directly if you also need ordinary messages on that subscription.

- If index 4 follows index 1, the adapter reports a gap with expected index 2
  and received index 4, then delivers frame 4. A late join starts with
  expected index 0. There is no automatic replay.
- If the idle interval elapses, the adapter emits a timeout and forgets the
  active run. Keep polling the adapter. The clock starts when the adapter reads
  a valid frame. The last 1,024 closed or expired IDs suppress late frames.
- If the subscription ends, each still-open run gets a local interrupted end
  without a wire message. Gaps, timeouts and these local ends produce no
  event-store rows.

## Backpressure and shutdown

Await each send. Starts and chunks use the connection's bounded publish
window. Check publish statistics for asynchronous refusals. Closing or
interrupting a publisher waits for the broker's reply to the terminal frame.
That reply covers the end alone. A subscriber can still lose earlier frames
or fall behind. Use the gap and timeout events when completeness matters.

Explicitly close on success or interrupt with a short reason on failure.
Graceful client disconnect attempts an interrupted end for each unfinished
stream. Drop and garbage collection are best effort. Abrupt process exit or a
broken socket can prevent even that final message from reaching the broker.

A stream consumes one request per frame. The default Acton limit is 100
requests per second per connection with a burst of 50. A full subscriber push
queue can also drop notifications after a publish succeeds. See
[rate limits and buffer sizes](configuration.md#ipc-rate-limits-and-streaming)
to distinguish these cases. Combine small chunks or slow the producer if
a consumer regularly falls behind.

## After a connection loss

[Reconnecting runners](sdks/reconnect.md) can restore subscriptions on a fresh
socket. A stream belongs to its original session. Treat an interrupted run as
incomplete and open a new stream for subsequent work. A lost acknowledgement
leaves the publish result unknown. The SDK will never automatically retransmit
that frame or replay events from the gap.

## SDK guides

- [Rust](sdks/rust.md#publish-one-result-in-chunks)
- [Python](sdks/python.md#publish-one-result-in-chunks)
- [TypeScript](sdks/typescript.md#publish-one-result-in-chunks)
- [Go](sdks/go.md#publish-one-result-in-chunks)
- [C#](sdks/csharp.md#publish-one-result-in-chunks)
