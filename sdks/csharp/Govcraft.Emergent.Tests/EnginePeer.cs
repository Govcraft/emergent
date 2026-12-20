using System.Net.Sockets;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Govcraft.Emergent.Tests;

// Use the real socket transport. Tests control exactly when to reply, disconnect
// or send a push, independent of an engine installation.
internal sealed class EngineListener : IDisposable
{
    private readonly Socket _listener = new(AddressFamily.Unix, SocketType.Stream, ProtocolType.Unspecified);
    private readonly CancellationTokenSource _deadline = new(TimeSpan.FromSeconds(15));

    public ClientOptions Options { get; }
    public CancellationToken Deadline => _deadline.Token;

    public EngineListener()
    {
        var path = $"/tmp/em-{Guid.NewGuid():N}.sock";
        Options = new ClientOptions
        {
            SocketPath = path,
            Name = "test",
            Subscriptions = ["input.ready"],
            Publications = ["output.ready"],
            RequestTimeout = TimeSpan.FromSeconds(3)
        };
        _listener.Bind(new UnixDomainSocketEndPoint(path));
        _listener.Listen(10);
    }

    public async Task<EnginePeer> AcceptAsync() => new(await _listener.AcceptAsync(Deadline), Deadline);

    public async Task<EnginePeer> AcceptWhileRunningAsync(Task run)
    {
        var pending = AcceptAsync();
        if (await Task.WhenAny(pending, run) == run)
        {
            await run;
            Assert.Fail("Runner returned before admission.");
        }
        return await pending;
    }

    public void Dispose()
    {
        _listener.Dispose();
        _deadline.Dispose();
        File.Delete(Options.SocketPath!);
    }
}

internal sealed class EnginePeer(Socket socket, CancellationToken deadline) : IDisposable
{
    private readonly NetworkStream _stream = new(socket, ownsSocket: true);

    public void Dispose() => _stream.Dispose();

    public async Task ReadOneByteAsync() =>
        await _stream.ReadExactlyAsync(new byte[1], deadline);

    public async Task<JsonElement> ReceiveAsync(FrameType expected = FrameType.Request)
    {
        var frame = await Protocol.ReadAsync(_stream, deadline);
        Assert.Equal(expected, frame.Type);
        Assert.NotNull(frame.Body.Text("correlation_id"));
        return frame.Body;
    }

    public async Task SendAsync(FrameType type, JsonObject body) =>
        await _stream.WriteAsync(Protocol.Encode(type, body), deadline);

    public Task ReplyAsync(JsonElement request, JsonObject? body = null)
    {
        body ??= new JsonObject();
        body["correlation_id"] = request.Text("correlation_id");
        body["success"] = true;
        return SendAsync(FrameType.Response, body);
    }

    public Task RejectAsync(JsonElement request, string reason = "forbidden") =>
        SendAsync(FrameType.Error, new JsonObject
        {
            ["correlation_id"] = request.Text("correlation_id"),
            ["success"] = true, // The ERROR frame always wins.
            ["error_code"] = "ACCESS_DENIED",
            ["error"] = reason
        });

    public Task RefuseCapacityAsync() => SendAsync(FrameType.Error, new JsonObject
    {
        ["correlation_id"] = "__acton_connection_rejected__",
        ["error_code"] = "CONNECTION_LIMIT_REACHED",
        ["error"] = "capacity reached"
    });

    public async Task ConfirmAsync(FrameType type) => await ReplyAsync(await ReceiveAsync(type));

    public Task PushAsync(EmergentMessage message) =>
        SendAsync(FrameType.Push, new JsonObject
        {
            ["message_type"] = message.MessageType,
            ["payload"] = JsonSerializer.SerializeToNode(message, WireJson.Default.EmergentMessage)
        });

    public Task PushAsync(string topic, JsonNode? payload = null) =>
        PushAsync(EmergentMessage.Create(topic, payload) with { Source = "producer" });

    public Task ShutdownAsync(string kind) => PushAsync("system.shutdown", new JsonObject { ["kind"] = kind });
}
