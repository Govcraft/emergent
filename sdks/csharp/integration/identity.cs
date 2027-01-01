#:package Govcraft.Emergent@0.18.1
#:package NSec.Cryptography@26.4.0

using Govcraft.Emergent;
using NSec.Cryptography;
using System.Text.Json.Nodes;

// The test creates temporary credentials for this connection only.
var token = File.ReadAllText("assistant.token").Trim();
var algorithm = SignatureAlgorithm.Ed25519;
using var key = Key.Import(algorithm, Convert.FromHexString(File.ReadAllText("assistant.key").Trim()), KeyBlobFormat.RawPrivateKey);

await using var client = await Handler.ConnectAsync();
var identity = await client.AuthenticateAgentAsync("emergent:test", token,
    (transcript, _) => ValueTask.FromResult(algorithm.Sign(key, transcript.Span)));

var events = await client.SubscribeAsync();
await client.PublishAsync("action.proposed", new JsonObject { ["action"] = "test" });
await foreach (var message in events)
{
    if (message.VerifiedAgent?.Uri != identity.Uri)
        throw new InvalidDataException("The engine did not attach the authenticated identity.");
    Console.WriteLine("Verified " + identity.Uri);
    break;
}
