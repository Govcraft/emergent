/** One stateful projection per venue. A stream gap invalidates incremental depth. */
import { createMessage, EmergentHandler, type StreamPublisher, StreamSubscriber } from "@govcraft/emergent";
import { type Frame, Market } from "./book.ts";
const venue = Deno.args[0];
if (venue !== "kraken" && venue !== "coinbase") {
  throw new Error("Expected a venue");
}
await using handler = await EmergentHandler.connect(
  Deno.env.get("EMERGENT_NAME")!,
);
using input = await handler.subscribe([venue + ".frame"]);
let active: { id: string; market: Market; output: StreamPublisher } | undefined;
async function reset(reason: string) {
  const old = active;
  active = undefined;
  if (old) await old.output.interrupt(reason);
  await handler.publishAck(
    createMessage(venue + ".desynced").payload({ reason }),
  );
}
for await (const event of new StreamSubscriber(input, 15000)) {
  if (event.kind === "start") {
    if (active) await active.output.interrupt("replaced");
    active = {
      id: event.streamId,
      market: new Market(venue),
      output: await handler.openStream("ocean.depth", event.message),
    };
  } else if (
    event.kind === "gap" && (!active || active.id === event.streamId)
  ) {
    await reset("Missing input frame " + event.expected);
  } else if (active?.id === event.streamId) {
    if (event.kind === "timeout") await reset("No data for 15 seconds");
    else if (event.kind === "end") {
      if (event.error) await active.output.interrupt(event.error);
      else await active.output.close();
      active = undefined;
    } else if (event.kind === "chunk") {
      try {
        const { frames } = event.message.payloadAs<{ frames: Frame[] }>();
        await active.output.chunk(active.market.update(frames));
      } catch (error) {
        await reset(String(error));
      }
    }
  }
}
