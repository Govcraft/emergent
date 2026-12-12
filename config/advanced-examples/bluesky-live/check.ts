import { createMessage, EmergentHandler } from "@govcraft/emergent";
import type { Surge } from "./events.ts";
import { measure, openStore } from "./store.ts";
await using handler = await EmergentHandler.connect(Deno.env.get("EMERGENT_NAME")!);
using input = await handler.subscribe("sky.elapsed");
const db = openStore();
for await (const message of input) {
  const hit = message.payloadAs<Surge>();
  let after = null;
  try {
    after = measure(db, hit);
  } catch (error) {
    console.warn("Missing follow-up", error);
  }
  const verdict = after === null
    ? "Incomplete"
    : after > hit.during
    ? "Grew"
    : after === hit.during
    ? "Held steady"
    : "Slowed";
  await handler.publishAck(
    createMessage("sky.checked").causedBy(message.id).payload({ id: hit.id, after, verdict }),
  );
}
