using System.Collections.Concurrent;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading.Channels;

namespace Govcraft.Emergent;

/// <summary>A single-reader, bounded event queue. A new subscription ends the previous reader.</summary>
public sealed class Subscription : IAsyncEnumerable<EmergentMessage>
{
    private readonly Channel<EmergentMessage> _channel;
    private long _dropped;

    internal Subscription(int capacity)
    {
        _channel = Channel.CreateBounded<EmergentMessage>(new BoundedChannelOptions(capacity)
        {
            SingleReader = true,
            FullMode = BoundedChannelFullMode.DropWrite
        }, _ => Interlocked.Increment(ref _dropped));
    }

    /// <summary>Local overflow count. A full queue never blocks broker replies or shutdown.</summary>
    public long Dropped => Interlocked.Read(ref _dropped);

    /// <summary>Read events in arrival order. Use one reader per subscription.</summary>
    public IAsyncEnumerator<EmergentMessage> GetAsyncEnumerator(CancellationToken cancellationToken = default) =>
        _channel.Reader.ReadAllAsync(cancellationToken).GetAsyncEnumerator(cancellationToken);

    internal ChannelReader<EmergentMessage> Reader => _channel.Reader;
    internal void Push(EmergentMessage message) => _channel.Writer.TryWrite(message);
    internal void Complete() => _channel.Writer.TryComplete();
}

internal sealed partial class Connection
{
    private const string ShutdownTopic = "system.shutdown";
    private readonly SemaphoreSlim _subscribeGate = new(1, 1);
    private readonly ConcurrentDictionary<(string, string), TaskCompletionSource<JsonElement>> _queries = new();
    private Subscription? _subscription;
    private volatile bool _shutdownRequested;

    internal bool ShutdownRequested => _shutdownRequested;

    private void OnPush(JsonElement body)
    {
        string? topic = body.Text("message_type");
        if (!Topics.IsMessageType(topic))
            return; // A '*' subscription also sees Acton envelopes like SystemEvent.

        var wire = body.Field("payload");
        var data = wire.Field("payload");
        if (topic == ShutdownTopic)
        {
            var kind = data.Text("kind") ?? wire.Text("kind");
            if (Settings.Kind.Equals(kind, StringComparison.OrdinalIgnoreCase))
            {
                _shutdownRequested = true;
                Volatile.Read(ref _subscription)?.Complete();
            }
            return;
        }

        if (topic is "system.response.subscriptions" or "system.response.topology")
        {
            if (wire.Text("correlation_id") is { } id && _queries.TryGetValue((topic, id), out var query))
                query.TrySetResult(data);
            return;
        }

        var subscription = Volatile.Read(ref _subscription);
        if (subscription == null || EmergentMessage.FromWire(wire) is not { } message || message.MessageType != topic)
            return;
        subscription.Push(Settings.UnwrapStdout && !topic!.StartsWith("system.", StringComparison.Ordinal)
            ? message.UnwrapStdout() : message);
    }

    private Task<JsonElement> ChangeTopicsAsync(FrameType type, IEnumerable<string> topics, CancellationToken token)
    {
        string key = type is FrameType.SubscribePatterns or FrameType.UnsubscribePatterns ? "patterns" : "message_types";
        JsonArray values = [];
        foreach (string topic in topics)
            values.Add((JsonNode?)topic);
        return RequestAsync(type, new JsonObject { [key] = values }, token);
    }

    internal async Task<Subscription> SubscribeAsync(IEnumerable<string>? topics, CancellationToken token)
    {
        var (exact, patterns) = Topics.Partition(topics ?? Settings.Subscriptions);
        if (exact.Length + patterns.Length == 0)
            throw new InvalidOperationException("Declare subscribes in the topology or specify subscription topics.");

        await _subscribeGate.WaitAsync(token).ConfigureAwait(false);
        try
        {
            if (_shutdownRequested)
                throw new InvalidOperationException("The engine requested shutdown.");
            var current = new Subscription(Settings.BufferCapacity);
            Interlocked.Exchange(ref _subscription, current)?.Complete();
            try
            {
                // Install the queue before sending. A push may precede its subscription reply.
                // The first subscribe releases the engine's startup wait. With
                // only wildcard inputs, register them before system.shutdown.
                bool patternsFirst = patterns.Length != 0 && exact.All(topic => topic == ShutdownTopic);
                if (patternsFirst)
                    await ChangeTopicsAsync(FrameType.SubscribePatterns, patterns, token).ConfigureAwait(false);
                if (!exact.Contains(ShutdownTopic))
                    exact = [.. exact, ShutdownTopic];
                await ChangeTopicsAsync(FrameType.Subscribe, exact, token).ConfigureAwait(false);
                if (patterns.Length != 0 && !patternsFirst)
                    await ChangeTopicsAsync(FrameType.SubscribePatterns, patterns, token).ConfigureAwait(false);
                if (_shutdownRequested || Failure != null)
                    current.Complete();
                return current;
            }
            catch
            {
                current.Complete();
                throw;
            }
        }
        finally
        {
            _subscribeGate.Release();
        }
    }

    internal async Task UnsubscribeAsync(IEnumerable<string> topics, CancellationToken token)
    {
        var (exact, patterns) = Topics.Partition(topics.Where(topic => topic != ShutdownTopic));
        await _subscribeGate.WaitAsync(token).ConfigureAwait(false);
        try
        {
            if (exact.Length > 0)
                await ChangeTopicsAsync(FrameType.Unsubscribe, exact, token).ConfigureAwait(false);
            if (patterns.Length > 0)
                await ChangeTopicsAsync(FrameType.UnsubscribePatterns, patterns, token).ConfigureAwait(false);
        }
        finally
        {
            _subscribeGate.Release();
        }
    }

    private async Task<JsonElement> QueryAsync(string kind, JsonObject payload, CancellationToken token)
    {
        using var deadline = Deadline(token);
        string response = $"system.response.{kind}";
        string id = EmergentMessage.NewCorrelationId();
        var result = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
        _queries[(response, id)] = result;
        try
        {
            await ChangeTopicsAsync(FrameType.Subscribe, [response], deadline.Token).ConfigureAwait(false);
            var request = EmergentMessage.Create($"system.request.{kind}", payload) with { CorrelationId = id };
            await PublishAsync(request, deadline.Token).ConfigureAwait(false);
            return await AwaitReplyAsync(result, deadline.Token).ConfigureAwait(false);
        }
        catch (OperationCanceledException)
        {
            throw Cancellation(token);
        }
        finally
        {
            _queries.TryRemove((response, id), out _);
        }
    }

    internal async Task<string[]> GetSubscriptionsAsync(CancellationToken token)
    {
        var body = await QueryAsync("subscriptions", new JsonObject { ["name"] = Settings.Name }, token).ConfigureAwait(false);
        return body.Field("subscribes").Strings();
    }

    internal async Task<TopologyPrimitive[]> GetTopologyAsync(CancellationToken token)
    {
        var body = await QueryAsync("topology", new JsonObject(), token).ConfigureAwait(false);
        var primitives = body.Field("primitives");
        if (primitives.ValueKind != JsonValueKind.Array)
            return [];
        return primitives.EnumerateArray().Where(p => p.ValueKind == JsonValueKind.Object)
            .Select(p => new TopologyPrimitive(p.Text("name") ?? "", p.Text("kind") ?? "", p.Text("state") ?? "",
                p.Field("publishes").Strings(), p.Field("subscribes").Strings(),
                p.Field("pid") is { ValueKind: JsonValueKind.Number } pid && pid.TryGetUInt32(out var value) ? value : null,
                p.Text("error"))).ToArray();
    }
}
