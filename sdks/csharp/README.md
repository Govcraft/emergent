# Govcraft.Emergent

[Emergent](https://github.com/Govcraft/emergent) is a local workflow engine.
You describe which events each program sends and receives in one TOML file.
Emergent starts the programs, routes their events and records what happened
in SQLite.

This SDK lets you write a workflow step in a single C# file. For example,
a Python script can publish `order.placed`. The C# handler below calculates
the tax and publishes `order.tax-calculated`. A receipt service can listen
for the result without calling either program.

[Engine repository](https://github.com/Govcraft/emergent) ·
[Install the engine](https://github.com/Govcraft/emergent/blob/main/docs/getting-started.md#1-install-the-engine) ·
[Run the order example](https://github.com/Govcraft/emergent/tree/main/config/examples/csharp) ·
[C# SDK guide](https://github.com/Govcraft/emergent/blob/main/docs/sdks/csharp.md)

Install the engine separately from this NuGet package. Use the .NET 10 SDK
on Linux or macOS. On Windows, run the Linux SDK and the engine in the
same WSL 2 distribution.

## One file, one transformation

Save this as `calculate-tax.cs`. The input and output records share an order
ID. The handler takes its subscriptions and its single output from the
topology and carries the triggering message's trace into the result.

```csharp
#:package Govcraft.Emergent@0.18.1

using Govcraft.Emergent;
using System.Text.Json.Serialization;

await Handler.RunAsync(Contracts.Default.Order, Contracts.Default.Tax,
    order => new Tax(order.Id, decimal.Round(order.SubtotalCents * 0.0825m, 0,
        MidpointRounding.AwayFromZero)));

record Order(string Id, long SubtotalCents);
record Tax(string Id, decimal TaxCents);

[JsonSerializable(typeof(Order))]
[JsonSerializable(typeof(Tax))]
partial class Contracts : JsonSerializerContext;
```

Use `dotnet build calculate-tax.cs` once, then launch
`dotnet run --file calculate-tax.cs --no-build` from the topology. For a
self-contained native executable, run `dotnet publish calculate-tax.cs -c Release`
on the target platform. The generated JSON contracts work with Native AOT.

## Use a local build

To test local changes, start at the root of an Emergent checkout.
The example's NuGet.Config maps `Govcraft.Emergent` to a local package
feed. Build the files from that example directory. The released 0.18.0
engine can also run them.

```sh
cargo build --locked -p emergent-engine
dotnet pack sdks/csharp/Govcraft.Emergent -c Release -o sdks/csharp/artifacts/nuget
\cd config/examples/csharp
dotnet build orders.cs
dotnet build calculate-tax.cs
dotnet build receipt.cs
../../../target/debug/emergent --config emergent.toml --log-stdout
```

Expect `{"Id":"A42","TaxCents":825}`. Press Ctrl+C to stop the engine.
The source sends one event. The handler and sink remain available for later
orders until shutdown.

## Choose an API

- `Source.RunAsync((source, stop) => ...)` runs one producer per session.
- `Handler.RunAsync((message, handler, stop) => ...)` handles one event per
  callback. Each publication inherits its parent's trace. For typed input
  and output use the generated contracts above.
- `Sink.RunAsync((message, stop) => ...)` reads events without publishing.
- `await using var handler = await Handler.ConnectAsync();` gives you the
  socket directly. Read `await handler.SubscribeAsync()` with `await foreach`.
  Direct publishes can attach their input with `CausedBy(message)`.

Run helpers handle SIGTERM, SIGINT and the engine's role-specific shutdown.
A single declared output allows `PublishAsync(payload, stop)`. When several
outputs are declared, use `PublishAsync(topic, payload, stop)`. Both wait
for broker admission. A refusal throws `BrokerException` with an `ErrorCode`.
For write-only completion, use `PublishUnconfirmedAsync` and check
`PublishStats`. Broker admission cannot guarantee downstream processing.

For a burst of separate results use `PublishAllAsync` or `PublishStreamAsync`.
For one indexed result, use `OpenStreamAsync`, `WriteAsync` and `CompleteAsync`
with `StreamSubscriber.ReadAsync` on the receiving side.

## Authenticate an agent

On a direct connection call `await client.AuthenticateAgentAsync(audience,
token, signer)` before the first subscription or publication. Sign the supplied
bytes using your Ed25519 provider. The SDK accepts an asynchronous signer and
never requires the private key. Repeat on each fresh connection. Read
`message.VerifiedAgent` on messages from a trusted engine.

## Recovering a connection

Direct clients always represent one session. Enable retries in `RunAsync` by
passing a second argument, for example
`new ClientOptions { Reconnect = new ReconnectPolicy { Resubscribe = true } }`.
A producer receives a fresh client and stop token after reconnection.
Handlers and sinks must opt into resubscription. The default budget is three
retries over the whole run. Keep state outside the callback. No publish is
automatically retried and events during a gap can be missed.
