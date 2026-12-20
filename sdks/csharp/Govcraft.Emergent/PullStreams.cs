using System.Runtime.CompilerServices;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Govcraft.Emergent;

public sealed partial class Handler
{
    /// <summary>Serve each item only when its consumer pulls. Use a dedicated stream.pull subscription.</summary>
    public async Task<int> StreamOfferAsync(string topic, IEnumerable<JsonElement> items,
        Subscription pulls, TimeSpan timeout, CancellationToken cancellationToken = default)
    {
        Topics.ValidateMessageType(topic);
        ClientOptions.ValidateTimeout(timeout, nameof(timeout));
        string id = TypeId.New("strm");
        var ready = new JsonObject { ["stream_id"] = id, ["message_type"] = topic };
        if (items.TryGetNonEnumeratedCount(out int count))
            ready["count"] = count;
        await PublishAsync("stream.ready", ready, cancellationToken).ConfigureAwait(false);

        var fields = new JsonObject { ["stream_id"] = id };
        var metadata = JsonSerializer.SerializeToElement(fields, WireJson.Default.JsonObject);
        using var iterator = items.GetEnumerator();
        int sent = 0;
        while (true)
        {
            await NextMatchAsync(pulls, message =>
                message.MessageType == "stream.pull" && message.Payload.Text("stream_id") == id,
                timeout, cancellationToken).ConfigureAwait(false);

            if (!iterator.MoveNext())
            {
                await PublishAsync("stream.end", fields, cancellationToken).ConfigureAwait(false);
                return sent;
            }
            var item = EmergentMessage.Create(topic, iterator.Current) with { Metadata = metadata };
            await PublishAsync(item, cancellationToken).ConfigureAwait(false);
            sent++;
        }
    }

    /// <summary>Each MoveNextAsync requests one item. Subscribe to stream.ready, the item topic and stream.end.</summary>
    public async IAsyncEnumerable<EmergentMessage> StreamConsumeAsync(string topic, Subscription messages,
        TimeSpan timeout, [EnumeratorCancellation] CancellationToken cancellationToken = default)
    {
        Topics.ValidateMessageType(topic);
        ClientOptions.ValidateTimeout(timeout, nameof(timeout));
        var ready = await NextMatchAsync(messages, message => message.MessageType == "stream.ready"
            && message.Payload.Text("message_type") == topic && !string.IsNullOrEmpty(message.Payload.Text("stream_id")),
            timeout, cancellationToken).ConfigureAwait(false);
        string id = ready.Payload.Text("stream_id")!;
        var request = new JsonObject { ["stream_id"] = id };
        while (true)
        {
            await PublishAsync("stream.pull", request, cancellationToken).ConfigureAwait(false);
            var message = await NextMatchAsync(messages, item =>
                (item.MessageType == "stream.end" && item.Payload.Text("stream_id") == id)
                || (item.MessageType == topic && item.Metadata.GetValueOrDefault().Text("stream_id") == id),
                timeout, cancellationToken).ConfigureAwait(false);
            if (message.MessageType == "stream.end")
                yield break;
            yield return message;
        }
    }

    private static async Task<EmergentMessage> NextMatchAsync(Subscription subscription,
        Func<EmergentMessage, bool> matches, TimeSpan timeout, CancellationToken token)
    {
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(token);
        deadline.CancelAfter(timeout);
        try
        {
            while (await subscription.Reader.WaitToReadAsync(deadline.Token).ConfigureAwait(false))
            {
                if (subscription.Reader.TryRead(out var message) && matches(message))
                    return message;
            }
            throw new EndOfStreamException("Subscription ended during a pull stream.");
        }
        catch (OperationCanceledException) when (!token.IsCancellationRequested)
        {
            throw new TimeoutException("Timed out waiting for a matching pull-stream event.");
        }
    }
}
