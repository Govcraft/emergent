import { createMessage, EmergentHandler, type EmergentMessage } from "@govcraft/emergent";
import type { Light } from "./events.ts";
import type { snapshot } from "./preview.ts";

type Totals = ReturnType<typeof snapshot>["totals"] & { revision?: number };
type Estimate = { id: string; star: string; totals: Totals };

// Keep the API clock separate from the stream revision. A busy post still needs
// a fresh snapshot to correct for deletes, missed events and upstream caching.
export class Tallies {
  private posts = new Map<string, Estimate>();
  private stream?: string;
  private index = -1;

  reset({ id, star, totals }: Estimate) {
    if (!totals || !star) return;
    const current = this.posts.get(id);
    if (current && current.totals.asOf >= totals.asOf) return;
    this.posts.set(id, { id, star, totals });
  }

  onActivity(message: EmergentMessage) {
    const { stream, stream_id, index } = message.metadata ?? {};
    if (stream !== "chunk" || typeof stream_id !== "string" || typeof index !== "number") return;
    const { lights } = message.payloadAs<{ lights: Light[] }>();
    const updates = this.advance(stream_id, index, message.timestampMs, lights);
    // Fan-out by post can exhaust the connection's publish budget in a single chunk.
    if (updates.length) return createMessage("sky.tally").causedBy(message.id).payload({ updates }).build();
  }

  advance(stream: string, index: number, at: number, lights: Light[]) {
    if (this.stream === stream && index <= this.index) return [];
    this.stream = stream;
    this.index = index;

    const changes = new Map<string, { like: number; reply: number; repost: number }>();
    for (const [kind, star] of lights) {
      if (kind === "post") continue;
      let counts = changes.get(star);
      if (!counts) changes.set(star, counts = { like: 0, reply: 0, repost: 0 });
      counts[kind]++;
    }
    const updates: Estimate[] = [];
    for (const [id, post] of this.posts) {
      const { star, totals } = post;
      // Matches the viewer's story lifetime. Pinned posts refresh their baseline.
      if (at - totals.asOf > 90000) {
        this.posts.delete(id);
        continue;
      }
      const delta = changes.get(star);
      if (!delta || at <= totals.asOf) continue;
      const next = { ...totals };
      for (const kind of ["like", "reply", "repost"] as const) {
        if (next[kind] != null) next[kind] += delta[kind];
      }
      if (next.like === totals.like && next.reply === totals.reply && next.repost === totals.repost) continue;
      next.revision = (totals.revision ?? 0) + 1;
      const update = { id, star, totals: next };
      this.posts.set(id, update);
      updates.push(update);
    }
    return updates;
  }
}

if (import.meta.main) {
  await using handler = await EmergentHandler.connect(Deno.env.get("EMERGENT_NAME")!);
  using input = await handler.subscribe("sky.preview", "sky.totals", "sky.activity");
  const tallies = new Tallies();
  for await (const message of input) {
    if (message.messageType !== "sky.activity") {
      tallies.reset(message.payloadAs<Estimate>());
      continue;
    }
    const batch = tallies.onActivity(message);
    if (batch) await handler.publishAck(batch);
  }
}
