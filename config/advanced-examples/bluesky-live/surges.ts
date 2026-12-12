import { createMessage, EmergentHandler, StreamSubscriber } from "@govcraft/emergent";
import { Audience, type Batch, postKey, type Surge } from "./events.ts";
await using handler = await EmergentHandler.connect(Deno.env.get("EMERGENT_NAME")!);
using input = await handler.subscribe("jet.frame");
let audience = new Audience();
for await (const event of new StreamSubscriber(input, 15000)) {
  if (event.kind !== "chunk") {
    audience = new Audience();
    continue;
  }
  const { message, index, streamId } = event;
  const at = message.timestampMs;
  for (const hit of audience.add(message.payloadAs<Batch>(), at)) {
    const surge: Surge = {
      ...hit,
      star: postKey(hit.uri),
      part: "counts",
      id: crypto.randomUUID(),
      at,
      index,
      stream: streamId,
    };
    await handler.publishAck(
      createMessage("sky.surge").causedBy(message.id).correlatedWith(message.correlationId!).payload(surge),
    );
  }
}
