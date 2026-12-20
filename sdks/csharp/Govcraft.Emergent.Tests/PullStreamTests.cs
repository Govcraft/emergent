using System.Text.Json;
using System.Text.Json.Nodes;

namespace Govcraft.Emergent.Tests;

public sealed class PullStreamTests
{
    [Fact]
    public async Task ConsumerAndProducerPaceEachOtherOverThePublicProtocol()
    {
        using var engine = new EngineListener();
        await using var producer = await Handler.ConnectAsync(engine.Options);
        using var offerPeer = await engine.AcceptAsync();
        await using var consumer = await Handler.ConnectAsync(engine.Options with { Name = "worker" });
        using var pullPeer = await engine.AcceptAsync();

        var pulls = producer.SubscribeAsync(["stream.pull"]);
        var items = consumer.SubscribeAsync(["stream.ready", "items.next", "stream.end"]);
        await offerPeer.ConfirmAsync(FrameType.Subscribe);
        await pullPeer.ConfirmAsync(FrameType.Subscribe);

        var timeout = TimeSpan.FromSeconds(3);
        var offered = producer.StreamOfferAsync("items.next", [JsonElement.Parse("42")], await pulls, timeout);
        var ready = await ForwardAsync(offerPeer, pullPeer, "stream.ready");
        var id = ready.Payload.Text("stream_id");
        Assert.NotNull(id);
        await offerPeer.PushAsync("stream.pull", new JsonObject { ["stream_id"] = "foreign" });

        await using var reader = consumer.StreamConsumeAsync("items.next", await items, timeout).GetAsyncEnumerator(engine.Deadline);
        var next = reader.MoveNextAsync().AsTask();
        var pull = await ForwardAsync(pullPeer, offerPeer, "stream.pull");
        Assert.Equal(id, pull.Payload.Text("stream_id"));
        var forwarded = await ForwardAsync(offerPeer, pullPeer, "items.next");
        Assert.True(await next);
        Assert.Equal(42, reader.Current.Payload.GetInt32());
        Assert.Equal(id, forwarded.Metadata?.Text("stream_id"));

        var end = reader.MoveNextAsync().AsTask();
        await ForwardAsync(pullPeer, offerPeer, "stream.pull");
        await ForwardAsync(offerPeer, pullPeer, "stream.end");
        Assert.False(await end);
        Assert.Equal(1, await offered);
    }

    private static async Task<EmergentMessage> ForwardAsync(EnginePeer sender, EnginePeer recipient, string topic)
    {
        var request = await sender.ReceiveAsync();
        var message = Assert.IsType<EmergentMessage>(EmergentMessage.FromWire(request.Field("payload").Field("inner")));
        Assert.Equal(topic, message.MessageType);
        await recipient.PushAsync(message);
        await sender.ReplyAsync(request);
        return message;
    }

    [Fact]
    public async Task ClosedAndSilentSubscriptionsFailDistinctly()
    {
        using var engine = new EngineListener();
        await using var client = await Handler.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        var subscription = new Subscription(1);
        var stream = client.StreamConsumeAsync("items.next", subscription, TimeSpan.FromMilliseconds(100));
        await Assert.ThrowsAsync<TimeoutException>(() => stream.ToListAsync(engine.Deadline).AsTask());
        subscription.Complete();
        await Assert.ThrowsAsync<EndOfStreamException>(() => stream.ToListAsync(engine.Deadline).AsTask());
    }
}
