import { createMessage, EmergentHandler, type StreamPublisher, StreamSubscriber } from "@govcraft/emergent";
import { type Batch, counts, type Light } from "./events.ts";
await using handler = await EmergentHandler.connect(Deno.env.get("EMERGENT_NAME")!);
using input = await handler.subscribe("jet.frame");
let active: { id: string; out: StreamPublisher } | undefined;
for await (const event of new StreamSubscriber(input, 15000)) {
  if (event.kind === "start") {
    if (active) await active.out.interrupt("replaced");
    active = { id: event.streamId, out: await handler.openStream("sky.activity", event.message) };
  } else if (event.streamId === active?.id) {
    if (event.kind === "chunk") {
      const lights: Light[] = [];
      const totals = counts(event.message.payloadAs<Batch>(), lights);
      await active.out.chunk({ ...totals, lights });
    } else {
      if (event.kind === "end" && !event.error) await active.out.close();
      else await active.out.interrupt(event.kind);
      active = undefined;
      if (event.kind === "timeout" || event.kind === "gap") {
        await handler.publishAck(createMessage("sky.silent").payload({ reason: event.kind }));
      }
    }
  }
}
