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

## Run from this checkout

Use the .NET 10 SDK or later and Rust stable. On Windows, run these commands
in a WSL 2 Linux distribution with both toolchains installed there. Check
`dotnet --list-sdks` for a 10.x or later entry.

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

Look for this line, then press Ctrl+C.

```json
{"Id":"A42","TaxCents":825}
```

[NuGet.Config](NuGet.Config) directs `Govcraft.Emergent` to the package you
just built. NuGet fetches other dependencies from nuget.org. Rebuild a file
after editing it because the topology uses `--no-build`. If you repack the
same SDK version, use a fresh `NUGET_PACKAGES` directory for the three builds
and the engine run. NuGet otherwise reuses its cached package.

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
