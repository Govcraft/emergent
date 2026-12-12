import { EmergentHandler } from "@govcraft/emergent";
import { archive, clip } from "./archive.ts";
import type { Wall } from "./detector.ts";

await using handler = await EmergentHandler.connect(Deno.env.get("EMERGENT_NAME")!);
using input = await handler.subscribe("ocean.wall");
const db = archive();
for await (const alarm of input) {
  const wall = alarm.payloadAs<Wall>();
  // Wait for the two seconds after the event to reach the event store.
  await new Promise((resolve) => setTimeout(resolve, Math.max(0, wall.at + 2300 - Date.now())));
  try {
    const frames = clip(db, wall);
    if (!frames) {
      console.warn("Skipping incomplete clip", alarm.id);
      continue;
    }
    await using output = await handler.openStream("ocean.replay", alarm);
    for (let i = 0; i < frames.length; i += 20) {
      await output.chunk({ wall, frames: frames.slice(i, i + 20) });
    }
    await output.close();
  } catch (error) {
    console.error("Could not replay", alarm.id, error);
  }
}
