using System.Buffers.Binary;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using System.Text.Json.Serialization.Metadata;

namespace Govcraft.Emergent;

/// <summary>One application event. The sender always sets Source from the connection.</summary>
public sealed record EmergentMessage(
    string Id,
    string MessageType,
    string Source,
    ulong TimestampMs,
    JsonElement Payload,
    string? CorrelationId = null,
    string? CausationId = null,
    JsonElement? Metadata = null)
{
    /// <summary>Create an event with a new UUIDv7 TypeID and a UTC timestamp.</summary>
    public static EmergentMessage Create(string messageType, JsonElement payload)
    {
        Topics.ValidateMessageType(messageType);
        return new(TypeId.New("msg"), messageType, "unknown",
            (ulong)DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(), payload);
    }

    /// <summary>Create an event from a JSON value with a fresh message ID and timestamp.</summary>
    public static EmergentMessage Create(string messageType, JsonNode? payload) =>
        Create(messageType, JsonSerializer.SerializeToElement(payload, WireJson.Default.JsonNode));

    /// <summary>Serialize a typed payload using a generated JSON contract.</summary>
    public static EmergentMessage Create<T>(string messageType, T payload, JsonTypeInfo<T> typeInfo) =>
        Create(messageType, JsonSerializer.SerializeToElement(payload, typeInfo));

    /// <summary>Start a trace with a new cor_ TypeID.</summary>
    public static string NewCorrelationId() => TypeId.New("cor");

    /// <summary>Identity reported by the trusted engine, when present and well formed.</summary>
    [JsonIgnore]
    public VerifiedAgent? VerifiedAgent => VerifiedAgent.FromMetadata(Metadata);

    /// <summary>Keep the trace and point causation at the triggering event.</summary>
    public EmergentMessage CausedBy(EmergentMessage parent) =>
        this with { CorrelationId = parent.CorrelationId, CausationId = parent.Id };

    /// <summary>Deserialize a payload using source-generated JSON metadata, including on Native AOT.</summary>
    public T PayloadAs<T>(JsonTypeInfo<T> typeInfo) =>
        Payload.Deserialize(typeInfo) ?? throw new JsonException($"Null payload on {MessageType}.");

    /// <summary>Parse an exec-source stdout field as JSON, retaining plain text on parse failure.</summary>
    public EmergentMessage UnwrapStdout()
    {
        if (Payload.Text("stdout") is not { } text)
            return this;
        try
        {
            return this with { Payload = JsonElement.Parse(text) };
        }
        catch (JsonException)
        {
            return this with { Payload = JsonSerializer.SerializeToElement(text, WireJson.Default.String) };
        }
    }

    internal static EmergentMessage? FromWire(JsonElement value)
    {
        if (value.ValueKind != JsonValueKind.Object)
            return null;
        try
        {
            var message = value.Deserialize(WireJson.Default.EmergentMessage);
            return message is { Id: not null, Source: not null, MessageType: not null }
                && message.Payload.ValueKind != JsonValueKind.Undefined
                && value.TryGetProperty("timestamp_ms", out _) ? message : null;
        }
        catch (JsonException)
        {
            return null;
        }
    }
}

// TypeIDs use the UUID in network byte order, encoded as 26 Crockford digits.
internal static class TypeId
{
    internal static string New(string prefix) => Format(prefix, Guid.CreateVersion7());

    internal static string Format(string prefix, Guid id)
    {
        const string alphabet = "0123456789abcdefghjkmnpqrstvwxyz";
        Span<byte> bytes = stackalloc byte[16];
        id.TryWriteBytes(bytes, bigEndian: true, out _);
        var value = BinaryPrimitives.ReadUInt128BigEndian(bytes);
        Span<char> suffix = stackalloc char[26];
        for (int i = suffix.Length - 1; i >= 0; --i)
        {
            suffix[i] = alphabet[(int)(value & 31)];
            value >>= 5;
        }
        return string.Concat(prefix, "_", suffix);
    }
}

internal static class JsonFields
{
    internal static JsonElement Field(this JsonElement obj, string key) =>
        obj.ValueKind == JsonValueKind.Object && obj.TryGetProperty(key, out var field) ? field : default;

    internal static string? Text(this JsonElement obj, string key) =>
        obj.Field(key) is { ValueKind: JsonValueKind.String } field ? field.GetString() : null;

    internal static string[] Strings(this JsonElement array) =>
        array.ValueKind == JsonValueKind.Array
            ? array.EnumerateArray().Where(item => item.ValueKind == JsonValueKind.String)
                .Select(item => item.GetString()!).ToArray()
            : [];
}

[JsonSourceGenerationOptions(PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull)]
[JsonSerializable(typeof(EmergentMessage))]
[JsonSerializable(typeof(JsonObject))]
[JsonSerializable(typeof(JsonNode))]
internal sealed partial class WireJson : JsonSerializerContext;
