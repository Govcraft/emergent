using System.Diagnostics.CodeAnalysis;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization.Metadata;

namespace Govcraft.Emergent;

/// <summary>A single connection to the engine. Dispose it when the owning process stops.</summary>
public abstract class Primitive : IAsyncDisposable
{
    private protected Primitive(Connection connection) => Session = connection;
    private protected Connection Session { get; }

    /// <summary>Primitive name used as the source on outgoing events.</summary>
    public string Name => Session.Settings.Name;
    /// <summary>Cancelled when this socket closes, including on disposal.</summary>
    public CancellationToken Disconnected => Session.Closed;
    /// <summary>List the IPC actors and message classes registered by the engine.</summary>
    public Task<DiscoveryInfo> DiscoverAsync(CancellationToken cancellationToken = default) =>
        Session.DiscoverAsync(cancellationToken);

    /// <summary>Authenticate before subscribing or publishing. Repeat on every new socket.</summary>
    public Task<VerifiedAgent> AuthenticateAgentAsync(string audience, string token, AgentSigner signer,
        CancellationToken cancellationToken = default) =>
        Session.AuthenticateAgentAsync(audience, token, signer, cancellationToken);

    /// <summary>Interrupt open streams and close the connection.</summary>
    public async ValueTask DisposeAsync()
    {
        await Session.DisposeAsync().ConfigureAwait(false);
        GC.SuppressFinalize(this);
    }
}

/// <summary>Publishing capabilities shared by a source and a handler.</summary>
public abstract class Publisher : Primitive
{
    private readonly EmergentMessage? _parent;

    private protected Publisher(Connection connection, EmergentMessage? parent) : base(connection) => _parent = parent;

    /// <summary>Snapshot of unconfirmed sends on this connection.</summary>
    public PublishStats PublishStats => Session.Stats;
    /// <summary>The topics declared for this publisher.</summary>
    public IReadOnlyList<string> Publications => Session.Settings.Publications;

    private EmergentMessage Trace(EmergentMessage message) => _parent == null ? message : message with
    {
        CorrelationId = message.CorrelationId ?? _parent.CorrelationId,
        CausationId = message.CausationId ?? _parent.Id
    };

    /// <summary>Await broker admission. This does not confirm processing by a downstream consumer.</summary>
    public Task PublishAsync(EmergentMessage message, CancellationToken cancellationToken = default) =>
        Session.PublishAsync(Trace(message), cancellationToken);

    /// <summary>Publish a JSON value and wait for broker admission.</summary>
    public Task PublishAsync(string topic, JsonElement payload, CancellationToken cancellationToken = default) =>
        PublishAsync(EmergentMessage.Create(topic, payload), cancellationToken);

    /// <summary>Publish a JSON value and wait for broker admission.</summary>
    public Task PublishAsync(string topic, JsonNode? payload, CancellationToken cancellationToken = default) =>
        PublishAsync(EmergentMessage.Create(topic, payload), cancellationToken);

    /// <summary>Publish a typed value with its JSON contract and wait for broker admission.</summary>
    public Task PublishAsync<T>(string topic, T payload, JsonTypeInfo<T> typeInfo, CancellationToken cancellationToken = default) =>
        PublishAsync(EmergentMessage.Create(topic, payload, typeInfo), cancellationToken);

    /// <summary>Use the single output declared in the topology.</summary>
    public Task PublishAsync(JsonElement payload, CancellationToken cancellationToken = default) =>
        PublishAsync(Session.Settings.Output, payload, cancellationToken);

    /// <summary>Publish a JSON value and wait for broker admission.</summary>
    public Task PublishAsync(JsonNode? payload, CancellationToken cancellationToken = default) =>
        PublishAsync(Session.Settings.Output, payload, cancellationToken);

    /// <summary>Publish a typed value with its JSON contract and wait for broker admission.</summary>
    public Task PublishAsync<T>(T payload, JsonTypeInfo<T> typeInfo, CancellationToken cancellationToken = default) =>
        PublishAsync(Session.Settings.Output, payload, typeInfo, cancellationToken);

    /// <summary>Wait only for the write. Check PublishStats for asynchronous broker outcomes.</summary>
    public Task PublishUnconfirmedAsync(EmergentMessage message, CancellationToken cancellationToken = default) =>
        Session.PublishAsync(Trace(message), cancellationToken, confirmed: false);

    /// <summary>Publish in sequence, stopping on the first error. Returns the number accepted.</summary>
    public async Task<int> PublishAllAsync(IEnumerable<EmergentMessage> messages, CancellationToken cancellationToken = default)
    {
        int sent = 0;
        foreach (var message in messages)
        {
            await PublishAsync(message, cancellationToken).ConfigureAwait(false);
            sent++;
        }
        return sent;
    }

    /// <summary>Send each item as an independent acknowledged event as soon as it arrives.</summary>
    public async Task<int> PublishStreamAsync(IAsyncEnumerable<EmergentMessage> messages, CancellationToken cancellationToken = default)
    {
        int sent = 0;
        await foreach (var message in messages.WithCancellation(cancellationToken).ConfigureAwait(false))
        {
            await PublishAsync(message, cancellationToken).ConfigureAwait(false);
            sent++;
        }
        return sent;
    }

    /// <summary>Send a stream start. In a handler callback the input is the default parent.</summary>
    public Task<StreamPublisher> OpenStreamAsync(string topic, EmergentMessage? parent = null, CancellationToken cancellationToken = default) =>
        new StreamPublisher(Session, topic, parent ?? _parent).StartAsync(cancellationToken);
}

/// <summary>A producer. RunAsync calls your producer once per admitted session.</summary>
public sealed class Source : Publisher
{
    private Source(Connection connection) : base(connection, null) { }

    /// <summary>Open one socket without automatic subscriptions, signals or retries.</summary>
    public static async Task<Source> ConnectAsync(ClientOptions? options = null, CancellationToken cancellationToken = default) =>
        new(await Connection.ConnectAsync((options ?? new()).Resolve("source"), cancellationToken).ConfigureAwait(false));

    /// <summary>Call the producer once per admitted session. Observe the stop token when waiting for input.</summary>
    public static Task RunAsync(Func<Source, CancellationToken, Task> produce,
        ClientOptions? options = null, CancellationToken cancellationToken = default) =>
        Runner.RunAsync("source", options, (client, _, stop) => produce(new Source(client), stop), cancellationToken);
}

/// <summary>A subscriber that can publish. RunAsync associates each reply with its input message.</summary>
public sealed partial class Handler : Publisher
{
    private Handler(Connection connection, EmergentMessage? parent = null) : base(connection, parent) { }

    /// <summary>Open one socket without automatic subscriptions, signals or retries.</summary>
    public static async Task<Handler> ConnectAsync(ClientOptions? options = null, CancellationToken cancellationToken = default) =>
        new(await Connection.ConnectAsync((options ?? new()).Resolve("handler"), cancellationToken).ConfigureAwait(false));

    /// <summary>Subscribe to exact topics and terminal wildcards. Replaces the previous reader.</summary>
    public Task<Subscription> SubscribeAsync(IEnumerable<string>? topics = null, CancellationToken cancellationToken = default) =>
        Session.SubscribeAsync(topics, cancellationToken);

    /// <summary>Remove the requested topics while keeping the internal shutdown subscription.</summary>
    public Task UnsubscribeAsync(IEnumerable<string> topics, CancellationToken cancellationToken = default) =>
        Session.UnsubscribeAsync(topics, cancellationToken);

    /// <summary>Query the engine for the subscriptions configured for this primitive.</summary>
    public Task<string[]> GetSubscriptionsAsync(CancellationToken cancellationToken = default) =>
        Session.GetSubscriptionsAsync(cancellationToken);

    /// <summary>Query the current state of all configured primitives.</summary>
    public Task<TopologyPrimitive[]> GetTopologyAsync(CancellationToken cancellationToken = default) =>
        Session.GetTopologyAsync(cancellationToken);

    /// <summary>Handle events in order and automatically link replies to their input.</summary>
    public static Task RunAsync(Func<EmergentMessage, Handler, CancellationToken, Task> handle,
        ClientOptions? options = null, CancellationToken cancellationToken = default) =>
        Runner.RunAsync("handler", options, (client, message, stop) =>
            handle(message!, new Handler(client, message), stop), cancellationToken);

    /// <summary>Transform one typed input into one typed result using AOT-compatible JSON contracts.</summary>
    public static Task RunAsync<TInput, TOutput>(JsonTypeInfo<TInput> input, JsonTypeInfo<TOutput> output,
        Func<TInput, TOutput> transform, ClientOptions? options = null, CancellationToken cancellationToken = default) =>
        RunAsync((message, handler, stop) =>
            handler.PublishAsync(transform(message.PayloadAs(input)), output, stop), options, cancellationToken);

    /// <summary>Use a typed input and construct a JSON result directly.</summary>
    public static Task RunAsync<TInput>(JsonTypeInfo<TInput> input, Func<TInput, JsonNode?> transform,
        ClientOptions? options = null, CancellationToken cancellationToken = default) =>
        RunAsync((message, handler, stop) =>
            handler.PublishAsync(transform(message.PayloadAs(input)), stop), options, cancellationToken);

    /// <summary>Convenience for untrimmed, JIT-compiled applications, including anonymous result objects.</summary>
    [RequiresUnreferencedCode("For trimmed applications pass generated JSON type information to RunAsync.")]
    [RequiresDynamicCode("For Native AOT pass generated JSON type information to RunAsync.")]
    public static Task RunAsync<TInput>(Func<TInput, object?> transform,
        ClientOptions? options = null, CancellationToken cancellationToken = default)
    {
        var json = JsonSerializerOptions.Web;
        return RunAsync((message, handler, stop) =>
        {
            var input = message.Payload.Deserialize<TInput>(json) ?? throw new JsonException("Null input payload.");
            return handler.PublishAsync(JsonSerializer.SerializeToElement(transform(input), json), stop);
        }, options, cancellationToken);
    }
}

/// <summary>A consumer with no public publish operation.</summary>
public sealed class Sink : Primitive
{
    private Sink(Connection connection) : base(connection) { }

    /// <summary>Open one socket without automatic subscriptions, signals or retries.</summary>
    public static async Task<Sink> ConnectAsync(ClientOptions? options = null, CancellationToken cancellationToken = default) =>
        new(await Connection.ConnectAsync((options ?? new()).Resolve("sink"), cancellationToken).ConfigureAwait(false));

    /// <summary>Subscribe to exact topics and terminal wildcards. Replaces the previous reader.</summary>
    public Task<Subscription> SubscribeAsync(IEnumerable<string>? topics = null, CancellationToken cancellationToken = default) =>
        Session.SubscribeAsync(topics, cancellationToken);

    /// <summary>Remove the requested topics while keeping the internal shutdown subscription.</summary>
    public Task UnsubscribeAsync(IEnumerable<string> topics, CancellationToken cancellationToken = default) =>
        Session.UnsubscribeAsync(topics, cancellationToken);

    /// <summary>Query the engine for the subscriptions configured for this primitive.</summary>
    public Task<string[]> GetSubscriptionsAsync(CancellationToken cancellationToken = default) =>
        Session.GetSubscriptionsAsync(cancellationToken);

    /// <summary>Query the current state of all configured primitives.</summary>
    public Task<TopologyPrimitive[]> GetTopologyAsync(CancellationToken cancellationToken = default) =>
        Session.GetTopologyAsync(cancellationToken);

    /// <summary>Receive each event in order until shutdown or disconnect.</summary>
    public static Task RunAsync(Func<EmergentMessage, CancellationToken, Task> consume,
        ClientOptions? options = null, CancellationToken cancellationToken = default) =>
        Runner.RunAsync("sink", options, (_, message, stop) => consume(message!, stop), cancellationToken);

    /// <summary>Deserialize the payload with a generated contract and pass it to the consumer.</summary>
    public static Task RunAsync<T>(JsonTypeInfo<T> input, Func<T, CancellationToken, Task> consume,
        ClientOptions? options = null, CancellationToken cancellationToken = default) =>
        RunAsync((message, stop) => consume(message.PayloadAs(input), stop), options, cancellationToken);
}
