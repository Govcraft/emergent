# Run three C# files with Emergent

A source emits a sample order for 10,000 cents. A handler calculates tax at
a fixed example rate of 8.25%. A sink prints the result. The engine enforces
the declared topics and records the order and its result in the same trace.

```text
orders.cs → order.placed → calculate-tax.cs → order.tax-calculated → receipt.cs
```

Each app runs in its own process. The source exits after its one order. The
handler and sink stay connected until the engine shuts down. This example
uses one input per result, with no feedback loop, fan-out or join.

## Run with the published package

[Install Emergent](../../../docs/getting-started.md#1-install-the-engine)
and the .NET 10 SDK. On Windows, install both inside the same WSL 2
distribution. Check `emergent --version` and `dotnet --list-sdks`.
The 0.18.0 engine can run this example.

Download the three C# files and the workflow definition into a fresh
directory. You can inspect each file before running it.

```sh
example=https://raw.githubusercontent.com/Govcraft/emergent/sdks/csharp/v0.18.1/config/examples/csharp
\cd "$(mktemp -d)"
for file in orders.cs calculate-tax.cs receipt.cs emergent.toml; do
  curl -fsSLO "$example/$file"
done
```

Build each file once. The `#:package` line tells .NET to restore
[Govcraft.Emergent](https://www.nuget.org/packages/Govcraft.Emergent)
from NuGet. Start the engine from that same directory.

```sh
dotnet build orders.cs
dotnet build calculate-tax.cs
dotnet build receipt.cs
emergent --config emergent.toml --log-stdout
```

Look for this result, then press Ctrl+C.

```json
{"Id":"A42","TaxCents":825}
```

## Run from this checkout

To test changes to the engine or SDK, install Rust stable alongside .NET.
From the repository root, build the engine and pack the SDK.

```sh
cargo build --locked -p emergent-engine
dotnet pack sdks/csharp/Govcraft.Emergent -c Release -o sdks/csharp/artifacts/nuget
\cd config/examples/csharp
dotnet build orders.cs
dotnet build calculate-tax.cs
dotnet build receipt.cs
../../../target/debug/emergent --config emergent.toml --log-stdout
```

[NuGet.Config](NuGet.Config) directs `Govcraft.Emergent` to the package you
just built. NuGet fetches other dependencies from nuget.org. If you repack
the same SDK version, use a fresh `NUGET_PACKAGES` directory for the three
builds and the engine run. NuGet otherwise reuses its cached package.

## Edit and rerun

Rebuild a file after editing it because the topology uses `--no-build`.
On Linux and WSL, keep the same user and `XDG_DATA_HOME` for the build and
the engine run. If `--no-build` reports a missing executable under
`dotnet/runfile`, rebuild the file in the engine's environment.

To see the handler process multiple events, publish more orders from the
source. The engine starts the handler once for the whole run.

## Share the executable

To publish the handler for the current Linux or macOS target, install the
[Native AOT prerequisites](https://learn.microsoft.com/en-us/dotnet/core/deploying/native-aot/)
and run this from the example directory.

```sh
dotnet publish calculate-tax.cs -c Release -o artifacts/tax
```

Set the handler's `path` to `"./artifacts/tax/calculate-tax"` and remove
its `args`. Its subscriptions and published topic stay unchanged. The
recipient needs a compatible OS, architecture and native libraries. They
can run that handler without installing .NET.

The [C# SDK guide](../../../docs/sdks/csharp.md) covers typed messages, the
scaffold command, tracing, streaming and connection recovery.
