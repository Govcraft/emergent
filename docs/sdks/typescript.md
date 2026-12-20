# TypeScript SDK

The `@govcraft/emergent` package provides the TypeScript/Deno SDK for building custom Sources, Handlers, and Sinks. Use this when marketplace exec primitives are not enough -- you need persistent state across messages, custom protocols, or complex async logic.

For stateless transformations (jq, model calls, data extraction), use the marketplace exec primitives instead. See [Getting Started](../getting-started.md).

If the engine requires a [verified Agent URI](../agent-identity.md), call
[`authenticateAgent`](../../sdks/ts/README.md#authenticate-an-agent)
immediately after connecting and before subscribing or publishing.

## Installation

```bash
deno add jsr:@govcraft/emergent
```

Or import directly without installing:

```typescript
import { EmergentSink } from "jsr:@govcraft/emergent";
```

- **JSR**: [@govcraft/emergent](https://jsr.io/@govcraft/emergent)

## Quick Examples

### Sink (consume messages)

```typescript
import { runSink } from "jsr:@govcraft/emergent";

await runSink("my_sink", ["timer.tick"], async (msg) => {
  const data = msg.payloadAs<{ count: number }>();
  console.log(`Tick #${data.count}`);
});
```

### Handler (transform messages)

```typescript
import { runHandler } from "jsr:@govcraft/emergent";

await runHandler("my_handler", ["data.raw"], async (msg, handler) => {
  const data = msg.payloadAs<{ value: number }>();
  await handler.publish({
    messageType: "data.processed",
    causationId: msg.id,
    payload: { doubled: data.value * 2 },
  });
});
```

### Source (publish messages)

```typescript
import { runSource } from "jsr:@govcraft/emergent";

await runSource("my_source", async (source, shutdown) => {
  const intervalId = setInterval(async () => {
    await source.publish({
      messageType: "timer.tick",
      payload: { timestamp: Date.now() },
    });
  }, 3000);

  await new Promise<void>((resolve) => {
    shutdown.addEventListener("abort", () => {
      clearInterval(intervalId);
      resolve();
    });
  });
});
```

## Recovering a connection

Use a [reconnecting runner](reconnect.md) to keep state across a dropped
connection. Recovery is opt-in. Set `resubscribe` to restore a handler or sink's
original topics. See the [source, handler and sink examples](../../sdks/ts/README.md#recovering-a-connection).

## Publish statistics

Sources and handlers expose `publishStats()` for fire-and-forget
`publish()` calls. The snapshot can lag behind writes. It excludes
`publishAck()`, internal queries and local write failures.

See [publish outcomes and warning counts](../../sdks/ts/README.md#fire-and-forget-publish-statistics).

## Publish one result in chunks

Use `openStream` on a Source or Handler. Pass a triggering message as the
second argument to inherit its trace. Explicitly call `close()` on success.
Leaving an `await using` scope with an open stream signals interruption.

```typescript
import { StreamSubscriber } from "@govcraft/emergent";

await using output = await handler.openStream("tests.output", request);
await output.chunk({ line: "Starting tests" });
await output.chunk({ line: "All tests passed" });
await output.close();

// In a separate sink, the timeout is in milliseconds.
const messages = await sink.subscribe("tests.output");
for await (const event of new StreamSubscriber(messages, 30_000)) {
  if (event.kind === "chunk") console.log(event.message.payload);
  if (event.kind === "gap") console.error(event.expected, event.received);
  if (event.kind === "timeout") console.error("Idle", event.streamId);
  if (event.kind === "end" && event.error) console.error(event.error);
}
```

Call `await output.interrupt(reason)` on failure. Await `client.disconnect()`
for graceful cleanup. Synchronous `client.close()` closes the socket immediately.

Each stream uses one topic and one stream ID. Starts and chunks share the
bounded publish window. Check publish statistics for asynchronous refusals.
A terminal frame waits for its own broker reply. Subscribers report missing
indices before yielding the next frame. Keep reading until end or timeout.
An interrupted end can also mean that the subscription closed early.

See [stream delivery and the live example](../streaming.md) for wire fields,
rate limits and recovery behavior.

## Streaming Publish

Publish a batch or async stream of messages. Each message is sent individually so subscribers begin consuming immediately.

```typescript
// From an array
const messages = records.map(r =>
  createMessage("record.imported").payload(r)
);
const count = await source.publishAll(messages);

// From an async generator
async function* generateMessages() {
  for (let i = 0; i < 100; i++) {
    yield createMessage("batch.item").payload({ index: i });
  }
}
const count = await source.publishStream(generateMessages());
```

Both `publishAll` and `publishStream` are available on `EmergentSource` and `EmergentHandler`.

## Full Documentation

See the complete SDK README for the full API reference, advanced patterns, error handling, and configuration examples:

- [TypeScript SDK README](../../sdks/ts/README.md)

## See Also

- [Rust SDK](rust.md) - crates.io: [emergent-client](https://crates.io/crates/emergent-client)
- [Python SDK](python.md) - PyPI: [emergent-client](https://pypi.org/project/emergent-client/)
- [Go SDK](go.md) - `go get github.com/govcraft/emergent/sdks/go`
- [C# SDK](csharp.md) for .NET file-based apps
- [Sources](../primitives/sources.md) - Building data ingress
- [Handlers](../primitives/handlers.md) - Building transformations
- [Sinks](../primitives/sinks.md) - Building data egress
- [Configuration](../configuration.md) - TOML reference
