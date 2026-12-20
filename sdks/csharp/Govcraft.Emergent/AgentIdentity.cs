using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Govcraft.Emergent;

/// <summary>Identity verified by the connected engine. Imported JSON is not evidence of identity.</summary>
public sealed record VerifiedAgent(string Uri, string Issuer, IReadOnlyList<string> Capabilities,
    string TokenId, string ExpiresAt)
{
    internal static bool Valid(string? value) => !string.IsNullOrWhiteSpace(value) && !value.Any(char.IsControl);

    /// <summary>Read the identity attached by a trusted engine. This does not verify imported data.</summary>
    public static VerifiedAgent? FromMetadata(JsonElement? metadata)
    {
        var agent = metadata.GetValueOrDefault().Field("verified_agent");
        var uri = agent.Text("uri");
        var issuer = agent.Text("issuer");
        var id = agent.Text("token_id");
        var expiry = agent.Text("expires_at");
        var caps = agent.Field("capabilities");
        string prefix = $"agent://{issuer}/";
        if (!Valid(issuer) || issuer!.Contains('/') || uri == null || !uri.StartsWith(prefix, StringComparison.Ordinal)
            || !Valid(uri[prefix.Length..]) || !Valid(id) || !Valid(expiry) || caps.ValueKind != JsonValueKind.Array)
            return null;
        var capabilities = caps.Strings();
        if (capabilities.Length == 0 || capabilities.Length != caps.GetArrayLength() || !capabilities.All(Valid))
            return null;
        return new VerifiedAgent(uri, issuer, capabilities, id!, expiry!);
    }
}

/// <summary>Sign the supplied transcript using the agent's Ed25519 key and return the 64-byte signature.</summary>
public delegate ValueTask<byte[]> AgentSigner(ReadOnlyMemory<byte> transcript, CancellationToken cancellationToken);

internal sealed partial class Connection
{
    private async Task<JsonElement> AgentRequestAsync(string type, JsonObject data, CancellationToken token)
    {
        try
        {
            var reply = await RequestAsync(FrameType.Request, Envelope(type, data), token).ConfigureAwait(false);
            var payload = reply.Field("payload");
            if (payload.ValueKind == JsonValueKind.Object && !payload.TryGetProperty("error", out _)
                && string.IsNullOrEmpty(reply.Text("error")) && string.IsNullOrEmpty(reply.Text("error_code")))
                return payload;
        }
        catch (BrokerException)
        {
            // Never expose an untrusted peer's text. It could contain the token.
        }
        throw new BrokerException("Agent authentication refused.", "AUTHENTICATION_FAILED");
    }

    internal async Task<VerifiedAgent> AuthenticateAgentAsync(string audience, string token, AgentSigner signer,
        CancellationToken cancellationToken)
    {
        ArgumentNullException.ThrowIfNull(signer);
        if (!VerifiedAgent.Valid(audience) || !VerifiedAgent.Valid(token))
            throw new ArgumentException("Invalid agent audience or token.");
        using var deadline = Deadline(cancellationToken);
        try
        {
            var challenge = await AgentRequestAsync("AgentChallenge", new JsonObject
            {
                ["name"] = Settings.Name,
                ["audience"] = audience
            }, deadline.Token).ConfigureAwait(false);
            string? nonce = challenge.Text("challenge");
            if (challenge.Text("name") != Settings.Name || challenge.Text("audience") != audience
                || nonce is not { Length: 64 } || !nonce.All(char.IsAsciiHexDigitLower))
                throw new InvalidDataException("Invalid agent challenge.");

            var transcript = Encoding.UTF8.GetBytes($"emergent-agent-v1\n{Settings.Name}\n{audience}\n{nonce}\n{token}");
            var signature = await signer(transcript, deadline.Token).AsTask().WaitAsync(deadline.Token).ConfigureAwait(false);
            if (signature is not { Length: 64 })
                throw new InvalidDataException("Expected a 64-byte Ed25519 signature.");

            var result = await AgentRequestAsync("AgentAuthenticate", new JsonObject
            {
                ["token"] = token,
                ["signature"] = Convert.ToHexStringLower(signature)
            }, deadline.Token).ConfigureAwait(false);
            return VerifiedAgent.FromMetadata(result) ?? throw new InvalidDataException("Invalid agent authentication response.");
        }
        catch (OperationCanceledException)
        {
            throw Cancellation(cancellationToken);
        }
    }
}
