#:package Govcraft.Emergent@0.18.0

using Govcraft.Emergent;
using System.Text.Json.Nodes;

await using var handler = await Handler.ConnectAsync();
var subscription = await handler.SubscribeAsync();
var actors = await handler.DiscoverAsync();
var topology = await handler.GetTopologyAsync();
var topics = await handler.GetSubscriptionsAsync();
if (!actors.Actors.Contains("message_broker") || !topology.Any(p => p.Name == handler.Name)
    || !topics.Contains("order.placed"))
    throw new InvalidOperationException("Unexpected discovery or topology response.");

await foreach (var order in subscription)
{
    try
    {
        await handler.PublishAsync(EmergentMessage.Create("undeclared.action", order.Payload).CausedBy(order));
        throw new InvalidOperationException("An undeclared publish succeeded.");
    }
    catch (BrokerException refusal) when (refusal.ErrorCode == "ACCESS_DENIED")
    {
        Console.WriteLine("Strict publish refused");
    }

    await using var stream = await handler.OpenStreamAsync("order.tax-calculated", order);
    await stream.WriteAsync(new JsonObject { ["chunk"] = 123 });
    await stream.CompleteAsync();
}
