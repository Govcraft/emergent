using System.Buffers.Binary;
using System.Text;
using System.Text.Json;

namespace Govcraft.Emergent.Tests;

public sealed class ProtocolTests
{
    [Fact]
    public async Task MessagePackFrameMatchesActonV2AndPreservesNumbers()
    {
        var value = JsonElement.Parse("""
            {"key":"秤📦","min":-9223372036854775808,"max":18446744073709551615,
             "fraction":-0.000001,"list":[false,true,null,{},[1]],"empty":""}
            """);
        var frame = Protocol.Encode(FrameType.SubscribePatterns, value);
        Assert.Equal(frame.Length - 7, BinaryPrimitives.ReadInt32BigEndian(frame));
        Assert.Equal(new byte[] { 2, 10, 2 }, frame[4..7]);
        await using var input = new SingleByteStream(frame);
        var received = await Protocol.ReadAsync(input, default);
        Assert.Equal(FrameType.SubscribePatterns, received.Type);
        Assert.True(JsonElement.DeepEquals(value, received.Body));
    }

    [Fact]
    public async Task FixedMessagePackBytesDecodeIndependentlyOfTheWriter()
    {
        // fixmap(1), fixstr("ok"), true. This also checks the framing constants.
        byte[] wire = [0, 0, 0, 5, 2, 2, 2, 0x81, 0xa2, 0x6f, 0x6b, 0xc3];
        var result = await Protocol.ReadAsync(new MemoryStream(wire), default);
        Assert.Equal(FrameType.Response, result.Type);
        Assert.True(result.Body.GetProperty("ok").GetBoolean());
        Assert.Equal(wire, Protocol.Encode(FrameType.Response, result.Body));
    }

    [Fact]
    public async Task InvalidBodiesNeverDesynchronizeTheNextFrame()
    {
        using var input = new MemoryStream();
        foreach (byte[] malformed in new byte[][]
        {
            [0xc1], [0x81, 0xc0, 0x00], [0x81, 0xa1], [0x80, 0x80],
            [0xdd, 0xff, 0xff, 0xff, 0xff], [0xca, 0x7f, 0x80, 0, 0],
            [.. Enumerable.Repeat((byte)0x91, 100), 0xc0]
        })
        {
            input.Write([0, 0, 0, (byte)malformed.Length, 2, 5, 2]);
            input.Write(malformed);
        }
        input.Write([0, 0, 0, 1, 2, 5, 1, (byte)'{']);
        input.Write([0, 0, 0, 1, 2, 5, 0xff, 0]);
        input.Write([0, 0, 0, 2, 2, 3, 1, (byte)'{', (byte)'}']);
        input.Position = 0;
        var frame = await Protocol.ReadAsync(input, default);
        Assert.Equal(FrameType.Error, frame.Type);
        Assert.Equal("{}", frame.Body.GetRawText());
        Assert.Equal(input.Length, input.Position);
    }

    [Theory]
    [InlineData(16777217, 2)]
    [InlineData(-1, 2)]
    [InlineData(16, 1)]
    public async Task BogusFramingFailsBeforeReadingTheBody(int length, byte version)
    {
        byte[] bytes = [0, 0, 0, 0, version, 2, 2];
        BinaryPrimitives.WriteInt32BigEndian(bytes, length);
        await Assert.ThrowsAsync<InvalidDataException>(() => Protocol.ReadAsync(new MemoryStream(bytes), default).AsTask());
    }

    [Fact]
    public async Task TruncatedFramesSignalDisconnect()
    {
        using var stream = new MemoryStream([0, 0, 0, 4, 2, 2, 2, 0x80]);
        await Assert.ThrowsAsync<EndOfStreamException>(() => Protocol.ReadAsync(stream, default).AsTask());
    }

    [Fact]
    public void RejectsOversizedOutgoingFrames()
    {
        var payload = JsonElement.Parse(Encoding.UTF8.GetBytes("\"" + new string('x', Protocol.MaxPayload) + "\""));
        Assert.Throws<ArgumentException>(() => Protocol.Encode(FrameType.Request, payload));
    }

    private sealed class SingleByteStream(byte[] buffer) : MemoryStream(buffer)
    {
        public override ValueTask<int> ReadAsync(Memory<byte> destination, CancellationToken cancellationToken = default) =>
            base.ReadAsync(destination[..1], cancellationToken);
    }
}
