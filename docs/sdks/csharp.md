# Write an Emergent primitive in one C# file

Use a [.NET file-based app](https://learn.microsoft.com/en-us/dotnet/core/sdk/file-based-apps)
when a primitive needs a .NET library, state between events or a persistent
connection. The engine starts the program once. Your code handles events
while Emergent controls routing and supervision.

[Install the engine](../getting-started.md#1-install-the-engine), then
[run the three-file example](../../config/examples/csharp/README.md) using
[Govcraft.Emergent on NuGet](https://www.nuget.org/packages/Govcraft.Emergent).
The example also shows how to test a local build.

## Set up on Linux, macOS or WSL 2

Install the .NET 10 SDK or later. Check `dotnet --list-sdks`. A runtime by
itself cannot build a C# file. On Windows, install the
[Linux SDK](https://learn.microsoft.com/en-us/dotnet/core/install/linux)
inside the same WSL 2 distribution as Emergent. Run the Linux `dotnet`
command there. Keep the checkout in the Linux filesystem, for example
`~/code/emergent`, so the engine and primitive share a Unix socket and
Linux process tree. A Windows editor can work against that checkout.

## Generate a primitive

The released 0.18.0 engine can run C# apps. Its CLI predates the C#
templates. Build the CLI from this checkout to generate a file, or
[copy the example](../../config/examples/csharp/) to use the existing
engine. Run the following command from the directory where the engine
will start.

```sh
emergent scaffold -l csharp -t handler -n normalize_orders -S order.placed -p order.normalized
```

The command generates `normalize_orders/main.cs` and prints the TOML for
that file. The source and sink templates use `-t source` and `-t sink`.
The inline `#:package` directive selects the C# SDK version for this
template. The NuGet package can take patch releases independently of
the engine.

To use a local SDK build, pack the checkout as shown in the
[example instructions](../../config/examples/csharp/README.md#run-from-this-checkout). Run the
scaffold command in that example directory to inherit its local package
source, or point the build at your local feed. To test against a project
in the same checkout, you can also replace the package directive with
`#:project <relative-path-to-Govcraft.Emergent.csproj>`.

```sh
dotnet build normalize_orders/main.cs
```

Use the printed configuration in your topology. Rebuild whenever the
source changes. The engine launches `dotnet run --file normalize_orders/main.cs --no-build`
so restore and compilation stay outside the
[startup deadline](../configuration.md#engine-section). Pass `--file`
even if the directory contains another .NET project.

On Linux and WSL, build and run the file as the same user with the same
`XDG_DATA_HOME`. The .NET SDK keeps the compiled app in that user's data
directory. If a service runs under another account, publish a native
executable and [launch it directly](../../config/examples/csharp/README.md#share-the-executable).

## Choose how to handle a message

The examples below are separate files. All use the same package directive.
The engine supplies `EMERGENT_NAME`, `EMERGENT_SOCKET`, `EMERGENT_PUBLISHES`
and `EMERGENT_SUBSCRIBES`. Set a single `publishes` topic to let the SDK
choose it. When a primitive can publish more than one type, pass a topic
explicitly.

### Source

A source gets one callback per session. This one publishes a single order
and waits for the broker. For a continuous feed, honor the stop token when
waiting for the next input.

```csharp
#:package Govcraft.Emergent@0.18.1

using Govcraft.Emergent;
using System.Text.Json.Nodes;

await Source.RunAsync((source, stop) => source.PublishAsync(
    new JsonObject { ["Id"] = "A42", ["SubtotalCents"] = 10000 }, stop));
```

### Handler

For a typed transform, use the
[generated JSON contracts in calculate-tax.cs](../../config/examples/csharp/calculate-tax.cs).
They allow Native AOT to determine which fields to read and write. Use
`[JsonPropertyName("order_id")]` on a property when its C# spelling differs
from a field used by another language.

For arbitrary JSON or asynchronous work, take the full event. The handler
passed to the callback automatically carries its input's `correlation_id`
into new publications and uses the input's ID as their `causation_id`.
The example keeps the payload unchanged.

```csharp
#:package Govcraft.Emergent@0.18.1

using Govcraft.Emergent;

await Handler.RunAsync((message, handler, stop) =>
    handler.PublishAsync(message.Payload, stop));
```

For a short experiment that returns an anonymous object, opt into the
untrimmed JIT runtime. This overload uses the web defaults for JSON,
including camel-case output. File-based apps disable reflection-based
serialization by default. Use the generated-contract overload above
when publishing native binaries.

```csharp
#:property PublishAot=false
#:package Govcraft.Emergent@0.18.1

using Govcraft.Emergent;

await Handler.RunAsync<Order>(order => new
{
    order.Id,
    TaxCents = decimal.Round(order.SubtotalCents * 0.0825m, 0, MidpointRounding.AwayFromZero)
});

record Order(string Id, long SubtotalCents);
```

### Sink

A sink receives messages and cannot publish application events. The SDK
consumes the matching `system.shutdown` and ends the subscription. A
`system.shutdown.requested` event can still reach the callback.

```csharp
#:package Govcraft.Emergent@0.18.1

using Govcraft.Emergent;

await Sink.RunAsync((message, stop) =>
{
    Console.WriteLine(message.Payload.GetRawText());
    return Task.CompletedTask;
});
```

## Use a connection directly

```csharp
#:package Govcraft.Emergent@0.18.1

using Govcraft.Emergent;

await using var handler = await Handler.ConnectAsync();
var messages = await handler.SubscribeAsync(["order.placed", "order.updated"]);
await foreach (var message in messages)
{
    var result = EmergentMessage.Create("order.normalized", message.Payload).CausedBy(message);
    await handler.PublishAsync(result);
}
```

- Pass `ClientOptions` to `ConnectAsync` or `RunAsync` to override the environment.
  `RequestTimeout` defaults to 30 seconds and covers waiting for the writer,
  writing the entire frame and receiving a reply.
- `SubscribeAsync()` reads the configured topics. Pass exact names, a single
  trailing wildcard such as `order.*`, or `*`. A second call closes the
  previous reader. The engine keeps its existing topics until you call
  `UnsubscribeAsync`. A connection has one active subscription.
- `Subscription` is an `IAsyncEnumerable<EmergentMessage>`. Read it with one
  consumer. If its buffer fills, it drops incoming messages and increments
  `Dropped`. `BufferCapacity` defaults to 256. Engine-side drops are separate.
- `message.Payload` and optional `Metadata` are JSON elements. Use
  `message.PayloadAs(Contracts.Default.Order)` for generated contracts.
  `unwrap_stdout = true` parses a non-system event's `stdout` as JSON when
  possible, otherwise as text.
- `DiscoverAsync()` reports IPC actors and classes. Handlers and sinks also
  expose `GetTopologyAsync()` for configured primitives and
  `GetSubscriptionsAsync()` for their declared subscriptions.

### Delivery and refusals

`PublishAsync` waits for broker admission. A refusal raises
`BrokerException` with the engine's `ErrorCode`, such as `ACCESS_DENIED`.
Admission does not guarantee storage or delivery to a particular consumer.
Use `PublishAllAsync` or `PublishStreamAsync` to publish separate acknowledged
events from an enumerable or async enumerable.

`PublishUnconfirmedAsync(message)` returns after writing. Inspect
`PublishStats.Accepted`, `Rejected` and `Unanswered` for that session.
The window holds up to 1,024 unconfirmed sends. A missing reply counts as
unanswered after the shorter of the request timeout and ten seconds, or at
disconnect. No operation retries a message with an unknown outcome.

### Authenticate an agent

Call `AuthenticateAgentAsync(audience, token, signer)` on a direct connection
before subscribing or publishing. The signer receives the challenge transcript
and a cancellation token, and returns a `ValueTask<byte[]>` containing the
Ed25519 signature. Use a fresh proof per connection. Read
`message.VerifiedAgent` only on events received from a trusted engine.
See the [identity guide](../agent-identity.md) and
[working C# signer](../../sdks/csharp/integration/identity.cs).

### Recover a connection

Pass `new ClientOptions { Reconnect = new ReconnectPolicy { Resubscribe = true } }`
as the second argument to a source, handler or sink callback runner. By
default there are three retries across the whole run. Handlers and sinks
need `Resubscribe` to restore exact and wildcard topics after a disconnect.
State captured outside the callback survives reconnects. Events can be
missed while disconnected. A thrown callback error ends the run.
See [connection recovery](reconnect.md) for the retry rules.

## Publish one result in chunks

In a handler callback, start a stream and finish it explicitly.

```csharp
await using var output = await handler.OpenStreamAsync("report.output", message, stop);
await output.WriteAsync(message.Payload, stop);
await output.CompleteAsync(stop);
```

A stream carries a start, indexed chunks and an acknowledged end. Call
`InterruptAsync("cancelled")` to report incomplete output. Disposing an
unfinished stream attempts an interrupted end. In a separate consumer,
use `StreamSubscriber.ReadAsync(messages, TimeSpan.FromSeconds(30))` as
the subscription's only reader. It reports gaps before the observed frame,
timeouts per idle stream and interrupted ends on disconnect.
See [stream delivery](../streaming.md) for the wire format.

For consumer-paced delivery, use two direct handlers. The producer calls
`StreamOfferAsync(topic, items, pulls, timeout)` with an enumerable of
`JsonElement` values and a subscription to `stream.pull`. The consumer
iterates `StreamConsumeAsync(topic, messages, timeout)` with a subscription
to `stream.ready`, the item topic and `stream.end`. Each iteration requests
one item. Dedicate the subscriptions to the transfer because the helpers
consume unrelated events while waiting for a match. Declare every sent
topic in TOML.

## Test this checkout

From the repository root, run the following commands.

```sh
dotnet test sdks/csharp --configuration Release
cargo build --locked -p emergent-engine
python3 sdks/csharp/integration/check.py --aot
```

The integration check packs a private feed, runs the managed and native
examples, tests a strict refusal and stream, and builds and launches the
three CLI-generated apps. The optional `--agent-uri /path/to/agent-uri`
argument adds a live identity check with temporary credentials using
`agent-uri` 0.5.1.

To check a C# handler between a [Python](python.md) source and sink,
run the same test inside the Python SDK's environment.

```sh
uv run --frozen --project sdks/py --no-dev python sdks/csharp/integration/check.py --python
```

The [Rust](rust.md), [TypeScript](typescript.md) and [Go](go.md) SDKs use
the same event envelope. Agree on the payload field names across languages.
