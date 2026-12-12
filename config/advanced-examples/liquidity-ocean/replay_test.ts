import { assert, assertEquals } from "@std/assert";
import { Market } from "./book.ts";
import { Detector, type Wall } from "./detector.ts";
import { extract } from "./archive.ts";
import { Clips } from "./player.js";

const snapshot = {
  type: "snapshot",
  product_id: "BTC-USD",
  bids: [["9999.9", "30"], ["9999.8", "1"]],
  asks: [["10000.1", "1"]],
};
const change = (quantity: string) => ({
  type: "l2update",
  product_id: "BTC-USD",
  changes: [["buy", "9999.9", quantity]],
});

Deno.test("an explicit drop at a fixed price survives the reporting floor for one sample", () => {
  const market = new Market("coinbase");
  const detector = new Detector();
  const observe = (time: number, qty: string) =>
    detector.observe(market.update([change(qty)]), time, "A", time);
  detector.observe(market.update([snapshot]), 0, "A", 0);
  assertEquals(observe(11000, "29"), []);
  const [hit] = observe(11500, "1");
  assertEquals(hit, {
    price: 9999.9,
    side: "bid",
    before: 289997,
    after: 10000,
    at: 11500,
    venue: "coinbase",
    asset: "BTC",
    stream: "A",
    index: 11500,
  });
  assertEquals(market.update([change("1")]).markets[0].levels, []);
  assertEquals(observe(12500, "30"), []);
  assertEquals(observe(14500, "0"), []); // cooldown
  assertEquals(observe(45000, "30"), []);
  assertEquals(observe(45040, "0"), []); // brief quote
});
Deno.test("a price that leaves the visible window cannot trigger a drop", () => {
  const market = new Market("coinbase"), detector = new Detector();
  detector.observe(market.update([snapshot]), 0, "A", 0);
  const shifted = market.update([{
    type: "l2update",
    product_id: "BTC-USD",
    changes: [["sell", "10000.1", "0"], ["sell", "10070", "1"]],
  }]);
  assertEquals(shifted.markets[0].levels, []);
  assertEquals(detector.observe(shifted, 12000, "A", 1), []);
});
Deno.test("archive requires continuous venue chunks, the trigger and both ends of the recording", () => {
  const market = new Market("coinbase");
  const wall: Wall = {
    venue: "coinbase",
    asset: "BTC",
    at: 13000,
    index: 3,
    stream: "A",
    before: 299997,
    after: 0,
    price: 9999.9,
    side: "bid",
  };
  const rows = [-11000, -10010, -600, 0, 1980].map((t, index) => ({
    timestamp_ms: wall.at + t,
    metadata_json: JSON.stringify({ stream_id: "A", stream: "chunk", index }),
    payload_json: JSON.stringify(market.update([index === 0 ? snapshot : change(t < 0 ? "30" : "0")])),
  }));
  const clip = extract(rows, wall);
  assert(clip);
  assertEquals(clip.map((f) => [f.t, f.value]), [[-10010, 299997], [-600, 299997], [0, 0], [1980, null]]);
  assertEquals(extract(rows.slice(2), wall), undefined);
  assertEquals(extract(rows.slice(0, -1), wall), undefined);
  assertEquals(extract(rows.filter((_, i) => i !== 2), wall), undefined);
  assertEquals(extract(rows, { ...wall, index: 2 }), undefined);
});
Deno.test("only a complete, uninterrupted stream can reach the player", () => {
  const clips = new Clips();
  const push = (kind: string, index: number, error?: string) =>
    clips.push({ kind, index, id: "A", error }, { wall: {}, frames: [index] });
  push("start", 0);
  push("chunk", 2);
  assertEquals(push("end", 3), undefined);
  push("start", 0);
  push("chunk", 1);
  assertEquals(push("end", 2, "interrupted"), undefined);
  push("start", 0);
  push("chunk", 1);
  push("gap", 2);
  assertEquals(push("end", 2), undefined);
  push("start", 0);
  push("chunk", 1);
  push("chunk", 2);
  assertEquals(push("end", 3)?.frames, [1, 2]);
  assertEquals(clips.pending.size, 0);
});
