using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;

namespace Govcraft.Emergent.Tests;

internal record ExamplePayload(int Count);

[JsonSerializable(typeof(ExamplePayload))]
internal sealed partial class ExampleJson : JsonSerializerContext;

public sealed class MessageTests
{
    [Fact]
    public void TypeIdsUseNetworkOrderAndCanonicalBase32()
    {
        Assert.Equal("msg_00000000000000000000000000", TypeId.Format("msg", Guid.Empty));
        Assert.Equal("cor_7zzzzzzzzzzzzzzzzzzzzzzzzz", TypeId.Format("cor", Guid.AllBitsSet));
        Assert.Equal("msg_0024h36h2ncsvrh6daqf6dvvqz", TypeId.Format("msg", Guid.Parse("00112233-4455-6677-8899-aabbccddeeff")));
        Assert.Matches("^cor_[0-7][0-9a-hjkmnp-tv-z]{25}$", EmergentMessage.NewCorrelationId());
    }

    [Fact]
    public void TypedPayloadAndTraceSurviveWireRoundTrip()
    {
        var parent = EmergentMessage.Create("work.began", new JsonObject()) with
        {
            CorrelationId = EmergentMessage.NewCorrelationId()
        };
        var result = EmergentMessage.Create("work.done", new ExamplePayload(7), ExampleJson.Default.ExamplePayload)
            .CausedBy(parent);
        var json = JsonSerializer.SerializeToElement(result, WireJson.Default.EmergentMessage);
        var message = Assert.IsType<EmergentMessage>(EmergentMessage.FromWire(json));
        Assert.Equal(new ExamplePayload(7), message.PayloadAs(ExampleJson.Default.ExamplePayload));
        Assert.Matches("^msg_[0-7][0-9a-hjkmnp-tv-z]{25}$", message.Id);
        Assert.NotEqual(parent.Id, message.Id);
        Assert.Equal(parent.Id, message.CausationId);
        Assert.Equal(parent.CorrelationId, message.CorrelationId);
        Assert.Equal(result.TimestampMs, message.TimestampMs);
        Assert.False(json.TryGetProperty("metadata", out _));
        Assert.False(json.TryGetProperty("verified_agent", out _));
    }

    [Theory]
    [InlineData("true", true)]
    [InlineData("  tRUe  ", true)]
    [InlineData(" 1", true)]
    [InlineData("yes", false)]
    [InlineData(null, false)]
    public void OnlyDocumentedStdoutFlagsEnableUnwrapping(string? input, bool expected) =>
        Assert.Equal(expected, ClientOptions.ParseFlag(input));

    [Theory]
    [InlineData("true", "true")]
    [InlineData(" { \"x\": 4 } ", "{\"x\":4}")]
    [InlineData("plain text\n", "\"plain text\\n\"")]
    [InlineData("null", "null")]
    public void StdoutSupportsJsonAndPlainText(string text, string expected)
    {
        var message = EmergentMessage.Create("exec.output", new JsonObject { ["stdout"] = text });
        Assert.True(JsonElement.DeepEquals(JsonElement.Parse(expected), message.UnwrapStdout().Payload));
    }

    [Theory]
    [InlineData("")]
    [InlineData("bad..name")]
    [InlineData("uppercase.NAME")]
    [InlineData(".start")]
    [InlineData("end.")]
    [InlineData("a*")]
    [InlineData("a b")]
    public void InvalidMessagesAreRejected(string value) =>
        Assert.Throws<ArgumentException>(() => Topics.ValidateMessageType(value));

    [Theory]
    [InlineData("Alpha")]
    [InlineData("name.invalid")]
    [InlineData("2nd")]
    [InlineData("a a")]
    public void InvalidNamesAreRejected(string value) =>
        Assert.Throws<ArgumentException>(() => Topics.ValidateName(value));

    [Fact]
    public void PatternsAreTerminalAndLimitedByUtf8Bytes()
    {
        var (exact, patterns) = Topics.Partition(["timer.tick", "task-*", "*", "timer.tick"]);
        Assert.Equal(["timer.tick"], exact);
        Assert.Equal(["task-*", "*"], patterns);
        Assert.True(Topics.Matches("tim*", "timer.tick"));
        Assert.True(Topics.Matches("*", "timer.tick"));
        Assert.False(Topics.Matches("timer.*", "timer"));
        Assert.False(Topics.Matches("*.tick", "timer.tick"));
        Assert.Throws<ArgumentException>(() => Topics.Partition(["timer.tick", "a.*.b"]));
        Assert.Throws<ArgumentException>(() => Topics.Partition(["**"]));
        Assert.Throws<ArgumentException>(() => Topics.Partition([new string('é', 128) + "*"]));
        Assert.Single(Topics.Partition([new string('a', 255) + "*"]).Patterns);
    }

    [Fact]
    public void MultipleDeclaredOutputsNeedAnExplicitChoice()
    {
        var settings = new ClientOptions { SocketPath = "test", Publications = ["a", "b"] }.Resolve("handler");
        Assert.Throws<InvalidOperationException>(() => settings.Output);
        Assert.Equal("one", (settings with { Publications = ["one"] }).Output);
    }

    [Fact]
    public void VerifiedMetadataRequiresMatchingIssuerAndNonemptyStringCapabilities()
    {
        var valid = JsonElement.Parse("""
            {"verified_agent":{"uri":"agent://example.org/worker","issuer":"example.org","token_id":"id",
                "capabilities":["tools/read"],"expires_at":"2027-03-10T00:00:00Z"}}
            """);
        Assert.Equal("agent://example.org/worker", VerifiedAgent.FromMetadata(valid)?.Uri);
        var text = valid.GetRawText();
        Assert.Null(VerifiedAgent.FromMetadata(JsonElement.Parse(text.Replace("//example.org", "//other.org"))));
        Assert.Null(VerifiedAgent.FromMetadata(JsonElement.Parse(text.Replace("\"tools/read\"", "1"))));
        Assert.Null(VerifiedAgent.FromMetadata(JsonElement.Parse(text.Replace("tools/read", "tools\\nread"))));
        Assert.Null(VerifiedAgent.FromMetadata(null));
    }
}
