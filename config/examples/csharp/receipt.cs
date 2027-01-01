#:package Govcraft.Emergent@0.19.0

using Govcraft.Emergent;

await Sink.RunAsync((message, stop) =>
{
    Console.WriteLine(message.Payload.GetRawText());
    return Task.CompletedTask;
});
