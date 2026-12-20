using System.Buffers;
using System.Buffers.Binary;
using System.Text.Json;
using System.Text.Json.Nodes;
using MessagePack;

namespace Govcraft.Emergent;

internal enum FrameType : byte
{
    Request = 1, Response = 2, Error = 3, Heartbeat = 4, Push = 5,
    Subscribe = 6, Unsubscribe = 7, Discover = 8, Stream = 9,
    SubscribePatterns = 10, UnsubscribePatterns = 11
}

internal readonly record struct Frame(FrameType Type, JsonElement Body);

// Acton IPC v2. Only the JSON value model is allowed on Emergent's MessagePack
// connection. Do not use typeless deserialization or infer types from the wire.
internal static class Protocol
{
    internal const int MaxPayload = 16 * 1024 * 1024;
    internal const int HeaderSize = 7;
    private const byte Version = 2;
    private const byte MessagePackFormat = 2;

    internal static byte[] Encode(FrameType type, JsonObject body) =>
        Encode(type, JsonSerializer.SerializeToElement(body, WireJson.Default.JsonObject));

    internal static byte[] Encode(FrameType type, JsonElement body)
    {
        var writer = new MessagePackWriter();
        try
        {
            WriteValue(ref writer, body);
            int length = checked((int)writer.BytesWritten);
            if (length > MaxPayload)
                throw new ArgumentException("IPC payload exceeds 16 MiB.", nameof(body));
            byte[] frame = new byte[HeaderSize + length];
            BinaryPrimitives.WriteInt32BigEndian(frame, length);
            frame[4] = Version;
            frame[5] = (byte)type;
            frame[6] = MessagePackFormat;
            writer.WriteTo(frame.AsSpan(HeaderSize));
            return frame;
        }
        finally
        {
            writer.Dispose();
        }
    }

    // Read exactly one frame even when the socket splits a header or coalesces
    // several writes. A bad length/version loses framing. A bad body does not.
    internal static async ValueTask<Frame> ReadAsync(Stream stream, CancellationToken token)
    {
        byte[] header = new byte[HeaderSize];
        while (true)
        {
            await stream.ReadExactlyAsync(header, token).ConfigureAwait(false);
            int length = BinaryPrimitives.ReadInt32BigEndian(header);
            if (length is < 0 or > MaxPayload || header[4] != Version)
                throw new InvalidDataException("Invalid Acton IPC frame length or version.");
            byte[] buffer = ArrayPool<byte>.Shared.Rent(length);
            try
            {
                await stream.ReadExactlyAsync(buffer.AsMemory(0, length), token).ConfigureAwait(false);
                var payload = buffer.AsSpan(0, length);
                var body = header[6] switch
                {
                    MessagePackFormat => ReadMessagePack(payload),
                    1 => JsonElement.Parse(payload),
                    _ => default
                };
                if (body.ValueKind == JsonValueKind.Object)
                    return new Frame((FrameType)header[5], body);
            }
            catch (Exception error) when (error is JsonException or MessagePackSerializationException
                                          or InvalidDataException or OverflowException)
            {
                // The next frame still starts exactly after the declared body.
            }
            finally
            {
                ArrayPool<byte>.Shared.Return(buffer, clearArray: true);
            }
        }
    }

    private static void WriteValue(ref MessagePackWriter writer, JsonElement value)
    {
        switch (value.ValueKind)
        {
            case JsonValueKind.Object:
                writer.WriteMapHeader(value.GetPropertyCount());
                foreach (var property in value.EnumerateObject())
                {
                    writer.WriteString(property.Name);
                    WriteValue(ref writer, property.Value);
                }
                break;
            case JsonValueKind.Array:
                writer.WriteArrayHeader(value.GetArrayLength());
                foreach (var item in value.EnumerateArray())
                    WriteValue(ref writer, item);
                break;
            case JsonValueKind.String:
                writer.WriteString(value.GetString()!);
                break;
            case JsonValueKind.Number:
                if (value.TryGetInt64(out var signed))
                    writer.WriteInt64(signed);
                else if (value.TryGetUInt64(out var unsigned))
                    writer.WriteUInt64(unsigned);
                else if (double.IsFinite(value.GetDouble()))
                    writer.WriteDouble(value.GetDouble());
                else
                    throw new JsonException("Number is outside the engine's finite numeric range.");
                break;
            case JsonValueKind.True:
            case JsonValueKind.False:
                writer.WriteBoolean(value.GetBoolean());
                break;
            case JsonValueKind.Null:
                writer.WriteNil();
                break;
            default:
                throw new JsonException("Undefined JSON payload.");
        }
    }

    private static JsonElement ReadMessagePack(ReadOnlySpan<byte> payload)
    {
        var reader = new MessagePackReader(payload);
        try
        {
            var output = new ArrayBufferWriter<byte>();
            using var json = new Utf8JsonWriter(output);
            ReadValue(ref reader, json);
            if (!reader.End)
                throw new InvalidDataException("Trailing bytes in MessagePack payload.");
            json.Flush();
            return JsonElement.Parse(output.WrittenSpan);
        }
        finally
        {
            reader.Dispose();
        }
    }

    // Bound recursion independently of claimed collection sizes, and never
    // allocate an array from an untrusted count.
    private static void ReadValue(ref MessagePackReader reader, Utf8JsonWriter json)
    {
        if (json.CurrentDepth > 64)
            throw new InvalidDataException("MessagePack value is too deeply nested.");
        switch (reader.NextMessagePackType)
        {
            case MessagePackType.Map:
                int pairs = reader.ReadMapHeader();
                json.WriteStartObject();
                for (int i = 0; i < pairs; i++)
                {
                    json.WritePropertyName(reader.ReadString() ?? throw new InvalidDataException("Null map key."));
                    ReadValue(ref reader, json);
                }
                json.WriteEndObject();
                break;
            case MessagePackType.Array:
                int count = reader.ReadArrayHeader();
                json.WriteStartArray();
                for (int i = 0; i < count; i++)
                    ReadValue(ref reader, json);
                json.WriteEndArray();
                break;
            case MessagePackType.String:
                json.WriteStringValue(reader.ReadString());
                break;
            case MessagePackType.Boolean:
                json.WriteBooleanValue(reader.ReadBoolean());
                break;
            case MessagePackType.Integer:
                if (reader.TryPeek(out byte code) && code == MessagePackCode.UInt64)
                    json.WriteNumberValue(reader.ReadUInt64());
                else
                    json.WriteNumberValue(reader.ReadInt64());
                break;
            case MessagePackType.Float:
                double number = reader.ReadDouble();
                if (!double.IsFinite(number))
                    throw new InvalidDataException("Non-finite floating point value.");
                json.WriteNumberValue(number);
                break;
            case MessagePackType.Nil:
                reader.TryReadNil();
                json.WriteNullValue();
                break;
            default:
                throw new InvalidDataException("Expected a JSON-compatible MessagePack value.");
        }
    }
}
