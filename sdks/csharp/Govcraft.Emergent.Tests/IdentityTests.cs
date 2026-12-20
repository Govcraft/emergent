using System.Text;
using System.Text.Json.Nodes;

namespace Govcraft.Emergent.Tests;

public sealed class IdentityTests
{
    private const string Audience = "emergent:test";
    private const string Token = "test-only-token";
    private static readonly string Nonce = new('a', 64);

    private static JsonObject Challenge(string nonce) => new()
    {
        ["payload"] = new JsonObject { ["name"] = "test", ["audience"] = Audience, ["challenge"] = nonce }
    };

    [Fact]
    public async Task AuthenticationBindsTheSignatureToThisConnection()
    {
        using var engine = new EngineListener();
        await using var client = await Source.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        var login = client.AuthenticateAgentAsync(Audience, Token, (bytes, _) =>
        {
            Assert.Equal($"emergent-agent-v1\ntest\n{Audience}\n{Nonce}\n{Token}", Encoding.UTF8.GetString(bytes.Span));
            return ValueTask.FromResult(Enumerable.Repeat((byte)0xab, 64).ToArray());
        });
        var challenge = await peer.ReceiveAsync();
        Assert.Equal("AgentChallenge", challenge.Text("message_type"));
        Assert.Equal(Audience, challenge.Field("payload").Text("audience"));
        Assert.DoesNotContain(Token, challenge.GetRawText());
        await peer.ReplyAsync(challenge, Challenge(Nonce));
        var proof = await peer.ReceiveAsync();
        Assert.Equal("AgentAuthenticate", proof.Text("message_type"));
        Assert.Equal(Token, proof.Field("payload").Text("token"));
        Assert.Equal(string.Concat(Enumerable.Repeat("ab", 64)), proof.Field("payload").Text("signature"));
        await peer.ReplyAsync(proof, JsonNode.Parse("""
            {"payload":{"verified_agent":{"uri":"agent://example.org/worker","issuer":"example.org",
                "capabilities":["tools/read"],"token_id":"id","expires_at":"2027-03-10T00:00:00Z"}}}
            """)!.AsObject());
        var verified = await login;
        Assert.Equal("id", verified.TokenId);
        Assert.Equal(["tools/read"], verified.Capabilities);
    }

    [Fact]
    public async Task MalformedNonceNeverReachesSigner()
    {
        using var engine = new EngineListener();
        await using var client = await Sink.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        var login = client.AuthenticateAgentAsync(Audience, Token, (_, _) => throw new InvalidOperationException("unexpected signing"));
        await peer.ReplyAsync(await peer.ReceiveAsync(), Challenge(new string('F', 64)));
        await Assert.ThrowsAsync<InvalidDataException>(() => login);
    }

    [Fact]
    public async Task AuthenticationErrorsNeverEchoCredentials()
    {
        using var engine = new EngineListener();
        await using var client = await Handler.ConnectAsync(engine.Options);
        using var peer = await engine.AcceptAsync();
        var login = client.AuthenticateAgentAsync(Audience, Token, (_, _) => ValueTask.FromResult(new byte[64]));
        await peer.ReplyAsync(await peer.ReceiveAsync(), Challenge(Nonce));
        await peer.RejectAsync(await peer.ReceiveAsync(), $"Refused: {Token}");
        var denial = await Assert.ThrowsAsync<BrokerException>(() => login);
        Assert.DoesNotContain(Token, denial.ToString());
    }
}
