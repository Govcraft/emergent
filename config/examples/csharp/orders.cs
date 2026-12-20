#:package Govcraft.Emergent@0.18.0

using Govcraft.Emergent;
using System.Text.Json.Nodes;

await Source.RunAsync(async (source, stop) =>
{
    var order = EmergentMessage.Create("order.placed", new JsonObject
    {
        ["Id"] = "A42",
        ["SubtotalCents"] = 10000
    }) with { CorrelationId = EmergentMessage.NewCorrelationId() };
    await source.PublishAsync(order, stop);
});
