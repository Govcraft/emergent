using System.Text.Json.Nodes;

namespace Govcraft.Emergent.Tests;

public sealed class RunnerTests
{
    private static readonly ReconnectPolicy Policy = new()
    {
        InitialBackoff = TimeSpan.FromMilliseconds(1),
        Resubscribe = true
    };

    [Fact]
    public async Task HandlerReattachesExactAndWildcardTopicsAndInheritsTrace()
    {
        using var engine = new EngineListener();
        var options = engine.Options with { Reconnect = Policy, Subscriptions = ["input.ready", "input.*"] };
        var run = Handler.RunAsync((message, handler, stop) => handler.PublishAsync(message.Payload, stop),
            options, engine.Deadline);
        for (int i = 0; i < 2; i++)
        {
            using var peer = await engine.AcceptWhileRunningAsync(run);
            var exact = await peer.ReceiveAsync(FrameType.Subscribe);
            Assert.Equal(["input.ready", "system.shutdown"], exact.Field("message_types").Strings());
            await peer.ReplyAsync(exact);
            var patterns = await peer.ReceiveAsync(FrameType.SubscribePatterns);
            Assert.Equal(["input.*"], patterns.Field("patterns").Strings());
            await peer.ReplyAsync(patterns);
            var parent = EmergentMessage.Create("input.ready", new JsonObject { ["index"] = i }) with
            {
                CorrelationId = EmergentMessage.NewCorrelationId()
            };
            await peer.PushAsync(parent);
            var publish = await peer.ReceiveAsync();
            var message = publish.Field("payload").Field("inner");
            Assert.Equal(parent.Id, message.Text("causation_id"));
            Assert.Equal(parent.CorrelationId, message.Text("correlation_id"));
            Assert.Equal(i, message.Field("payload").Field("index").GetInt32());
            await peer.ReplyAsync(publish);
            if (i == 1)
                await peer.ShutdownAsync("handler");
        }
        await run.WaitAsync(engine.Deadline);
    }

    [Fact]
    public async Task ASourceStartsOnlyAfterAdmissionAndReentersAfterDisconnect()
    {
        using var engine = new EngineListener();
        int calls = 0;
        var run = Source.RunAsync(async (source, stop) =>
        {
            await source.PublishAsync(new JsonObject { ["index"] = ++calls }, stop);
            if (calls == 1)
                await Task.Delay(Timeout.InfiniteTimeSpan, stop);
        }, engine.Options with { Reconnect = Policy }, engine.Deadline);

        using (var peer = await engine.AcceptAsync())
        {
            await peer.RefuseCapacityAsync();
        }
        for (int i = 1; i <= 2; i++)
        {
            using var peer = await engine.AcceptWhileRunningAsync(run);
            var discover = await peer.ReceiveAsync(FrameType.Discover);
            Assert.Equal(i - 1, calls);
            await peer.ReplyAsync(discover);
            var publish = await peer.ReceiveAsync();
            Assert.Equal(i, publish.Field("payload").Field("inner").Field("payload").Field("index").GetInt32());
            await peer.ReplyAsync(publish);
            if (i == 2)
                await run.WaitAsync(engine.Deadline);
        }
        Assert.Equal(2, calls);
    }

    [Fact]
    public async Task SuccessfulAdmissionsNeverResetTheRetryBudget()
    {
        using var engine = new EngineListener();
        var run = Sink.RunAsync((_, _) => Task.CompletedTask, engine.Options with
        {
            Reconnect = Policy with { MaxRetries = 1 }
        }, engine.Deadline);
        for (int i = 0; i < 2; ++i)
        {
            using var peer = await engine.AcceptWhileRunningAsync(run);
            await peer.ConfirmAsync(FrameType.Subscribe);
        }
        var error = await Assert.ThrowsAsync<IOException>(() => run.WaitAsync(engine.Deadline));
        Assert.Contains("exhausted", error.Message);
    }

    [Fact]
    public async Task ApplicationAndSubscriptionErrorsAreTerminal()
    {
        using var engine = new EngineListener();
        var options = engine.Options with { Reconnect = Policy };
        var run = Sink.RunAsync((_, _) => throw new InvalidOperationException("application"), options, engine.Deadline);
        using var peer = await engine.AcceptAsync();
        await peer.ConfirmAsync(FrameType.Subscribe);
        await peer.PushAsync("input.ready");
        var failure = await Assert.ThrowsAsync<InvalidOperationException>(() => run);
        Assert.Equal("application", failure.Message);

        var denied = Sink.RunAsync((_, _) => Task.CompletedTask, options, engine.Deadline);
        using var second = await engine.AcceptAsync();
        await second.RejectAsync(await second.ReceiveAsync(FrameType.Subscribe));
        await Assert.ThrowsAsync<BrokerException>(() => denied);
    }

    [Fact]
    public async Task AnUnansweredAdmissionTimesOutWithoutStartingTheCallback()
    {
        using var engine = new EngineListener();
        var options = engine.Options with { Reconnect = Policy with { AttemptTimeout = TimeSpan.FromMilliseconds(300) } };
        var run = Source.RunAsync((_, _) => throw new InvalidOperationException("unexpected callback"), options, engine.Deadline);
        using var peer = await engine.AcceptWhileRunningAsync(run);
        await peer.ReceiveAsync(FrameType.Discover);
        await Assert.ThrowsAsync<TimeoutException>(() => run.WaitAsync(engine.Deadline));
    }

    [Fact]
    public async Task CancellingAnIdleSubscriberEndsTheRun()
    {
        using var engine = new EngineListener();
        using var stop = CancellationTokenSource.CreateLinkedTokenSource(engine.Deadline);
        var run = Sink.RunAsync((_, _) => Task.CompletedTask, engine.Options, stop.Token);
        using var peer = await engine.AcceptWhileRunningAsync(run);
        await peer.ConfirmAsync(FrameType.Subscribe);
        stop.Cancel();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => run.WaitAsync(engine.Deadline));
    }

    [Fact]
    public async Task CancellationInterruptsBackoff()
    {
        using var engine = new EngineListener();
        using var stop = CancellationTokenSource.CreateLinkedTokenSource(engine.Deadline);
        var options = engine.Options with { Reconnect = Policy with { InitialBackoff = TimeSpan.FromSeconds(2) } };
        var run = Sink.RunAsync((_, _) => Task.CompletedTask, options, stop.Token);
        using var peer = await engine.AcceptAsync();
        await peer.ReceiveAsync(FrameType.Subscribe);
        await peer.RefuseCapacityAsync();
        await Task.Delay(50, engine.Deadline);
        stop.Cancel();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => run.WaitAsync(TimeSpan.FromSeconds(1)));
    }
}
