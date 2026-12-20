#:property PublishAot=false
#:package Govcraft.Emergent@0.18.0

using Govcraft.Emergent;

await Handler.RunAsync<Order>(order => new
{
    order.Id,
    TaxCents = decimal.Round(order.SubtotalCents * 0.0825m, 0, MidpointRounding.AwayFromZero)
});

record Order(string Id, long SubtotalCents);
