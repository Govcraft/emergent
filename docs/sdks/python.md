# Python SDK

The `emergent-client` package provides the Python SDK for building custom Sources, Handlers, and Sinks. Use this when marketplace exec primitives are not enough -- you need persistent state across messages, custom protocols, or complex async logic.

For stateless transformations (jq, model calls, data extraction), use the marketplace exec primitives instead. See [Getting Started](../getting-started.md).

If the engine requires a [verified Agent URI](../agent-identity.md), call
[`authenticate_agent`](../../sdks/py/README.md#authenticate-an-agent)
immediately after connecting and before subscribing or publishing.

## Installation

```bash
pip install emergent-client
```

Or with uv:

```bash
uv add emergent-client
```

- **PyPI**: [emergent-client](https://pypi.org/project/emergent-client/)

## Quick Examples

### Sink (consume messages)

```python
from emergent import EmergentSink

async for msg in EmergentSink.messages("my_sink", ["timer.tick"]):
    print(msg.payload)
```

### Handler (transform messages)

```python
from emergent import run_handler, create_message

async def process(msg, handler):
    data = msg.payload_as(dict)
    enriched = {**data, "processed_by": "python"}
    await handler.publish(
        create_message("data.enriched")
        .caused_by(msg.id)
        .payload(enriched)
    )

import asyncio
asyncio.run(run_handler("enricher", ["data.raw"], process))
```

### Source (publish messages)

```python
from emergent import run_source, create_message

async def timer_logic(source, shutdown_event):
    while not shutdown_event.is_set():
        try:
            await asyncio.wait_for(shutdown_event.wait(), timeout=5.0)
            break
        except asyncio.TimeoutError:
            await source.publish(
                create_message("timer.tick").payload({"count": 1})
            )

import asyncio
asyncio.run(run_source("my_timer", timer_logic))
```

## Recovering a connection

Use a [reconnecting runner](reconnect.md) to keep state across a dropped
connection. Recovery is opt-in. Set `resubscribe` to restore a handler or sink's
original topics. See the [source, handler and sink examples](../../sdks/py/README.md#recovering-a-connection).

## Publish statistics

Sources and handlers expose `publish_stats()` for fire-and-forget
`publish()` calls. The snapshot can lag behind writes. It excludes
`publish_ack()`, internal queries and local write failures.

See [publish outcomes and warning counts](../../sdks/py/README.md#fire-and-forget-publish-statistics).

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

See [stream delivery and the live example](../streaming.md) for wire fields,
rate limits and recovery behavior.

## Streaming Publish

Publish a batch or async stream of messages. Each message is sent individually so subscribers begin consuming immediately.

```python
# From a list
messages = [
    create_message("record.imported").payload(record)
    for record in records
]
count = await source.publish_all(messages)

# From an async generator
async def generate_messages():
    for i in range(100):
        yield create_message("batch.item").payload({"index": i})

count = await source.publish_stream(generate_messages())
```

Both `publish_all` and `publish_stream` are available on `EmergentSource` and `EmergentHandler`.

## Full Documentation

See the complete SDK README for the full API reference, advanced patterns, error handling, and configuration examples:

- [Python SDK README](../../sdks/py/README.md)

## See Also

- [Rust SDK](rust.md) - crates.io: [emergent-client](https://crates.io/crates/emergent-client)
- [TypeScript SDK](typescript.md) - JSR: [@govcraft/emergent](https://jsr.io/@govcraft/emergent)
- [Go SDK](go.md) - `go get github.com/govcraft/emergent/sdks/go`
- [C# SDK](csharp.md) for .NET file-based apps
- [Sources](../primitives/sources.md) - Building data ingress
- [Handlers](../primitives/handlers.md) - Building transformations
- [Sinks](../primitives/sinks.md) - Building data egress
- [Configuration](../configuration.md) - TOML reference
