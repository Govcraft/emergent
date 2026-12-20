using System.Threading.Channels;

namespace Govcraft.Emergent;

// Bound the number of outstanding unconfirmed sends. Store a topic and timer,
// never a payload. An engine can respond before WriteAsync resumes.
internal sealed class PublishWindow(TimeSpan timeout)
{
    private sealed class Entry(string topic)
    {
        public string Topic { get; } = topic;
        public Timer? Timer { get; set; }
    }

    private readonly Lock _gate = new();
    // Each buffered marker reserves one in-flight slot. Closure wakes blocked writers.
    private readonly Channel<byte> _slots = Channel.CreateBounded<byte>(1024);
    private readonly Dictionary<string, Entry> _entries = [];
    private readonly TimeSpan _timeout = TimeSpan.FromSeconds(Math.Min(10, timeout.TotalSeconds));
    private PublishStats _stats;
    private bool _stopped;
    private long _nextReport;
    private long _unreported;

    internal PublishStats Snapshot { get { lock (_gate) return _stats; } }

    internal async Task ReserveAsync(string id, string topic, CancellationToken token)
    {
        try
        {
            await _slots.Writer.WriteAsync(0, token).ConfigureAwait(false);
        }
        catch (ChannelClosedException error)
        {
            throw new IOException("The publish window is closed.", error);
        }
        lock (_gate)
        {
            if (_stopped)
            {
                _slots.Reader.TryRead(out _);
                throw new IOException("The publish window is closed.");
            }
            _entries.Add(id, new Entry(topic));
        }
    }

    internal void Written(string id)
    {
        lock (_gate)
        {
            if (!_entries.TryGetValue(id, out var entry))
                return;
            if (_stopped)
                Expire(id);
            else
                entry.Timer = new Timer(_ => Expire(id), null, _timeout, Timeout.InfiniteTimeSpan);
        }
    }

    private Entry? Take(string id)
    {
        if (!_entries.Remove(id, out var entry))
            return null;
        entry.Timer?.Dispose();
        _slots.Reader.TryRead(out _);
        return entry;
    }

    internal void Cancel(string id)
    {
        lock (_gate)
            Take(id);
    }

    private void Expire(string id)
    {
        lock (_gate)
        {
            if (Take(id) != null)
                _stats = _stats with { Unanswered = _stats.Unanswered + 1 };
        }
    }

    internal void Reply(string id, bool accepted, string? code)
    {
        lock (_gate)
        {
            if (Take(id) is not { } entry)
                return;
            if (accepted)
                _stats = _stats with { Accepted = _stats.Accepted + 1 };
            else
            {
                _stats = _stats with { Rejected = _stats.Rejected + 1 };
                _unreported++;
                if (Environment.TickCount64 >= _nextReport)
                {
                    Report($" Last topic {entry.Topic} ({code ?? "refused"}).");
                    _nextReport = Environment.TickCount64 + 1000;
                }
            }
        }
    }

    internal void Stop()
    {
        lock (_gate)
        {
            _stopped = true;
            _slots.Writer.TryComplete();
            foreach (var (id, entry) in _entries)
                if (entry.Timer != null)
                    Expire(id);
            Report("");
        }
    }

    private void Report(string detail)
    {
        if (_unreported == 0)
            return;
        System.Diagnostics.Trace.TraceWarning($"Emergent rejected {_unreported} unconfirmed publication(s).{detail}");
        _unreported = 0;
    }
}
