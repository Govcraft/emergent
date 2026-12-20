using System.Text.Json;
using System.Text.Json.Nodes;

namespace Govcraft.Emergent.Tests;

public sealed class ConnectionTests
{
    [Fact]
    public async Task ConcurrentPublishesAssociateOutOfOrderRepliesWithTheRightCall()
    {
        using var engine = new EngineListener();
        await using var client = await Source.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        var first = client.PublishAsync(new JsonObject { ["index"] = 1 });
        var request = await peer.ReceiveAsync();
        var second = client.PublishAsync(EmergentMessage.Create("other.event", new JsonObject()) with { Source = "forged" });
        var other = await peer.ReceiveAsync();
        Assert.Equal("message_broker", request.Text("target"));
        Assert.Equal("EmergentMessage", request.Text("message_type"));
        Assert.True(request.Field("expects_reply").GetBoolean());
        Assert.Equal("output.ready", request.Field("payload").Field("inner").Text("message_type"));
        Assert.Equal("test", other.Field("payload").Field("inner").Text("source"));
        await peer.RejectAsync(other);
        await peer.ReplyAsync(request);
        var refusal = await Assert.ThrowsAsync<BrokerException>(() => second);
        Assert.Equal("ACCESS_DENIED", refusal.ErrorCode);
        Assert.Equal("forbidden", refusal.Message);
        await first;
        Assert.Equal(default, client.PublishStats);
    }

    [Fact]
    public async Task ExactAndPatternSubscriptionsInstallBeforeFirstReplyAndHandleShutdownByRole()
    {
        using var engine = new EngineListener();
        await using var sink = await Sink.ConnectAsync(engine.Options with { UnwrapStdout = true });
        using var peer = await engine.AcceptAsync();
        var subscribe = sink.SubscribeAsync(["input.ready", "input.*", "*"]);
        var exact = await peer.ReceiveAsync(FrameType.Subscribe);
        Assert.Equal(["input.ready", "system.shutdown"], exact.Field("message_types").Strings());
        await peer.PushAsync("input.ready", new JsonObject { ["stdout"] = "42" });
        await peer.ReplyAsync(exact);
        var patterns = await peer.ReceiveAsync(FrameType.SubscribePatterns);
        Assert.Equal(["input.*", "*"], patterns.Field("patterns").Strings());
        await peer.ReplyAsync(patterns);
        var subscription = await subscribe;

        await peer.SendAsync(FrameType.Push, new JsonObject { ["message_type"] = "SystemEvent", ["payload"] = new JsonObject() });
        await peer.SendAsync(FrameType.Push, new JsonObject { ["message_type"] = "invalid.event", ["payload"] = new JsonObject() });
        await peer.ShutdownAsync("handler");
        await peer.PushAsync("system.shutdown.requested", new JsonObject { ["stdout"] = "42" });
        await peer.ShutdownAsync("sink");
        var messages = await subscription.ToListAsync(engine.Deadline);
        Assert.Equal(2, messages.Count);
        Assert.Equal(42, messages[0].Payload.GetInt32());
        Assert.Equal("42", messages[1].Payload.Text("stdout"));
    }

    [Fact]
    public async Task ASecondSubscriptionCompletesTheFirstAndUnsubscribeKeepsShutdown()
    {
        using var engine = new EngineListener();
        await using var handler = await Handler.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        var first = handler.SubscribeAsync();
        await peer.ConfirmAsync(FrameType.Subscribe);
        var previous = await first;
        var second = handler.SubscribeAsync(["busy.*"]);
        await peer.ConfirmAsync(FrameType.SubscribePatterns);
        await peer.ConfirmAsync(FrameType.Subscribe);
        await second;
        Assert.Empty(await previous.ToListAsync(engine.Deadline));

        var unsubscribe = handler.UnsubscribeAsync(["input.ready", "system.shutdown", "busy.*"]);
        var exact = await peer.ReceiveAsync(FrameType.Unsubscribe);
        Assert.Equal(["input.ready"], exact.Field("message_types").Strings());
        await peer.ReplyAsync(exact);
        var patterns = await peer.ReceiveAsync(FrameType.UnsubscribePatterns);
        Assert.Equal(["busy.*"], patterns.Field("patterns").Strings());
        await peer.ReplyAsync(patterns);
        await unsubscribe;
    }

    [Fact]
    public async Task APatternOnlySubscriberRegistersItsInputBeforeAnnouncingShutdownReadiness()
    {
        using var engine = new EngineListener();
        await using var sink = await Sink.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        var subscribing = sink.SubscribeAsync(["order.*"]);
        var patterns = await peer.ReceiveAsync(FrameType.SubscribePatterns);
        Assert.Equal(["order.*"], patterns.Field("patterns").Strings());
        await peer.PushAsync("order.placed");
        await peer.ReplyAsync(patterns);
        var exact = await peer.ReceiveAsync(FrameType.Subscribe);
        Assert.Equal(["system.shutdown"], exact.Field("message_types").Strings());
        await peer.ReplyAsync(exact);
        await peer.ShutdownAsync("sink");
        var subscription = await subscribing;
        Assert.Equal("order.placed", Assert.Single(await subscription.ToListAsync(engine.Deadline)).MessageType);
    }

    [Fact]
    public async Task AFullQueueStillAllowsRepliesAndShutdown()
    {
        using var engine = new EngineListener();
        await using var client = await Handler.ConnectAsync(engine.Options with { BufferCapacity = 1 });
        using var peer = await engine.AcceptAsync();
        var subscribe = client.SubscribeAsync();
        await peer.ConfirmAsync(FrameType.Subscribe);
        var queue = await subscribe;
        await peer.PushAsync("input.ready", 1);
        await peer.PushAsync("input.ready", 2);

        var discover = client.DiscoverAsync();
        await peer.ReplyAsync(await peer.ReceiveAsync(FrameType.Discover), JsonNode.Parse("""
            {"actors":[{"name":"message_broker"},null],"message_types":["EmergentMessage"]}
            """)!.AsObject());
        Assert.Equal(["message_broker"], (await discover).Actors);
        Assert.Equal(1, queue.Dropped);
        await peer.ShutdownAsync("HANDLER");
        Assert.Equal(1, Assert.Single(await queue.ToListAsync(engine.Deadline)).Payload.GetInt32());
    }

    [Fact]
    public async Task CancellingOneRequestDoesNotCorruptTheNext()
    {
        using var engine = new EngineListener();
        await using var client = await Source.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        using var stop = new CancellationTokenSource();
        var discover = client.DiscoverAsync(stop.Token);
        var abandoned = await peer.ReceiveAsync(FrameType.Discover);
        stop.Cancel();
        var cancelled = await Assert.ThrowsAnyAsync<OperationCanceledException>(() => discover);
        Assert.Equal(stop.Token, cancelled.CancellationToken);

        var active = client.PublishAsync(new JsonObject());
        await peer.RejectAsync(abandoned);
        await peer.ConfirmAsync(FrameType.Request);
        await active;
    }

    [Fact]
    public async Task DeadlineBoundsTheReplyWait()
    {
        using var engine = new EngineListener();
        await using var client = await Source.ConnectAsync(engine.Options with { RequestTimeout = TimeSpan.FromMilliseconds(180) });
        using var peer = await engine.AcceptAsync();
        var operation = client.PublishAsync(new JsonObject());
        await peer.ReceiveAsync();
        await Assert.ThrowsAsync<TimeoutException>(() => operation);
    }

    [Fact]
    public async Task AStalledPartialWriteTimesOutAndClosesTheSocket()
    {
        using var engine = new EngineListener();
        await using var client = await Source.ConnectAsync(engine.Options with { RequestTimeout = TimeSpan.FromSeconds(1) });
        using var peer = await engine.AcceptAsync();
        // Leave the frame larger than the socket buffer and never drain it.
        var write = client.PublishAsync(new JsonObject { ["data"] = new string('x', 4 * 1024 * 1024) });
        await peer.ReadOneByteAsync();

        using var cancel = new CancellationTokenSource();
        var queued = client.PublishAsync(new JsonObject(), cancel.Token);
        cancel.Cancel();
        var cancellation = await Assert.ThrowsAnyAsync<OperationCanceledException>(() => queued);
        Assert.Equal(cancel.Token, cancellation.CancellationToken);
        Assert.False(client.Disconnected.IsCancellationRequested);

        await Assert.ThrowsAsync<TimeoutException>(() => write.WaitAsync(engine.Deadline));
        Assert.True(client.Disconnected.IsCancellationRequested);
        await Assert.ThrowsAsync<IOException>(() => client.PublishAsync(new JsonObject()));
    }

    [Fact]
    public async Task EofWakesPendingRepliesAndQueriesAndStopsNewWrites()
    {
        using var engine = new EngineListener();
        await using var client = await Handler.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        var discover = client.DiscoverAsync();
        await peer.ReceiveAsync(FrameType.Discover);
        var topology = client.GetTopologyAsync();
        await peer.ConfirmAsync(FrameType.Subscribe);
        await peer.ConfirmAsync(FrameType.Request);
        peer.Dispose();
        await Assert.ThrowsAsync<IOException>(() => discover);
        await Assert.ThrowsAsync<IOException>(() => topology);
        await Assert.ThrowsAsync<IOException>(() => client.PublishAsync(new JsonObject()));
        await client.DisposeAsync();
    }

    [Fact]
    public async Task QueryMatchesTopicAndCorrelationWithoutReplacingUserSubscription()
    {
        using var engine = new EngineListener();
        await using var sink = await Sink.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        var subscribe = sink.SubscribeAsync();
        await peer.ConfirmAsync(FrameType.Subscribe);
        var queue = await subscribe;
        var topology = sink.GetTopologyAsync();
        await peer.ConfirmAsync(FrameType.Subscribe);
        var request = await peer.ReceiveAsync();
        string? id = request.Field("payload").Field("inner").Text("correlation_id");
        Assert.NotNull(id);
        var result = EmergentMessage.Create("system.response.topology", JsonNode.Parse("""
            {"primitives":[{"name":"test","state":"running","kind":"sink","pid":123,"subscribes":["input.ready"]}]}
            """)) with { CorrelationId = id };
        await peer.PushAsync(result with { CorrelationId = "different", Payload = JsonElement.Parse("{}") });
        await peer.PushAsync(result with { MessageType = "system.response.subscriptions" });
        await peer.PushAsync("input.ready");
        await peer.PushAsync(result);
        await peer.ReplyAsync(request);
        var primitive = Assert.Single(await topology);
        Assert.Equal(123u, primitive.Pid);
        Assert.Equal(["input.ready"], primitive.Subscribes);
        await peer.ShutdownAsync("sink");
        Assert.Equal("input.ready", Assert.Single(await queue.ToListAsync(engine.Deadline)).MessageType);
    }

    [Fact]
    public async Task UnconfirmedPublishesCountRepliesAndUnansweredWritesExactlyOnce()
    {
        using var engine = new EngineListener();
        await using var client = await Source.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        for (int i = 0; i < 3; ++i)
            await client.PublishUnconfirmedAsync(EmergentMessage.Create("output.ready", new JsonObject()));
        var accepted = await peer.ReceiveAsync();
        Assert.False(accepted.Field("expects_reply").GetBoolean());
        await peer.ReplyAsync(accepted);
        await peer.RejectAsync(accepted);
        await peer.RejectAsync(await peer.ReceiveAsync());
        await peer.ReceiveAsync();
        peer.Dispose();
        await WaitUntilAsync(() => client.Disconnected.IsCancellationRequested, engine.Deadline);
        Assert.Equal(new PublishStats(1, 1, 1), client.PublishStats);
    }

    [Fact]
    public async Task AFullPublishWindowReleasesOnReplyAndFailsBlockedWritersOnShutdown()
    {
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        var window = new PublishWindow(TimeSpan.FromSeconds(10));
        for (int i = 0; i < 1024; i++)
            await window.ReserveAsync($"id{i}", "a", timeout.Token);
        var pending = window.ReserveAsync("pending", "a", timeout.Token);
        Assert.False(pending.IsCompleted);
        window.Reply("id0", true, null);
        window.Written("id0"); // The reply arrived before the sender resumed.
        await pending;
        window.Written("pending");
        var blocked = window.ReserveAsync("blocked", "a", timeout.Token);
        Assert.False(blocked.IsCompleted);
        window.Stop();
        await Assert.ThrowsAsync<IOException>(() => blocked);
        window.Written("id1"); // The sender resumed just after shutdown.
        window.Cancel("id2");
        window.Reply("id1", true, null);
        Assert.Equal(new PublishStats(1, 0, 2), window.Snapshot);
    }

    [Fact]
    public async Task LateRepliesCannotDoubleCountExpiredPublications()
    {
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        var window = new PublishWindow(TimeSpan.FromMilliseconds(20));
        await window.ReserveAsync("a", "output", timeout.Token);
        window.Written("a");
        await WaitUntilAsync(() => window.Snapshot.Unanswered == 1, timeout.Token);
        window.Reply("a", true, null);
        window.Stop();
        Assert.Equal(new PublishStats(0, 0, 1), window.Snapshot);
    }

    private static async Task WaitUntilAsync(Func<bool> condition, CancellationToken token)
    {
        while (!condition())
            await Task.Delay(10, token);
    }
}
