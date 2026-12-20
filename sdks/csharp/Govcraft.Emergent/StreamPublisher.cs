using System.Collections.Concurrent;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Govcraft.Emergent;

/// <summary>One indexed result. Explicitly complete it on success. Disposal interrupts unfinished results.</summary>
public sealed class StreamPublisher : IAsyncDisposable
{
    private static readonly JsonElement Empty = JsonElement.Parse("{}");
    private readonly Connection _connection;
    private readonly string _topic;
    private readonly string? _cause;
    private readonly SemaphoreSlim _gate = new(1, 1);
    private long _index;
    private bool _ended;

    /// <summary>The str_ TypeID shared by the start, chunks and terminal frame.</summary>
    public string StreamId { get; } = TypeId.New("str");
    /// <summary>The trace shared by all events in the stream.</summary>
    public string CorrelationId { get; }

    internal StreamPublisher(Connection connection, string topic, EmergentMessage? parent)
    {
        Topics.ValidateMessageType(topic);
        _connection = connection;
        _topic = topic;
        _cause = parent?.Id;
        CorrelationId = parent?.CorrelationId ?? EmergentMessage.NewCorrelationId();
    }

    internal async Task<StreamPublisher> StartAsync(CancellationToken token)
    {
        await _gate.WaitAsync(token).ConfigureAwait(false);
        try
        {
            _connection.Register(this);
            await SendAsync("start", Empty, null, token).ConfigureAwait(false);
            return this;
        }
        catch
        {
            Detach();
            throw;
        }
        finally
        {
            _gate.Release();
        }
    }

    /// <summary>Publish the next indexed chunk without waiting for broker admission.</summary>
    public Task WriteAsync(JsonNode? payload, CancellationToken cancellationToken = default) =>
        WriteAsync(JsonSerializer.SerializeToElement(payload, WireJson.Default.JsonNode), cancellationToken);

    /// <summary>Publish the next indexed chunk without waiting for broker admission.</summary>
    public async Task WriteAsync(JsonElement payload, CancellationToken cancellationToken = default)
    {
        await _gate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            ObjectDisposedException.ThrowIf(_ended, this);
            if (_index >= StreamTracker.MaxIndex)
                throw new InvalidOperationException("Stream index exhausted.");
            await SendAsync("chunk", payload, null, cancellationToken).ConfigureAwait(false);
        }
        finally
        {
            _gate.Release();
        }
    }

    private async Task SendAsync(string phase, JsonElement payload, string? reason, CancellationToken token)
    {
        var metadata = new JsonObject { ["stream"] = phase, ["stream_id"] = StreamId, ["index"] = _index };
        if (reason != null)
            metadata["error"] = reason;
        var message = EmergentMessage.Create(_topic, payload) with
        {
            CorrelationId = CorrelationId,
            CausationId = _cause,
            Metadata = JsonSerializer.SerializeToElement(metadata, WireJson.Default.JsonObject)
        };
        await _connection.PublishAsync(message, token, confirmed: phase == "end").ConfigureAwait(false);
        _index++;
    }

    /// <summary>Report successful completion and await acknowledgement of the terminal event.</summary>
    public Task CompleteAsync(CancellationToken cancellationToken = default) => EndAsync(null, cancellationToken);

    /// <summary>End the stream with an error reason and await acknowledgement.</summary>
    public Task InterruptAsync(string? reason = null, CancellationToken cancellationToken = default) =>
        EndAsync(string.IsNullOrWhiteSpace(reason) ? "interrupted" : reason, cancellationToken);

    private async Task EndAsync(string? reason, CancellationToken token)
    {
        await _gate.WaitAsync(token).ConfigureAwait(false);
        try
        {
            if (!_ended)
                await SendAsync("end", Empty, reason, token).ConfigureAwait(false);
        }
        finally
        {
            Detach();
            _gate.Release();
        }
    }

    private void Detach()
    {
        _ended = true;
        _connection.Unregister(this);
    }

    /// <summary>Attempt to interrupt an unfinished stream. Use CompleteAsync for success.</summary>
    public async ValueTask DisposeAsync()
    {
        try
        {
            await InterruptAsync().ConfigureAwait(false);
        }
        catch (Exception error) when (error is IOException or ObjectDisposedException or BrokerException or TimeoutException)
        {
            // Cleanup is best effort. CompleteAsync and InterruptAsync report broker failures.
        }
    }
}

internal sealed partial class Connection
{
    private readonly ConcurrentDictionary<string, StreamPublisher> _streams = new();

    internal void Register(StreamPublisher stream)
    {
        _streams[stream.StreamId] = stream;
        ObjectDisposedException.ThrowIf(IsClosing || ShutdownRequested, this);
    }

    internal void Unregister(StreamPublisher stream) => _streams.TryRemove(stream.StreamId, out _);

    private Task InterruptStreamsAsync() =>
        Task.WhenAll(_streams.Values.Select(stream => stream.DisposeAsync().AsTask()));
}
