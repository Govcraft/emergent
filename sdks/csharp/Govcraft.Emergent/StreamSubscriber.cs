using System.Diagnostics;
using System.Runtime.CompilerServices;
using System.Text.Json;

namespace Govcraft.Emergent;

/// <summary>Wire phases and local stream diagnostics.</summary>
public enum StreamEventKind
{
    /// <summary>The publisher opened a stream at index zero.</summary>
    Start,
    /// <summary>One incremental result.</summary>
    Chunk,
    /// <summary>Completion or interruption. Inspect StreamEvent.Error.</summary>
    End,
    /// <summary>One or more frames were missed before the next observed index.</summary>
    Gap,
    /// <summary>No valid frame arrived before the idle deadline.</summary>
    Timeout
}

/// <summary>Gap, timeout and local interrupted end events do not carry a wire message.</summary>
public sealed record StreamEvent(StreamEventKind Kind, string StreamId, long Index,
    EmergentMessage? Message = null, long? Expected = null, string? Error = null);

/// <summary>Read interleaved streams with independent idle deadlines, without collecting chunks.</summary>
public static class StreamSubscriber
{
    /// <summary>Report indexed frames, missing indices and idle streams until the subscription ends.</summary>
    public static async IAsyncEnumerable<StreamEvent> ReadAsync(Subscription subscription, TimeSpan idleTimeout,
        [EnumeratorCancellation] CancellationToken cancellationToken = default)
    {
        ClientOptions.ValidateTimeout(idleTimeout, nameof(idleTimeout));
        var tracker = new StreamTracker(idleTimeout);
        var clock = Stopwatch.StartNew();
        while (true)
        {
            cancellationToken.ThrowIfCancellationRequested();
            foreach (var outcome in tracker.Expire(clock.Elapsed))
                yield return outcome;

            var next = tracker.NextDeadline;
            using var deadline = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
            if (next.HasValue)
            {
                var wait = next.Value - clock.Elapsed;
                if (wait <= TimeSpan.Zero)
                    continue;
                deadline.CancelAfter(wait);
            }
            bool more;
            try
            {
                more = await subscription.Reader.WaitToReadAsync(deadline.Token).ConfigureAwait(false);
            }
            catch (OperationCanceledException) when (!cancellationToken.IsCancellationRequested)
            {
                continue;
            }
            if (!more)
                break;
            if (subscription.Reader.TryRead(out var message))
            {
                foreach (var outcome in tracker.Receive(message, clock.Elapsed))
                    yield return outcome;
            }
        }
        foreach (var outcome in tracker.Expire(clock.Elapsed, eof: true))
            yield return outcome;
    }
}

internal sealed class StreamTracker(TimeSpan timeout)
{
    internal const long MaxIndex = (1L << 53) - 1;
    private sealed record Cursor(string Source, string Topic, string CorrelationId, long Expected, TimeSpan Deadline);
    private readonly Dictionary<string, Cursor> _active = [];
    private readonly HashSet<string> _finished = [];
    private readonly Queue<string> _order = [];

    internal TimeSpan? NextDeadline => _active.Values.Min(cursor => (TimeSpan?)cursor.Deadline);

    private void Finish(string id)
    {
        _active.Remove(id);
        _finished.Add(id);
        _order.Enqueue(id);
        if (_order.Count > 1024)
            _finished.Remove(_order.Dequeue());
    }

    internal IEnumerable<StreamEvent> Receive(EmergentMessage message, TimeSpan now)
    {
        var metadata = message.Metadata.GetValueOrDefault();
        var id = metadata.Text("stream_id");
        var phase = metadata.Text("stream");
        var value = metadata.Field("index");
        if (id is not { Length: > 4 } || !id.StartsWith("str_", StringComparison.Ordinal)
            || _finished.Contains(id) || string.IsNullOrEmpty(message.CorrelationId)
            || phase is not ("start" or "chunk" or "end") || value.ValueKind != JsonValueKind.Number
            || !value.TryGetInt64(out long index) || index is < 0 or > MaxIndex || (index == 0) != (phase == "start"))
            yield break;

        string? error = metadata.Text("error");
        if (metadata.TryGetProperty("error", out _) && (phase != "end" || string.IsNullOrEmpty(error)))
            yield break;
        _active.TryGetValue(id, out var cursor);
        if (cursor != null && (cursor.Source != message.Source || cursor.Topic != message.MessageType
            || cursor.CorrelationId != message.CorrelationId || index < cursor.Expected))
            yield break;

        var expected = cursor?.Expected ?? 0;
        if (phase == "end")
            Finish(id);
        else
            _active[id] = new Cursor(message.Source, message.MessageType, message.CorrelationId, index + 1, now + timeout);

        if (index > expected)
            yield return new StreamEvent(StreamEventKind.Gap, id, index, Expected: expected);
        var kind = phase switch
        {
            "start" => StreamEventKind.Start,
            "chunk" => StreamEventKind.Chunk,
            _ => StreamEventKind.End
        };
        yield return new StreamEvent(kind, id, index, message, Error: error);
    }

    internal IEnumerable<StreamEvent> Expire(TimeSpan now, bool eof = false)
    {
        foreach (var (id, cursor) in _active)
        {
            if (eof || cursor.Deadline <= now)
            {
                Finish(id);
                yield return eof
                    ? new StreamEvent(StreamEventKind.End, id, cursor.Expected, Error: "interrupted")
                    : new StreamEvent(StreamEventKind.Timeout, id, cursor.Expected);
            }
        }
    }
}
