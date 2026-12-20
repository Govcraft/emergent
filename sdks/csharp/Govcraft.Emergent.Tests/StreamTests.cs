using System.Text.Json;
using System.Text.Json.Nodes;

namespace Govcraft.Emergent.Tests;

public sealed class StreamTests
{
    [Fact]
    public void MatchesSharedCrossLanguageStreamCases()
    {
        var cases = JsonElement.Parse(File.ReadAllText(Path.Combine(AppContext.BaseDirectory, "stream_cases.json")));
        Assert.NotEmpty(cases.EnumerateArray());
        foreach (var test in cases.EnumerateArray())
        {
            var tracker = new StreamTracker(TimeSpan.FromMilliseconds(100));
            foreach (var step in test.Field("steps").EnumerateArray())
            {
                var now = TimeSpan.FromMilliseconds(step.Field("at").GetInt32());
                var events = tracker.Expire(now).ToList();
                if (step.Text("stream") != "tick")
                {
                    var metadata = new JsonObject
                    {
                        ["index"] = step.Field("index").GetInt64(),
                        ["stream_id"] = step.Text("id"),
                        ["stream"] = step.Text("stream")
                    };
                    if (step.Text("error") is { } error)
                        metadata["error"] = error;
                    var frame = EmergentMessage.Create("run.output", new JsonObject()) with
                    {
                        Source = step.Field("foreign").ValueKind == JsonValueKind.True ? "foreign" : "source",
                        CorrelationId = "cor_example",
                        Metadata = JsonSerializer.SerializeToElement(metadata)
                    };
                    events.AddRange(tracker.Receive(frame, now));
                }
                Assert.Equal(step.Field("expect").Strings(), events.Select(e => e.Kind.ToString().ToLowerInvariant()));
                if (step.TryGetProperty("expected", out var expected))
                    Assert.Equal(expected.GetInt64(), events[0].Expected);
                if (events.Count > 0 && step.Text("error") != null)
                    Assert.Equal(step.Text("error"), events[^1].Error);
            }
        }
    }

    [Fact]
    public async Task StreamEndsAreAcknowledgedIdempotentAndShareTheParentTrace()
    {
        using var engine = new EngineListener();
        await using var client = await Handler.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        var parent = EmergentMessage.Create("input.ready", new JsonObject()) with { CorrelationId = EmergentMessage.NewCorrelationId() };
        await using var stream = await client.OpenStreamAsync("output.ready", parent);
        await stream.WriteAsync(new JsonObject { ["progress"] = 1 });
        var end = stream.CompleteAsync();
        var phases = new[] { "start", "chunk", "end" };
        for (int i = 0; i < phases.Length; ++i)
        {
            var envelope = await peer.ReceiveAsync();
            var message = envelope.Field("payload").Field("inner");
            Assert.Equal(i == 2, envelope.Field("expects_reply").GetBoolean());
            Assert.Equal(parent.Id, message.Text("causation_id"));
            Assert.Equal(parent.CorrelationId, message.Text("correlation_id"));
            Assert.Equal(stream.StreamId, message.Field("metadata").Text("stream_id"));
            Assert.Equal(phases[i], message.Field("metadata").Text("stream"));
            Assert.Equal(i, message.Field("metadata").Field("index").GetInt32());
            await peer.ReplyAsync(envelope);
        }
        await end;
        await stream.CompleteAsync();
        await Assert.ThrowsAsync<ObjectDisposedException>(() => stream.WriteAsync(new JsonObject()));
        Assert.Equal(new PublishStats(2, 0, 0), client.PublishStats);
    }

    [Fact]
    public async Task DisconnectInterruptsAnUnfinishedStream()
    {
        using var engine = new EngineListener();
        await using var client = await Source.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        await using var stream = await client.OpenStreamAsync("output.ready");
        await peer.ConfirmAsync(FrameType.Request);
        var close = client.DisposeAsync().AsTask();
        var end = await peer.ReceiveAsync();
        var metadata = end.Field("payload").Field("inner").Field("metadata");
        Assert.Equal("interrupted", metadata.Text("error"));
        Assert.Equal("end", metadata.Text("stream"));
        await peer.ReplyAsync(end);
        await close.WaitAsync(engine.Deadline);
    }

    [Fact]
    public async Task IdleAndEofProduceLocalNotifications()
    {
        using var stop = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        var messages = new Subscription(4);
        var start = EmergentMessage.Create("run.output", new JsonObject()) with
        {
            CorrelationId = "cor_test",
            Metadata = JsonElement.Parse("""{"stream":"start","stream_id":"str_first","index":0}""")
        };
        messages.Push(start);
        await using var iterator = StreamSubscriber.ReadAsync(messages, TimeSpan.FromMilliseconds(40))
            .GetAsyncEnumerator(stop.Token);
        Assert.True(await iterator.MoveNextAsync());
        Assert.Equal(StreamEventKind.Start, iterator.Current.Kind);
        Assert.True(await iterator.MoveNextAsync());
        Assert.Equal(StreamEventKind.Timeout, iterator.Current.Kind);
        Assert.Null(iterator.Current.Message);

        messages.Push(start with { Metadata = JsonElement.Parse("""{"stream":"start","stream_id":"str_second","index":0}""") });
        messages.Complete();
        Assert.True(await iterator.MoveNextAsync());
        Assert.Equal(StreamEventKind.Start, iterator.Current.Kind);
        Assert.True(await iterator.MoveNextAsync());
        Assert.Equal(StreamEventKind.End, iterator.Current.Kind);
        Assert.Equal("interrupted", iterator.Current.Error);
        Assert.False(await iterator.MoveNextAsync());
    }
}
