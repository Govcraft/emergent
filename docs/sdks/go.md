# Go SDK

The `emergent` package provides the Go SDK for building custom Sources, Handlers, and Sinks. Use this when marketplace exec primitives are not enough -- you need persistent state across messages, custom protocols, or high-performance processing.

For stateless transformations (jq, model calls, data extraction), use the marketplace exec primitives instead. See [Getting Started](../getting-started.md).

If the engine requires a [verified Agent URI](../agent-identity.md), call
[`AuthenticateAgent`](../../sdks/go/README.md#authenticate-an-agent)
immediately after connecting and before subscribing or publishing.

## Installation

```bash
go get github.com/govcraft/emergent/sdks/go
```

Then import:

```go
import emergent "github.com/govcraft/emergent/sdks/go"
```

## Quick Examples

### Sink (consume messages)

```go
emergent.RunSink("my_sink", []string{"timer.tick"}, func(msg *emergent.EmergentMessage) error {
    var data struct {
        Count int64 `json:"count"`
    }
    msg.PayloadAs(&data)
    fmt.Printf("Tick #%d\n", data.Count)
    return nil
})
```

### Handler (transform messages)

```go
emergent.RunHandler("my_handler", []string{"data.raw"}, func(msg *emergent.EmergentMessage, handler *emergent.EmergentHandler) error {
    var input struct {
        Value int64 `json:"value"`
    }
    msg.PayloadAs(&input)

    result, _ := emergent.NewMessage("data.processed")
    result.WithCausationFromMessage(msg.ID).
        WithPayload(map[string]any{"doubled": input.Value * 2})

    return handler.Publish(result)
})
```

### Source (publish messages)

```go
emergent.RunSource("my_source", func(ctx context.Context, source *emergent.EmergentSource) error {
    ticker := time.NewTicker(3 * time.Second)
    defer ticker.Stop()

    for {
        select {
        case <-ctx.Done():
            return nil
        case <-ticker.C:
            msg, _ := emergent.NewMessage("timer.tick")
            msg.WithPayload(map[string]any{"timestamp": time.Now().UnixMilli()})
            source.Publish(msg)
        }
    }
})
```

## Full Documentation

See the complete SDK README for the full API reference, message types, error handling, and configuration examples:

- [Go SDK README](../../sdks/go/README.md)

## Core Types

### EmergentMessage

The universal message envelope:

```go
msg, _ := emergent.NewMessage("event.type")
msg.WithPayload(map[string]any{"key": "value"}).
    WithSource("my_source")

// With causation tracking
response, _ := emergent.NewMessage("event.processed")
response.WithCausationFromMessage(originalMsg.ID).
    WithPayload(map[string]any{"result": "ok"})

// With metadata
msg, _ := emergent.NewMessage("event.type")
msg.WithPayload(map[string]any{"data": 42}).
    WithMetadata(map[string]any{"trace_id": "abc123"})

// With correlation ID
msg, _ := emergent.NewMessage("api.response")
msg.WithCorrelationID("request-123").
    WithPayload(map[string]any{"status": "ok"})
```

### Message Fields

| Field | Type | Description |
|-------|------|-------------|
| `ID` | `MessageId` | Unique ID (`msg_<UUIDv7>`) |
| `MessageType` | `MessageType` | Type for subscription matching |
| `Source` | `PrimitiveName` | Primitive that emitted this |
| `CorrelationID` | `string` | Groups related messages |
| `CausationID` | `string` | ID of triggering message |
| `TimestampMs` | `Timestamp` | Unix timestamp in milliseconds |
| `Payload` | `any` | Application data |
| `Metadata` | `any` | Optional routing/debug info |

### Payload Extraction

```go
var payload MyPayload
err := msg.PayloadAs(&payload)
```

## Helper Functions

Helpers handle connection, signal handling (SIGTERM/SIGINT), graceful shutdown, and cleanup automatically:

```go
// Source: ctx is cancelled on SIGTERM/SIGINT, or when the engine leaves
emergent.RunSource("name", func(ctx context.Context, source *emergent.EmergentSource) error {
    // Your source logic
})

// Handler: called for each message
emergent.RunHandler("name", []string{"topic"}, func(msg *emergent.EmergentMessage, h *emergent.EmergentHandler) error {
    // Process msg, optionally h.Publish(...)
})

// Sink: called for each message
emergent.RunSink("name", []string{"topic"}, func(msg *emergent.EmergentMessage) error {
    // Consume msg
})
```

From 0.14.0 `RunSource` also cancels `ctx` when the engine closes
the connection. A Source subscribes to nothing, so no stream ends to tell it the
engine is gone. On 0.13.1 and earlier only SIGTERM and SIGINT cancelled it.

## Recovering a connection

Use a [reconnecting runner](reconnect.md) to keep state across a dropped
connection. Recovery is opt-in. Set `Resubscribe` to restore a handler or sink's
original topics. See the [source, handler and sink examples](../../sdks/go/README.md#recovering-a-connection).

## Publish statistics

Sources and handlers expose `PublishStats()` for fire-and-forget
`Publish()` calls. The snapshot can lag behind writes. It excludes
`PublishAck()`, internal queries and local write failures.

See [publish outcomes and warning counts](../../sdks/go/README.md#fire-and-forget-publish-statistics).

## API Reference

### Source API

| Method | Description |
|--------|-------------|
| `ConnectSource(name, opts)` | Connect to engine |
| `Publish(message)` | Send a message (fire-and-forget) |
| `PublishStats()` | Snapshot of accepted, rejected and unanswered fire-and-forget publishes |
| `PublishAll(messages)` | Publish all messages from a slice, return count |
| `PublishStream(ctx, ch)` | Publish messages from a channel, return count |
| `Discover(ctx)` | List the IPC type names and IPC-exposed actors the engine reports (`SystemEvent`, `message_broker`). These are not Emergent topics or primitives: use `GetTopology` on a sink, or `GET /api/topology`, for those |
| `Close()` | Graceful disconnection |
| `Name()` | Get this source's name |

### Handler API

| Method | Description |
|--------|-------------|
| `ConnectHandler(name, opts)` | Connect to engine |
| `Subscribe(ctx, types)` | Subscribe and get message stream |
| `Publish(message)` | Send a message |
| `PublishStats()` | Snapshot of accepted, rejected and unanswered fire-and-forget publishes |
| `PublishAll(messages)` | Publish all messages from a slice, return count |
| `PublishStream(ctx, ch)` | Publish messages from a channel, return count |
| `Unsubscribe(ctx, types)` | Remove subscriptions |
| `Discover(ctx)` | List the IPC type names and IPC-exposed actors the engine reports (`SystemEvent`, `message_broker`). These are not Emergent topics or primitives: use `GetTopology` on a sink, or `GET /api/topology`, for those |
| `Close()` | Graceful disconnection |
| `SubscribedTypes()` | Get current subscriptions |

### Sink API

| Method | Description |
|--------|-------------|
| `ConnectSink(name, opts)` | Connect to engine |
| `Subscribe(ctx, types)` | Subscribe and get message stream |
| `GetMySubscriptions(ctx)` | Query configured subscriptions from engine |
| `GetTopology(ctx)` | Query current system topology |
| `Unsubscribe(ctx, types)` | Remove subscriptions |
| `Discover(ctx)` | List the IPC type names and IPC-exposed actors the engine reports (`SystemEvent`, `message_broker`). These are not Emergent topics or primitives: use `GetTopology` on a sink, or `GET /api/topology`, for those |
| `Close()` | Graceful disconnection |

## MessageStream

The subscription stream uses Go channels:

```go
stream, _ := handler.Subscribe(ctx, []string{"events"})

// Iterate with range (closes on shutdown)
for msg := range stream.C() {
    process(msg)
}

// Or use Next() for blocking receive
msg := stream.Next() // nil when closed

// Non-blocking receive
msg := stream.TryNext() // nil if nothing available
```

A client has one live stream, so call `Subscribe` once with every topic. From
0.14.0 a second `Subscribe` on the same client closes the earlier
stream and returns a new one, which receives the earlier topics too because the
engine keeps those subscriptions. On 0.13.1 and earlier the earlier stream was
left open and unfed, and nothing ever closed it.

## Publish one result in chunks

Use `OpenStream` on a Source or Handler. Pass a triggering message as the
second argument to inherit its trace, or `nil` to start a fresh trace.

```go
func report(handler *emergent.EmergentHandler, request *emergent.EmergentMessage) error {
    out, err := handler.OpenStream("tests.output", request)
    if err != nil { return err }
    defer out.Interrupt("interrupted") // No effect after a successful close.
    if err := out.Chunk(map[string]string{"line": "Starting tests"}); err != nil {
        return err
    }
    return out.Close()
}
```

In a separate sink, pass the `MessageStream` from `Subscribe` to one reader.

```go
events, err := emergent.NewStreamSubscriber(messages, 30*time.Second)
if err != nil { return err }
for {
    event, err := events.Next(ctx)
    if errors.Is(err, io.EOF) { return nil }
    if err != nil { return err }
    switch event.Kind {
    case "chunk":
        fmt.Println(event.Message.Payload)
    case "gap":
        fmt.Println("Expected", event.Expected, "received", event.Index)
    case "timeout":
        fmt.Println("Idle", event.StreamID)
    case "end":
        if event.Error != "" { fmt.Println(event.Error) }
    }
}
```

Each stream uses one topic and one stream ID. Starts and chunks share the
bounded publish window. Check publish statistics for asynchronous refusals.
A terminal frame waits for its own broker reply. Subscribers report missing
indices before yielding the next frame. Keep reading until end or timeout.
An interrupted end can also mean that the subscription closed early.

See [stream delivery and the live example](../streaming.md) for wire fields,
rate limits and recovery behavior.

## Streaming Publish

Publish a batch or channel of messages. Each message is sent individually so subscribers begin consuming immediately. Both methods return the count of successfully published messages and stop on the first error.

### From a slice

```go
messages := make([]*emergent.EmergentMessage, len(records))
for i, r := range records {
    msg, _ := emergent.NewMessage("record.imported")
    msg.WithPayload(r)
    messages[i] = msg
}
count, err := source.PublishAll(messages)
```

### From a channel

```go
ch := make(chan *emergent.EmergentMessage, 32)
go func() {
    defer close(ch)
    for i := 0; i < 100; i++ {
        msg, _ := emergent.NewMessage("batch.item")
        msg.WithPayload(map[string]any{"index": i})
        ch <- msg
    }
}()
count, err := source.PublishStream(ctx, ch)
```

Both `PublishAll` and `PublishStream` are available on `EmergentSource` and `EmergentHandler`.

## Error Handling

A failed subscribe, publish or discover returns a `SubscriptionError`,
`PublishError` or `DiscoveryError` that wraps its cause. Use `errors.As` to
reach the cause:

```go
stream, err := sink.Subscribe(ctx, []string{"timer.tick"})

var timeoutErr *emergent.TimeoutError
var connErr *emergent.ConnectionError
var subErr *emergent.SubscriptionError
switch {
case errors.As(err, &timeoutErr):
    fmt.Fprintf(os.Stderr, "Timed out after %s\n", timeoutErr.Dur)
case errors.As(err, &connErr):
    fmt.Fprintf(os.Stderr, "Connection failed: %s\n", connErr.Msg)
case errors.As(err, &subErr):
    fmt.Fprintf(os.Stderr, "Engine rejected %v: %s\n", subErr.MessageTypes, subErr.Msg)
case err != nil:
    fmt.Fprintf(os.Stderr, "Error: %v\n", err)
}
```

From 0.14.0 the three wrapping errors have an `Err` field and an
`Unwrap` method; `Err` is nil when the engine rejected the request. On 0.13.1
and earlier the cause was flattened into `Msg`, so `errors.As` could not find a
`TimeoutError` behind a subscribe, publish or discover.

`ConnectionError` keeps its cause the same way from 0.14.0: `Err` holds the
`net` error from a refused dial or a failed write, so
`errors.Is(err, syscall.ECONNREFUSED)` and `errors.As(err, &opErr)` with a
`*net.OpError` work, through a `SubscriptionError` wrapped around it too. `Err`
is nil where nothing sits underneath, as in "not connected" and "connection
closed". On 0.13.1 and earlier `ConnectionError` had only `Msg`.

### Error Types

| Error | Description |
|-------|-------------|
| `SocketNotFoundError` | Engine socket does not exist |
| `ConnectionError` | Failed to connect to engine |
| `TimeoutError` | Operation timed out |
| `SubscriptionError` | Subscription request failed |
| `DiscoveryError` | Discovery request failed |
| `ProtocolError` | Unexpected protocol message |
| `PublishError` | Message publish failed |
| `DisposedError` | Operation on closed client |
| `ValidationError` | Invalid message type or name |

## Graceful Shutdown

With helpers, shutdown is automatic. For manual control:

```go
source, _ := emergent.ConnectSource("my_source", nil)
defer source.Close()

ctx, cancel := signal.NotifyContext(context.Background(), syscall.SIGTERM, syscall.SIGINT)
defer cancel()

<-ctx.Done()
```

For Handlers and Sinks, the SDK automatically handles `system.shutdown` from the engine -- the message stream closes and the `for range stream.C()` loop exits naturally.

## Configuration

Add Go primitives to `emergent.toml`:

```toml
[[sources]]
name = "timer-go"
path = "./timer-go"
args = ["--interval", "3000"]
enabled = true
publishes = ["timer.tick"]
```

## See Also

- [Rust SDK](rust.md) - crates.io: [emergent-client](https://crates.io/crates/emergent-client)
- [TypeScript SDK](typescript.md) - JSR: [@govcraft/emergent](https://jsr.io/@govcraft/emergent)
- [Python SDK](python.md) - PyPI: [emergent-client](https://pypi.org/project/emergent-client/)
- [C# SDK](csharp.md) for .NET file-based apps
- [Sources](../primitives/sources.md) - Building data ingress
- [Handlers](../primitives/handlers.md) - Building transformations
- [Sinks](../primitives/sinks.md) - Building data egress
- [Configuration](../configuration.md) - TOML reference
