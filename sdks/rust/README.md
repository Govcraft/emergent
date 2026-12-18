# emergent-client

Rust SDK for building event-driven workflows on the
[Emergent](https://github.com/govcraft/emergent) engine. Connect to a running
engine over Unix IPC and publish or consume messages through three async
primitives: **Source**, **Handler**, and **Sink**.

```rust
use emergent_client::prelude::*;

#[tokio::main]
async fn main() -> emergent_client::Result<()> {
    let mut sink = EmergentSink::connect("my_sink").await?;
    let mut stream = sink.subscribe(["timer.tick"]).await?;

    while let Some(msg) = stream.next().await {
        println!("{:?}", msg.payload());
    }
    Ok(())
}
```

## Install

Add the crate to your project:

```bash
cargo add emergent-client
```

Then import the prelude for the most common types:

```rust
use emergent_client::prelude::*;
```

Or import individual types as needed:

```rust
use emergent_client::{EmergentSource, EmergentHandler, EmergentSink, EmergentMessage};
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
`EmergentSink::messages` is a convenience method that connects, subscribes, and
yields messages in a single call:

```rust
use emergent_client::prelude::*;

let mut stream = EmergentSink::messages("my_sink", ["timer.tick"]).await?;

while let Some(msg) = stream.next().await {
    let data: serde_json::Value = msg.payload_as()?;
    println!("Tick: {data}");
}
```

For explicit lifecycle control, connect and subscribe separately:

```rust
let mut sink = EmergentSink::connect("my_sink").await?;
let mut stream = sink.subscribe(["timer.tick", "timer.filtered"]).await?;

while let Some(msg) = stream.next().await {
    println!("{} {:?}", msg.message_type(), msg.payload());
}
```

A Sink or Handler has one message stream, so pass every topic to one `subscribe`
call. A second call returns `SubscriptionFailed`. From 0.14.0
it is refused before anything is sent, so the first stream and
`subscribed_types()` stay as they were. On 0.13.1 and earlier the engine was
asked first, so the refused topics started arriving on the first stream.

### Source -- publish messages

A Source publishes messages into the engine. It cannot subscribe:

```rust
use emergent_client::{EmergentSource, EmergentMessage};
use serde_json::json;

let source = EmergentSource::connect("my_source").await?;
source.publish(
    EmergentMessage::new("sensor.reading")
        .with_payload(json!({"value": 42.5, "unit": "celsius"}))
).await?;
```

`publish` returns success when the message enters the local queue, before the
engine acknowledges it. Once the SDK detects a disconnected transport, later
calls return `ConnectionFailed`. A call racing the disconnect can still return
success; `publish_stats().unanswered` records queued messages whose delivery
could not be confirmed. Messages refused before queueing are not counted.
A direct client never reconnects. The [reconnecting runners](#recovering-a-connection)
open a fresh client without replaying publishes. Use `publish_ack` when the
caller needs the engine's acceptance result.

`publish_ack` allows 30 seconds for earlier queued publishes, writer queue
admission and the broker reply together. The broker may still receive a
timed-out frame, so retrying it can duplicate the event. A successful reply
confirms broker processing. Persistence and subscriber delivery can still fail.

### Handler -- subscribe and publish

A Handler subscribes to incoming messages and publishes new ones. Use
`with_causation_from_message` to link output messages to the input that
triggered them:

```rust
use emergent_client::prelude::*;
use serde_json::json;

let mut handler = EmergentHandler::connect("order_processor").await?;
let mut stream = handler.subscribe(["order.created"]).await?;

while let Some(msg) = stream.next().await {
    handler.publish(
        EmergentMessage::new("order.processed")
            .with_causation_from_message(msg.id())
            .with_payload(json!({"status": "ok"}))
    ).await?;
}
```

## Authenticate an agent

When the engine requires an [attested Agent URI](../../docs/agent-identity.md), connect explicitly and call
`authenticate_agent` once on that connection before publishing or subscribing.
Sources, handlers and sinks all accept the same callback. Supply the audience
from your local configuration. The SDK checks the challenge against that
audience and your connection name before asking your code for a signature.

The following source uses `SigningKey` from `agent-uri-attestation` 0.8.
Pass the attestation and its matching agent key through your credential
provider. The key stays in the calling process.

```rust
use agent_uri_attestation::SigningKey;
use emergent_client::{EmergentMessage, EmergentSource};

pub async fn propose(token: &str, key: &SigningKey) -> emergent_client::Result<()> {
    let source = EmergentSource::connect("assistant").await?;
    let identity = source
        .authenticate_agent("emergent:work", token, |bytes| key.sign(bytes).to_bytes())
        .await?;
    println!("Connected as {}", identity.uri);
    source.publish_ack(EmergentMessage::new("action.proposed")).await?;
    source.disconnect().await
}
```

The two requests share a 30-second budget. Use a prompt, synchronous signer.
On failure or cancellation discard the connection. Every new connection needs
a fresh proof. A reconnecting source can authenticate inside its callback.

For handlers and sinks, call `connect`, `authenticate_agent` and `subscribe`
in that order with explicit topics. The `messages` and reconnecting helpers
subscribe before your code can sign. The `discover`, `get_my_subscriptions`
and `get_topology` helpers open separate sockets without the agent identity.
The engine refuses queries that use a protected name without a proof.

On messages received from a trusted engine with agent verification enabled,
`message.verified_agent()` reads the publisher's URI, issuer, capabilities,
token ID and expiry from `metadata.verified_agent`. It returns `None` for a
missing or malformed record. The accessor cannot authenticate data imported
from another source or a locally constructed message.

## Publishing Messages

Every primitive that can publish supports two calling styles. Both produce
the same result:

```rust
use emergent_client::{EmergentMessage, create_message};
use serde_json::json;

// Builder pattern with fluent API
source.publish(
    EmergentMessage::new("timer.tick")
        .with_payload(json!({"count": 1}))
).await?;

// Factory function (matches Python and TypeScript SDKs)
source.publish(
    create_message("timer.tick")
        .with_payload(json!({"count": 1}))
).await?;
```

## Publish one result in chunks

Use `open_stream` on a Source or Handler when subscribers should see part of a
result before the rest is ready. Pass `None` to begin a new trace. A Handler
can pass `Some(&request)` to inherit the request's correlation ID and set
causation to the request's message ID.

```rust
use emergent_client::prelude::*;

let source = EmergentSource::connect("writer").await?;
let mut output = source.open_stream("answer.text", None).await?;
output.chunk("Hello").await?;
output.chunk(" world").await?;
output.close().await?;
source.disconnect().await?;
```

Each run gets a fresh `str_` TypeID and a shared correlation ID. The start,
chunks and end are ordinary messages on the same topic. Each has a distinct
message ID. Metadata contains `stream_id`, `stream` and `index`. The start is at
zero, chunks occupy positions 1 through N, and the end is at N + 1. Start
and end carry `{}`. Each chunk carries the supplied payload.

Starts and chunks share the connection's bounded publish queue with ordinary
messages. Check `publish_stats()` for asynchronous refusals. Both `close()`
and `interrupt("reason")` consume the publisher and wait for the broker to
acknowledge the end separately. That acknowledgement confirms processing of
the end only. A subscriber can still miss frames. Dropping a publisher or
disconnecting with open streams attempts to send an end with
`metadata.error = "interrupted"`. Await `disconnect()` before exiting so
the queue can drain.

## Consume chunks as they arrive

`StreamSubscriber` adapts a Sink or Handler's `MessageStream`. It groups
interleaved runs by stream ID and yields each chunk immediately.

```rust
use emergent_client::prelude::*;
use std::time::Duration;

let messages = EmergentSink::messages("reader", ["answer.text"]).await?;
let mut events = StreamSubscriber::new(messages, Duration::from_secs(30));
while let Some(event) = events.next().await {
    let id = event.stream_id().clone();
    match event {
        StreamEvent::Start { .. } => println!("{id} opened"),
        StreamEvent::Chunk { message, .. } => println!("{id} {}", message.payload),
        StreamEvent::Gap { expected, received, .. } =>
            eprintln!("{id} expected {expected}, got {received}"),
        StreamEvent::End { error: Some(reason), .. } => eprintln!("{id} {reason}"),
        StreamEvent::End { .. } => println!("{id} finished"),
        StreamEvent::Timeout { expected, .. } => eprintln!("{id} stalled at {expected}"),
    }
}
```

A gap precedes the observed frame, including when subscribing midstream.
There is no replay. The adapter ignores malformed frames, older indices,
identity changes within an active run, and late frames for the last 1,024
finished or expired IDs. It also skips ordinary messages. Read the original
`MessageStream` directly when you need those messages too.

Each run expires independently after the selected idle interval, even when
the subscription is quiet. Poll regularly because the interval starts when
the adapter reads a frame. At EOF, each unfinished run yields an interrupted
`End` with `message: None` before the adapter returns `None`.

## Publish a sequence of independent messages

Publish a collection or async stream of messages. Each message is sent
individually so subscribers begin consuming immediately. Both methods return
the count of successfully published messages and stop on the first error.

```rust
// From a Vec or any IntoIterator
let messages: Vec<EmergentMessage> = records.iter().map(|r| {
    EmergentMessage::new("record.imported").with_payload(json!(r))
}).collect();

let count = source.publish_all(messages).await?;

// From an async stream (e.g., tokio channel)
use tokio_stream::wrappers::ReceiverStream;

let (tx, rx) = tokio::sync::mpsc::channel(32);
// ... spawn producer that sends messages into tx ...
let count = source.publish_stream(ReceiverStream::new(rx)).await?;
```

Both `publish_all` and `publish_stream` are available on `EmergentSource` and
`EmergentHandler`.

## Building Messages

`EmergentMessage::new` and `create_message` return a builder with fluent
methods for constructing messages:

```rust
use emergent_client::{EmergentMessage, create_message};
use serde_json::json;

let msg = create_message("sensor.reading")
    .with_payload(json!({"value": 42.5, "unit": "celsius"}))
    .with_metadata(json!({"sensor_id": "temp-01", "location": "room-a"}));
```

Link messages into traceable chains with `with_causation_from_message` and
`with_correlation_id`:

```rust
use emergent_client::types::CorrelationId;

let reply = EmergentMessage::new("order.confirmed")
    .with_causation_from_message(original_msg.id())
    .with_correlation_id(CorrelationId::new())
    .with_payload(json!({"confirmed": true}));
```

The builder sets `id` (TypeID format `msg_<uuidv7>`) and `timestamp_ms`
automatically.

## Subscribing to Messages

`subscribe` accepts any type that implements `IntoSubscription` -- a single
`&str`, an array, a slice, or a `Vec`:

```rust
// Single topic
let stream = sink.subscribe("timer.tick").await?;

// Array of topics
let stream = sink.subscribe(["timer.tick", "timer.filtered"]).await?;

// Slice of topics
let stream = sink.subscribe(&["timer.tick", "timer.filtered"]).await?;

// From a Vec
let topics = vec!["timer.tick".to_string()];
let stream = sink.subscribe(topics).await?;
```

Iterate over the returned `MessageStream` with `while let`:

```rust
while let Some(msg) = stream.next().await {
    let data: MyPayload = msg.payload_as()?;
    println!("{data:?}");
}
```

`MessageStream` implements `futures::Stream`, so you can use `StreamExt`
combinators (re-exported in the prelude):

```rust
use emergent_client::prelude::*;

stream
    .filter(|msg| futures::future::ready(
        msg.message_type().as_str().starts_with("timer.")
    ))
    .for_each(|msg| async move {
        println!("{:?}", msg);
    })
    .await;
```

### Typed payloads with serde

`payload_as` deserializes the JSON payload into any type that implements
`serde::DeserializeOwned`:

```rust
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct SensorReading {
    value: f64,
    unit: String,
}

while let Some(msg) = stream.next().await {
    let reading: SensorReading = msg.payload_as()?;
    println!("{} {}", reading.value, reading.unit);
}
```

## Resource Cleanup

Call `disconnect()` to cleanly close the connection. The SDK sends an
unsubscribe-all message so the server sees a normal EOF rather than a
connection reset:

```rust
let source = EmergentSource::connect("my_source").await?;
// ... use source ...
source.disconnect().await?;
```

The SDK subscribes to `system.shutdown` internally. When the Emergent engine
signals a graceful shutdown, active message streams close automatically.

## Helper Functions

`run_source`, `run_handler`, and `run_sink` eliminate connection, signal
handling, and shutdown boilerplate. Each helper connects, sets up SIGTERM
handlers, runs your async closure, and disconnects on completion.

Import them from the `helpers` module:

```rust
use emergent_client::helpers::{run_source, run_handler, run_sink};
```

### Source -- custom event loop with shutdown signal

```rust
use emergent_client::helpers::run_source;
use emergent_client::EmergentMessage;
use serde_json::json;
use std::time::Duration;

run_source(Some("my_timer"), |source, mut shutdown| async move {
    let mut interval = tokio::time::interval(Duration::from_secs(3));
    let mut count = 0u64;

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = interval.tick() => {
                count += 1;
                let msg = EmergentMessage::new("timer.tick")
                    .with_payload(json!({"count": count}));
                source.publish(msg).await.map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}).await?;
```

### Handler -- called once per message

```rust
use emergent_client::helpers::run_handler;
use emergent_client::EmergentMessage;
use serde_json::json;

run_handler(
    Some("my_handler"),
    &["timer.tick"],
    |msg, handler| async move {
        let output = EmergentMessage::new("timer.processed")
            .with_causation_from_message(msg.id())
            .with_payload(json!({"processed": true}));
        handler.publish(output).await.map_err(|e| e.to_string())
    }
).await?;
```

The closure takes the handler by value: a clone sharing the one IPC
connection the helper subscribed on. On 0.13.1 and earlier it was a borrow,
`&EmergentHandler`, and a closure that published through it did not compile
(Govcraft/emergent#41).

### Sink -- called once per message

```rust
use emergent_client::helpers::run_sink;

run_sink(
    Some("my_sink"),
    &["timer.tick"],
    |msg| async move {
        println!("Received: {:?}", msg.payload());
        Ok(())
    }
).await?;
```

The name argument is optional. When set to `None`, the helper reads from the
`EMERGENT_NAME` environment variable, falling back to a default.

## Recovering a connection

Choose a reconnecting runner to keep state in memory across brief socket
interruptions. Direct clients and the original helpers keep their existing
behavior. Each function below runs a separate primitive. The source counts
admitted sessions, the handler forwards each announcement and the sink
receives future audit events.

```rust
use emergent_client::{
    EmergentMessage, ReconnectPolicy, Result, run_reconnecting_handler, run_reconnecting_sink,
    run_reconnecting_source,
};

async fn sensor() -> Result<()> {
    let mut session = 0_u64;
    run_reconnecting_source(
        Some("sensor"),
        ReconnectPolicy::default(),
        |source, mut stop| {
            session += 1;
            let online = EmergentMessage::new("sensor.online").with_payload(session);
            async move {
                source.publish_ack(online).await?;
                let _ = stop.changed().await;
                Ok(())
            }
        },
    )
    .await
}

async fn transform() -> Result<()> {
    let policy = ReconnectPolicy {
        resubscribe: true,
        ..Default::default()
    };
    run_reconnecting_handler(
        Some("transform"),
        "sensor.online",
        policy,
        |msg, handler| async move {
            let event = EmergentMessage::new("audit.session").with_payload(msg.payload);
            handler.publish_ack(event).await
        },
    )
    .await
}

async fn audit() -> Result<()> {
    let policy = ReconnectPolicy {
        resubscribe: true,
        ..Default::default()
    };
    run_reconnecting_sink(Some("audit"), "audit.*", policy, |msg| async move {
        println!("{}", msg.payload);
        Ok(())
    })
    .await
}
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

Use `ReconnectPolicy::default()` and override fields as needed. Drop or cancel
the runner future to stop recovery. See the [retry limits and delivery guarantees](https://github.com/Govcraft/emergent/blob/main/docs/sdks/reconnect.md).

## Error Handling

All SDK operations return `emergent_client::Result<T>`, which uses
`ClientError` as the error type. Match on specific variants for precise
control:

```rust
use emergent_client::{EmergentSource, ClientError};

match EmergentSource::connect("my_source").await {
    Ok(source) => { /* connected */ }
    Err(ClientError::SocketNotFound(path)) => {
        eprintln!("Engine not running at: {path}");
    }
    Err(ClientError::Timeout) => {
        eprintln!("Connection timed out");
    }
    Err(ClientError::ConnectionFailed(reason)) => {
        eprintln!("Connection failed: {reason}");
    }
    Err(e) => {
        eprintln!("Unexpected error: {e}");
    }
}
```

### Error Variants

| Variant                    | Description                                                        |
| -------------------------- | ------------------------------------------------------------------ |
| `ConnectionFailed`         | Engine connection failed, or a request could not be sent           |
| `SocketNotFound`           | Engine socket does not exist at expected path                      |
| `Timeout`                  | Operation timed out                                                |
| `SubscriptionFailed`       | Subscription request rejected                                      |
| `InvalidSubscriptionTopic` | A topic that could never match, such as `system.*.error`           |
| `PublishFailed`            | The broker rejected an acknowledged publish                        |
| `DiscoveryFailed`          | Discovery request failed                                           |
| `SerializationError`       | Message serialization/deserialization error                        |
| `IoError`                  | Not returned by the SDK. `From<std::io::Error>` is for your own `?` |
| `IpcError`                 | Not returned by the SDK. `From<IpcError>` is for your own `?`       |
| `ProtocolError`            | Not returned by the SDK today                                      |
| `EngineError`              | Not returned by the SDK today                                      |

The last four are part of the public enum, so a `match` still has to cover
them. An engine-side failure reaches you as `SubscriptionFailed`,
`PublishFailed` or `DiscoveryFailed` with the engine's error text.

Helper functions use a separate `HelperError` type with variants for
connection, subscription, signal setup, and user-function errors.

## Message Shape

Every message flowing through Emergent follows the same envelope:

| Field            | Type                          | Description                            |
| ---------------- | ----------------------------- | -------------------------------------- |
| `id`             | `MessageId`                   | Unique TypeID (`msg_<uuidv7>`)         |
| `message_type`   | `MessageType`                 | Routing key (e.g., `"timer.tick"`)     |
| `source`         | `PrimitiveName`               | Name of the publishing primitive       |
| `correlation_id` | `Option<CorrelationId>`       | Links related messages                 |
| `causation_id`   | `Option<CausationId>`         | ID of the triggering message           |
| `timestamp_ms`   | `Timestamp`                   | Creation time (Unix ms)                |
| `payload`        | `serde_json::Value`           | User-defined data                      |
| `metadata`       | `Option<serde_json::Value>`   | Optional tracing/debug data            |

All identifier types (`MessageId`, `CorrelationId`, `CausationId`) use the
TypeID format and are available from `emergent_client::types`.

Use `msg.payload_as::<T>()` to deserialize the payload into any
`serde::DeserializeOwned` type.

## System Events

The Emergent engine broadcasts lifecycle events that your primitives can
subscribe to:

| Event Pattern              | Payload Type           | Fired When                    |
| -------------------------- | ---------------------- | ----------------------------- |
| `system.started.<name>`    | `SystemEventPayload`   | Primitive started             |
| `system.stopped.<name>`    | `SystemEventPayload`   | Primitive stopped             |
| `system.error.<name>`      | `SystemEventPayload`   | Primitive failed              |
| `system.error.<name>`      | `serde_json::Value`    | Strict declaration refusal    |
| `system.shutdown`          | `SystemShutdownPayload`| Engine shutting down          |

Check the payload's `kind` before decoding a failure. Engine 0.18 tags
declaration refusals as `rejection`. Earlier refusals omitted `kind`.

```rust
use emergent_client::types::SystemEventPayload;

if msg.message_type().as_str().starts_with("system.started.") {
    let event: SystemEventPayload = msg.payload_as()?;
    println!("{} ({}) started", event.name(), event.kind());
}

if msg.message_type().as_str().starts_with("system.error.")
    && matches!(msg.payload()["kind"].as_str(), Some("source" | "handler" | "sink"))
{
    let event: SystemEventPayload = msg.payload_as()?;
    if let Some(error) = event.error() {
        eprintln!("{} failed: {error}", event.name());
    }
}
```

## Requirements

- Rust 2024 edition (1.85+)
- Tokio async runtime
- A running Emergent engine with the `EMERGENT_SOCKET` environment variable set
- Unix platform (Linux or macOS) -- the SDK communicates over Unix domain sockets

## License

MIT OR Apache-2.0
