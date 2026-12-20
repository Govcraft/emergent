using System.Collections.Concurrent;
using System.Net.Sockets;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Govcraft.Emergent;

// A socket has one reader. Replies are matched before they can reach any user
// queue. All writers share one gate, never held while awaiting a reply.
internal sealed partial class Connection : IAsyncDisposable
{
    private readonly NetworkStream _stream;
    private readonly SemaphoreSlim _writer = new(1, 1);
    private readonly CancellationTokenSource _closed = new();
    private readonly ConcurrentDictionary<string, TaskCompletionSource<Frame>> _pending = new();
    private readonly PublishWindow _window;
    private readonly Task _reader;
    private Exception? _failure;
    private int _closing;

    internal Settings Settings { get; }
    internal CancellationToken Closed => _closed.Token;
    internal Exception? Failure => Volatile.Read(ref _failure);
    internal bool IsClosing => Volatile.Read(ref _closing) != 0;
    internal PublishStats Stats => _window.Snapshot;

    private Connection(Socket socket, Settings settings)
    {
        Settings = settings;
        _stream = new NetworkStream(socket, ownsSocket: true);
        _window = new PublishWindow(settings.Timeout);
        _reader = ReadLoopAsync();
    }

    internal static async Task<Connection> ConnectAsync(Settings settings, CancellationToken cancellationToken)
    {
        var socket = new Socket(AddressFamily.Unix, SocketType.Stream, ProtocolType.Unspecified);
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        deadline.CancelAfter(settings.Timeout);
        try
        {
            await socket.ConnectAsync(new UnixDomainSocketEndPoint(settings.SocketPath), deadline.Token).ConfigureAwait(false);
            return new Connection(socket, settings);
        }
        catch (OperationCanceledException) when (!cancellationToken.IsCancellationRequested)
        {
            socket.Dispose();
            throw new TimeoutException("Connecting to the Emergent socket timed out.");
        }
        catch
        {
            socket.Dispose();
            throw;
        }
    }

    private async Task ReadLoopAsync()
    {
        try
        {
            while (true)
            {
                var frame = await Protocol.ReadAsync(_stream, Closed).ConfigureAwait(false);
                if (frame.Type == FrameType.Push)
                    OnPush(frame.Body);
                else if (frame.Type is FrameType.Response or FrameType.Error)
                    OnReply(frame);
            }
        }
        catch (Exception error)
        {
            Stop(error);
        }
    }

    private void OnReply(Frame frame)
    {
        var id = frame.Body.Text("correlation_id");
        if (string.IsNullOrEmpty(id))
            return;
        if (id == "__acton_connection_rejected__" && !Success(frame))
        {
            Stop(Refusal(frame.Body, admission: true));
            return;
        }
        if (_pending.TryGetValue(id, out var reply))
            reply.TrySetResult(frame);
        else
            _window.Reply(id, Success(frame), frame.Body.Text("error_code"));
    }

    private static bool Success(Frame frame) =>
        frame.Type == FrameType.Response && frame.Body.Field("success").ValueKind == JsonValueKind.True;

    private static BrokerException Refusal(JsonElement body, bool admission = false) =>
        new(body.Text("error") ?? "Engine refused the request.", body.Text("error_code"), admission);

    private void Stop(Exception reason)
    {
        if (Interlocked.CompareExchange(ref _failure, reason, null) != null)
            return;
        _stream.Dispose();
        Volatile.Read(ref _subscription)?.Complete();
        _window.Stop();
        // A user's callback may synchronously run arbitrary cancellation code.
        // The socket reader must never wait for that code to finish.
        _ = _closed.CancelAsync();
    }

    private Exception ClosedError() => Failure switch
    {
        BrokerException refusal => refusal,
        ObjectDisposedException => new ObjectDisposedException(nameof(Connection)),
        InvalidDataException invalid => invalid,
        var cause => new IOException("The engine connection closed.", cause)
    };

    private CancellationTokenSource Deadline(CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        if (Failure != null)
            throw ClosedError();
        var deadline = CancellationTokenSource.CreateLinkedTokenSource(token, Closed);
        deadline.CancelAfter(Settings.Timeout);
        return deadline;
    }

    private Exception Cancellation(CancellationToken caller) =>
        caller.IsCancellationRequested ? new OperationCanceledException(caller)
            : Failure != null ? ClosedError() : new TimeoutException("The Emergent request deadline expired.");

    private async Task WriteAsync(byte[] bytes, CancellationToken caller, CancellationToken token)
    {
        await _writer.WaitAsync(token).ConfigureAwait(false);
        try
        {
            token.ThrowIfCancellationRequested();
            if (Failure != null)
                throw ClosedError();
            try
            {
                await _stream.WriteAsync(bytes, token).ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
                // Preserve this caller's timeout or cancellation before closing
                // the socket. A partial frame makes the next write undecodable.
                var reason = Cancellation(caller);
                Stop(new IOException("An IPC write was interrupted."));
                throw reason;
            }
            catch (Exception error) when (error is IOException or ObjectDisposedException)
            {
                // A capacity refusal may already be buffered when our first
                // write gets EPIPE. Give the reader the same request deadline.
                if (Failure == null && error.InnerException is SocketException { SocketErrorCode: SocketError.Shutdown or SocketError.ConnectionReset })
                {
                    try { await _reader.WaitAsync(token).ConfigureAwait(false); }
                    finally { Stop(error); }
                }
                Stop(error);
                throw ClosedError();
            }
        }
        finally
        {
            _writer.Release();
        }
    }

    // Race cancellation and the reply on the same completion source. With
    // Task.WaitAsync a disconnect could win after the reader had already
    // completed the reply, while its continuation was still queued.
    private static async Task<T> AwaitReplyAsync<T>(TaskCompletionSource<T> completion, CancellationToken token)
    {
        using var registration = token.Register(static state =>
            ((TaskCompletionSource<T>)state!).TrySetCanceled(), completion);
        return await completion.Task.ConfigureAwait(false);
    }

    private async Task<JsonElement> RequestAsync(FrameType type, JsonObject body, CancellationToken token)
    {
        using var deadline = Deadline(token);
        string id = TypeId.New("req");
        body["correlation_id"] = id;
        var completion = new TaskCompletionSource<Frame>(TaskCreationOptions.RunContinuationsAsynchronously);
        _pending[id] = completion;
        try
        {
            await WriteAsync(Protocol.Encode(type, body), token, deadline.Token).ConfigureAwait(false);
            var reply = await AwaitReplyAsync(completion, deadline.Token).ConfigureAwait(false);
            if (!Success(reply))
                throw Refusal(reply.Body);
            return reply.Body;
        }
        catch (OperationCanceledException)
        {
            throw Cancellation(token);
        }
        finally
        {
            _pending.TryRemove(id, out _);
        }
    }

    private static JsonObject Envelope(string type, JsonObject data, bool expectsReply = true) => new()
    {
        ["target"] = "message_broker",
        ["message_type"] = type,
        ["payload"] = data,
        ["expects_reply"] = expectsReply
    };

    internal async Task PublishAsync(EmergentMessage message, CancellationToken token, bool confirmed = true)
    {
        Topics.ValidateMessageType(message.MessageType);
        var inner = JsonSerializer.SerializeToNode(message with { Source = Settings.Name }, WireJson.Default.EmergentMessage);
        var body = Envelope("EmergentMessage", new JsonObject { ["inner"] = inner }, confirmed);
        if (confirmed)
        {
            await RequestAsync(FrameType.Request, body, token).ConfigureAwait(false);
            return;
        }

        using var deadline = Deadline(token);
        var id = TypeId.New("pub");
        body["correlation_id"] = id;
        try
        {
            var bytes = Protocol.Encode(FrameType.Request, body);
            await _window.ReserveAsync(id, message.MessageType, deadline.Token).ConfigureAwait(false);
            try
            {
                await WriteAsync(bytes, token, deadline.Token).ConfigureAwait(false);
                _window.Written(id);
            }
            catch
            {
                _window.Cancel(id);
                throw;
            }
        }
        catch (OperationCanceledException)
        {
            throw Cancellation(token);
        }
    }

    internal async Task<DiscoveryInfo> DiscoverAsync(CancellationToken token)
    {
        var body = await RequestAsync(FrameType.Discover, new JsonObject
        {
            ["include_actors"] = true,
            ["include_message_types"] = true
        }, token).ConfigureAwait(false);
        var actors = body.Field("actors");
        return new DiscoveryInfo(actors.ValueKind == JsonValueKind.Array
            ? actors.EnumerateArray().Select(actor => actor.Text("name")).OfType<string>().ToArray()
            : [], body.Field("message_types").Strings());
    }

    public async ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref _closing, 1) == 0)
        {
            try
            {
                await InterruptStreamsAsync().ConfigureAwait(false);
            }
            finally
            {
                Stop(new ObjectDisposedException(nameof(Connection)));
            }
        }
        await _reader.ConfigureAwait(false);
    }
}
