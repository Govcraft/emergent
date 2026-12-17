# emergent-client

Python SDK for building event-driven workflows on the
[Emergent](https://github.com/govcraft/emergent) engine. Connect to a running
engine over Unix IPC and publish or consume messages through three typed
primitives: **Source**, **Handler**, and **Sink**.

```python
from emergent import EmergentSink

async for msg in EmergentSink.messages("my_sink", ["timer.tick"]):
    print(msg.payload)
```

## Install

```bash
pip install emergent-client
```

Or with [uv](https://docs.astral.sh/uv/):

```bash
uv add emergent-client
```

Then import:

```python
from emergent import EmergentSource, EmergentHandler, EmergentSink
```

## Three Primitives

Every Emergent workflow is composed of Sources, Handlers, and Sinks. Each
primitive has a single, well-defined role:

| Primitive     | Subscribe | Publish | Role                                        |
| ------------- | --------- | ------- | ------------------------------------------- |
| **Source**    | --        | Yes     | Ingress -- bring data into the system       |
| **Handler**   | Yes       | Yes     | Processing -- transform, enrich, or route   |
| **Sink**      | Yes       | --      | Egress -- persist, display, or forward data |

## Quick Start

### Sink -- consume messages

A Sink subscribes to message types and processes each one as it arrives.
`EmergentSink.messages` is a convenience method that connects, subscribes, and
yields messages in a single call:

```python
from emergent import EmergentSink

async for msg in EmergentSink.messages("my_sink", ["timer.tick"]):
    data = msg.payload_as(dict)
    print(f"Tick #{data['sequence']}")
```

For explicit lifecycle control, connect and subscribe separately:

```python
async with await EmergentSink.connect("my_sink") as sink:
    async with await sink.subscribe(["timer.tick", "timer.filtered"]) as stream:
        async for msg in stream:
            print(msg.message_type, msg.payload)
```

### Source -- publish messages

A Source publishes messages into the engine. It cannot subscribe:

```python
from emergent import EmergentSource

async with await EmergentSource.connect("my_source") as source:
    await source.publish("sensor.reading", {"value": 42.5, "unit": "celsius"})
```

### Handler -- subscribe and publish

A Handler subscribes to incoming messages and publishes new ones. Use
`caused_by` to link output messages to the input that triggered them:

```python
from emergent import EmergentHandler, create_message

async with await EmergentHandler.connect("order_processor") as handler:
    async with await handler.subscribe(["order.created"]) as stream:
        async for msg in stream:
            await handler.publish(
                create_message("order.processed")
                .caused_by(msg.id)
                .payload({"status": "ok"})
            )
```

## Authenticate an agent

When the engine requires an [Agent URI](../../docs/agent-identity.md), connect
explicitly. Call `authenticate_agent` once before any publish or subscription.
The callback takes bytes and returns a 64-byte Ed25519 signature. An
`Ed25519PrivateKey` from `cryptography` provides the required `sign` method.

```python
from emergent import EmergentSource

async def propose(token, key):
    async with await EmergentSource.connect("assistant") as source:
        agent = await source.authenticate_agent("emergent:work", token, key.sign)
        await source.publish_ack("action.proposed", {"action": "draft_reply"})
        return agent.uri
```

Handlers and sinks authenticate the same way before `subscribe`. Read
`message.verified_agent` for the immediate publisher's verified identity
or `None`. Trust that record only on messages from a trusted, identity-aware
engine. Reconnect after failure or expiry and prove possession on every socket.

## Publishing Messages

Every primitive that can publish supports three calling styles. All three
produce the same result:

```python
# Shorthand -- type string and payload dict
await source.publish("timer.tick", {"count": 1})

# MessageBuilder -- fluent API with auto-build
await source.publish(
    create_message("timer.tick").payload({"count": 1})
)

# Full EmergentMessage object
await source.publish(message)
```

## Publish one result in chunks

Use `open_stream` on a Source or Handler. In a handler, pass the triggering
message as the second argument to inherit its trace. A normal context exit
closes the stream. An exception attempts to send an interrupted end.

```python
from emergent import StreamSubscriber

async with await handler.open_stream("tests.output", request) as output:
    await output.chunk({"line": "Starting tests"})
    await output.chunk({"line": "All tests passed"})

# In a separate sink, the timeout is in seconds.
messages = await sink.subscribe(["tests.output"])
async for event in StreamSubscriber(messages, idle_timeout=30):
    if event.kind == "chunk" and event.message is not None:
        print(event.message.payload["line"])
    elif event.kind == "gap":
        print("Missing frames", event.expected, "through", event.received - 1)
    elif event.kind == "timeout" or event.error:
        print("Incomplete run", event.stream_id, event.error)
```

Use `await output.interrupt(reason)` to report failure explicitly. Await
`client.disconnect()` for graceful cleanup. Synchronous `client.close()`
cancels outstanding work immediately.

Each stream uses one topic and one stream ID. Starts and chunks share the
bounded publish window. Check publish statistics for asynchronous refusals.
A terminal frame waits for its own broker reply. Subscribers report missing
indices before yielding the next frame. Keep reading until end or timeout.
An interrupted end can also mean that the subscription closed early.

## Streaming Publish

Publish a collection or async stream of messages. Each message is sent
individually so subscribers begin consuming immediately. Both methods return
the count of successfully published messages and stop on the first error.

```python
# From a list or any Iterable
messages = [
    create_message("record.imported").payload(record)
    for record in records
]
count = await source.publish_all(messages)

# From an async generator or any AsyncIterable
async def generate_messages():
    for i in range(100):
        yield create_message("batch.item").payload({"index": i})

count = await source.publish_stream(generate_messages())
```

Both `publish_all` and `publish_stream` are available on `EmergentSource` and
`EmergentHandler`.

## Building Messages

`create_message` returns a fluent builder for constructing immutable
`EmergentMessage` instances:

```python
from emergent import create_message

msg = (
    create_message("sensor.reading")
    .payload({"value": 42.5, "unit": "celsius"})
    .metadata({"sensor_id": "temp-01", "location": "room-a"})
    .build()
)
```

Link messages into traceable chains with `caused_by` and `correlated_with`:

```python
reply = (
    create_message("order.confirmed")
    .caused_by(original_msg.id)
    .correlated_with(request_id)
    .payload({"confirmed": True})
    .build()
)
```

The builder sets `id` (TypeID format) and `timestamp_ms` automatically. Call
`.build()` explicitly when you need the message object, or pass the builder
directly to `publish()`, which calls `.build()` for you.

## Subscribing to Messages

`subscribe` accepts a list or variadic arguments:

```python
# List form
stream = await sink.subscribe(["timer.tick", "timer.filtered"])

# Variadic form
stream = await sink.subscribe("timer.tick", "timer.filtered")
```

Iterate over the returned `MessageStream` with `async for`:

```python
async for msg in stream:
    data = msg.payload_as(dict)
    print(data["count"])
```

`MessageStream` implements `AsyncIterator` and the async context manager
protocol, so you can use `async with` for automatic cleanup:

```python
async with await sink.subscribe(["timer.tick"]) as stream:
    async for msg in stream:
        print(msg.payload)
```

The stream also ends when the connection to the engine is lost, so the loop
stops and the code after it runs. See [Error Handling](#error-handling).

A client has one live stream, so call `subscribe` once with every topic. From
0.14.0 a second `subscribe` on the same client ends the earlier
stream, so an `async for` over it stops, and returns a new one. The engine keeps
the earlier subscriptions, so the new stream receives the earlier topics as well
as the new ones. The earlier stream ends when the second call starts, even if
that call then fails. On 0.13.1 and earlier the earlier stream was left open and
unfed, and nothing ever ended it, not even `close()`. To read two sets of topics
apart from each other, connect two clients.

### Typed payloads with Pydantic

`payload_as` validates dict payloads against Pydantic models automatically:

```python
from pydantic import BaseModel

class SensorReading(BaseModel):
    value: float
    unit: str

async for msg in EmergentSink.messages("my_sink", ["sensor.reading"]):
    reading = msg.payload_as(SensorReading)
    print(f"{reading.value} {reading.unit}")
```

## Resource Cleanup

All primitives implement the async context manager protocol. Use `async with`
for automatic cleanup (recommended), or call `close()` / `disconnect()`
manually:

```python
# Automatic cleanup (recommended)
async with await EmergentSink.connect("my_sink") as sink:
    ...

# Manual cleanup
sink = await EmergentSink.connect("my_sink")
# ... use sink ...
await sink.disconnect()
```

The SDK subscribes to `system.shutdown` internally. When the Emergent engine
signals a graceful shutdown, active message streams close automatically.

## Helper Functions

`run_source`, `run_handler`, and `run_sink` eliminate connection and
signal-handling boilerplate. Each helper connects, sets up SIGTERM/SIGINT
handlers, runs your callback, and disconnects on completion:

```python
import asyncio
from emergent import run_source, run_handler, run_sink, create_message

# Source -- custom event loop with shutdown signal
async def timer_logic(source, shutdown_event):
    count = 0
    while not shutdown_event.is_set():
        try:
            await asyncio.wait_for(shutdown_event.wait(), timeout=3.0)
            break
        except asyncio.TimeoutError:
            count += 1
            await source.publish(
                create_message("timer.tick").payload({"count": count})
            )

await run_source("my_timer", timer_logic)

# Handler -- called once per message
async def process(msg, handler):
    await handler.publish(
        create_message("processed").caused_by(msg.id).payload({"done": True})
    )

await run_handler("my_handler", ["raw.event"], process)

# Sink -- called once per message
async def consume(msg):
    print(msg.payload)

await run_sink("my_sink", ["timer.tick"], consume)
```

The name argument is optional. When omitted or set to `None`, the helper reads
from the `EMERGENT_NAME` environment variable.

`run_source` sets `shutdown_event` on SIGTERM, on SIGINT, and, from
0.14.0, when the engine closes the connection. A Source subscribes to nothing,
so no stream ends to tell it the engine is gone, and a lost connection is the
only notice an engine that was killed ever gives. On 0.13.1 and earlier only the
two signals set the event, so a Source that caught its publish errors kept
running against a dead socket unless the engine had spawned it on Linux, where
the kernel signals the child when its parent dies. `run_handler` and `run_sink`
end with their message stream, which a lost connection closes.

## Recovering a connection

Choose a reconnecting runner to keep state in memory across brief socket
interruptions. Direct clients and the original helpers keep their existing
behavior. Each function below runs a separate primitive. The source counts
admitted sessions, the handler forwards each announcement and the sink
receives future audit events.

```python
import asyncio

from emergent import (
    EmergentHandler,
    EmergentMessage,
    EmergentSource,
    ReconnectPolicy,
    run_reconnecting_handler,
    run_reconnecting_sink,
    run_reconnecting_source,
)

restore = ReconnectPolicy(resubscribe=True)


async def sensor() -> None:
    session = 0

    async def online(source: EmergentSource, stop: asyncio.Event) -> None:
        nonlocal session
        session += 1
        await source.publish_ack("sensor.online", session)
        await stop.wait()

    await run_reconnecting_source("sensor", online)


async def transform() -> None:
    async def forward(msg: EmergentMessage, handler: EmergentHandler) -> None:
        await handler.publish_ack("audit.session", msg.payload)

    await run_reconnecting_handler("transform", ["sensor.online"], forward, policy=restore)


async def audit() -> None:
    async def record(msg: EmergentMessage) -> None:
        print(msg.payload)

    await run_reconnecting_sink("audit", ["audit.*"], record, policy=restore)
```

The first attempt is immediate. By default the entire run gets three more
attempts. Delays start at 100 ms and double up to two seconds. Dialing and
admission share a 30-second deadline per attempt. During admission, only a typed
full-engine refusal triggers a retry. Missing sockets, authorization and
protocol errors, timeouts and callback failures end the run.

After a drop, a source should finish its callback successfully when signaled.
Handlers and sinks require `resubscribe` to restore their original topics. A
matching shutdown, explicit close or cancellation stops recovery. No publish
is replayed, and events sent during a gap can be missed.

Durations in `ReconnectPolicy` use seconds. Cancel the runner task to stop
recovery. On the main thread, the runners handle SIGTERM and SIGINT and
restore the previous handlers on exit. See the [retry limits and delivery guarantees](https://github.com/Govcraft/emergent/blob/main/docs/sdks/reconnect.md).

## Error Handling

All SDK errors extend `EmergentError` and include a machine-readable `code`
property. Catch specific error types for precise control:

```python
from emergent import (
    EmergentSource,
    SocketNotFoundError,
    ConnectionError,
    TimeoutError,
)

try:
    source = await EmergentSource.connect("my_source")
except SocketNotFoundError as e:
    print(f"Engine not running at: {e.socket_path}")
except TimeoutError as e:
    print(f"Timed out after {e.timeout}s")
except ConnectionError as e:
    print(f"Connection failed: {e}")
```

### Fire-and-forget publish statistics

Sources and handlers expose `publish_stats()` for fire-and-forget
`publish()` calls. The snapshot can lag behind writes. It excludes
`publish_ack()`, internal queries and local write failures.

| Counter | What happened |
|---|---|
| `accepted` | The broker mailbox accepted the message. Subscriber delivery is still unconfirmed. |
| `rejected` | The engine refused the message. |
| `unanswered` | The connection closed or the reply timed out. Delivery is unknown. |

The SDK tracks up to 1,024 outstanding publishes per connection. When the
window fills, waiting for a slot uses the write deadline. After a successful
write the reply has up to 10 seconds, or the configured timeout if shorter.
Closing the client counts outstanding writes as unanswered.

The first refusal logs a warning immediately. Further refusals share one
warning per second per connection, with a final summary on close. The count
covers all topics. The message type and reason describe the latest refusal.

### Write deadlines

The request timeout covers socket drain and the reply. If a drain times out
or is cancelled, the client aborts the connection to discard buffered bytes
and prevent another write on a partial frame.

A reply timeout after a complete write leaves delivery uncertain. Retrying
can duplicate the event. Use a stable key when duplicate effects matter.

### Error Types

| Error                 | Code                  | Extra Fields     | Raised when                                                                  |
| --------------------- | --------------------- | ---------------- | ---------------------------------------------------------------------------- |
| `ConnectionError`     | `CONNECTION_FAILED`   |                  | The socket cannot be reached, a request cannot be sent, or the client closes |
| `SocketNotFoundError` | `SOCKET_NOT_FOUND`    | `socket_path`    | No socket file exists at the path                                            |
| `TimeoutError`        | `TIMEOUT`             | `timeout`        | The engine does not answer a request in time                                 |
| `ProtocolError`       | `PROTOCOL_ERROR`      |                  | A frame cannot be encoded or decoded                                         |
| `SubscriptionError`   | `SUBSCRIPTION_FAILED` | `message_types`  | The engine rejects a subscription, including the one a topology query makes  |
| `PublishError`        | `PUBLISH_FAILED`      | `message_type`   | The broker rejects an acknowledged publish, or the socket refuses a publish  |
| `DiscoveryError`      | `DISCOVERY_FAILED`    |                  | The engine rejects `discover()`, or its reply is malformed                   |
| `DisposedError`       | `DISPOSED`            |                  | A closed client is used                                                      |
| `StreamError`         | `STREAM_ERROR`        |                  | `stream_offer` or `stream_consume` times out or loses its stream             |
| `ValidationError`     | `VALIDATION_ERROR`    | `field`          | A message or a subscription topic is not valid                               |

`SubscriptionError` and `DiscoveryError` extend `ConnectionError`. On SDK
release 0.13.1 and earlier they were exported and never raised: each of those failures raised a
plain `ConnectionError` with the code `CONNECTION_FAILED`. An
`except ConnectionError` still catches them, so put the specific class first.
Code that compares `code` against `CONNECTION_FAILED` for one of these
failures now sees the code in the table. `PublishError` extends
`EmergentError` directly, as it always has.

When the socket refuses a write, which is what happens once the engine has gone
away, the SDK error keeps the operating system's error as `__cause__`. From
0.14.0 a refused `publish()` or `publish_ack()` raises
`PublishError`, and a refused `subscribe()`, `discover()` or other request
raises `ConnectionError`. On 0.13.1 and earlier all of them raised the built-in
error itself (`ConnectionResetError`, `BrokenPipeError`), which is not an
`EmergentError`, so an `except EmergentError` never saw it. The built-in
`ConnectionError` and the SDK's share a name and nothing else: code that caught
`OSError` for these calls should now catch the SDK class and read `__cause__`.

When the engine closes the connection, every call still waiting for an answer
(`publish_ack()`, `discover()`, `subscribe()`, `get_topology()`,
`get_my_subscriptions()`) raises `ConnectionError("Connection closed")` at once,
and the message stream ends, so an `async for` over it stops. That holds from
0.14.0. On 0.13.1 and earlier each call waited out its own timeout,
30 seconds by default, and then raised `TimeoutError`. The stream ended only
when the read failed: when the engine closed the connection cleanly it never
ended, so an `async for` consumer waited until the process was stopped.

A frame the engine sends with a malformed body is never raised to the caller.
From 0.14.0 it is logged and skipped, and the subscription stays
open. On 0.13.1 and earlier one such frame ended the read loop and closed the
stream.

A message whose envelope carries a field this SDK does not know is delivered
with that field ignored, from 0.14.0. On 0.13.1 and earlier the
wire model forbade unknown fields, so one new envelope field from the engine
would have stopped every Python subscriber from receiving messages.

## Message Shape

Every message flowing through Emergent follows the same envelope:

| Field            | Type                 | Description                          |
| ---------------- | -------------------- | ------------------------------------ |
| `id`             | `str`                | Unique TypeID (`msg_<uuidv7>`)       |
| `message_type`   | `str`                | Routing key (e.g., `"timer.tick"`)   |
| `source`         | `str`                | Name of the publishing primitive     |
| `correlation_id` | `str \| None`        | Links related messages               |
| `causation_id`   | `str \| None`        | ID of the triggering message         |
| `timestamp_ms`   | `int`                | Creation time (Unix ms)              |
| `payload`        | `Any`                | User-defined data                    |
| `metadata`       | `dict[str, Any] \| None` | Optional tracing/debug data     |

Use `msg.payload_as(MyModel)` to validate and convert the payload to a typed
Pydantic model or any other type.

## System Events

The Emergent engine broadcasts lifecycle events that your primitives can
subscribe to:

| Event Pattern              | Payload Type           | Fired When                    |
| -------------------------- | ---------------------- | ----------------------------- |
| `system.started.<name>`    | `SystemEventPayload`   | Primitive started             |
| `system.stopped.<name>`    | `SystemEventPayload`   | Primitive stopped             |
| `system.error.<name>`      | `SystemEventPayload`   | Primitive failed              |
| `system.error.<name>`      | `dict`                 | Strict declaration refusal    |
| `system.shutdown`          | `SystemShutdownPayload`| Engine shutting down          |

Check the payload's `kind` before decoding a failure. Engine 0.18 tags
declaration refusals as `rejection`. Earlier refusals omitted `kind`.

```python
from emergent import SystemEventPayload

if msg.message_type.startswith("system.started."):
    event = msg.payload_as(SystemEventPayload)
    print(f"{event.name} ({event.kind}) started with PID {event.pid}")

if msg.message_type.startswith("system.error.") and msg.payload.get("kind") in (
    "source", "handler", "sink"
):
    event = msg.payload_as(SystemEventPayload)
    if event.is_error():
        print(f"{event.name} failed: {event.error}")
```

## Requirements

- Python 3.12 or later
- A running Emergent engine with the `EMERGENT_SOCKET` environment variable set

## License

MIT OR Apache-2.0
