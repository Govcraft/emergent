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
