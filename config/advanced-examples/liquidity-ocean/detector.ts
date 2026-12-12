import { createMessage, EmergentHandler, StreamSubscriber } from "@govcraft/emergent";
import type { Market, Venue } from "./book.ts";

export type Depth = ReturnType<Market["update"]>;
export type Wall = {
  asset: string;
  venue: Venue;
  side: "bid" | "ask";
  price: number;
  before: number;
  after: number;
  at: number;
  stream: string;
  index: number;
};

const minimum: Record<string, number> = { BTC: 150_000, ETH: 100_000, SOL: 75_000 };
type Seen = { since: number; usd: number };

export class Detector {
  private tracked = new Map<string, Map<string, Seen>>();
  private last = new Map<string, number>();
  private start?: number;

  observe({ venue, markets }: Depth, at: number, stream: string, index: number) {
    this.start ??= at;
    const hits: Wall[] = [];
    for (const { asset, levels } of markets) {
      const previous = this.tracked.get(asset);
      const current = new Map<string, Seen>();
      let hit: Wall | undefined;
      for (const [side, price, usd] of levels) {
        const key = side + price;
        const prior = previous?.get(key);
        if (usd >= minimum[asset]) {
          current.set(key, { since: prior?.since ?? at, usd });
        }
        if (!prior || at - prior.since < 500 || usd > prior.usd * .25 || prior.usd - usd < minimum[asset]) {
          continue;
        }
        if (!hit || prior.usd - usd > hit.before - hit.after) {
          hit = { asset, venue, side, price, before: prior.usd, after: usd, at, stream, index };
        }
      }
      this.tracked.set(asset, current);
      if (hit && at - this.start >= 11000 && at - (this.last.get(asset) ?? -Infinity) >= 30000) {
        hits.push(hit);
        this.last.set(asset, at);
      }
    }
    return hits;
  }
}

if (import.meta.main) {
  await using handler = await EmergentHandler.connect(Deno.env.get("EMERGENT_NAME")!);
  using input = await handler.subscribe("ocean.depth");
  const detectors = new Map<string, Detector>();
  for await (const event of new StreamSubscriber(input, 15000)) {
    const { streamId } = event;
    if (event.kind === "start") detectors.set(streamId, new Detector());
    else if (event.kind === "chunk") {
      const { message, index } = event;
      const detector = detectors.get(streamId) ?? new Detector();
      detectors.set(streamId, detector);
      for (const wall of detector.observe(message.payloadAs<Depth>(), message.timestampMs, streamId, index)) {
        const alarm = createMessage("ocean.wall").causedBy(message.id).payload(wall);
        if (message.correlationId) alarm.correlatedWith(message.correlationId);
        await handler.publishAck(alarm);
      }
    } else detectors.delete(streamId);
  }
}
