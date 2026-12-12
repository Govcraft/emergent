import type { Light } from "./events.ts";
import { createMessage } from "@govcraft/emergent";
import { assert, assertEquals } from "@std/assert";
import { Tallies } from "./tally.ts";

const snapshot = {
  id: "burst",
  star: "a",
  totals: { like: 10, reply: 0, repost: 2, asOf: 1000 },
};

Deno.test("each post gets one cumulative update per chunk, independently of the last 20 seconds", () => {
  const t = new Tallies();
  t.reset(snapshot);
  t.reset({ ...snapshot, id: "other", star: "b" });
  assertEquals(t.advance("s", 1, 1000, [["like", "a"]]), []);
  const lights: Light[] = [["like", "a"], ["like", "a"], ["reply", "b"], ["post", "b"], ["repost", "a"]];
  const first = t.advance("s", 2, 1100, lights);
  assertEquals(first.map((p) => p.totals), [
    { like: 12, reply: 0, repost: 3, asOf: 1000, revision: 1 },
    { like: 10, reply: 1, repost: 2, asOf: 1000, revision: 1 },
  ]);
  assertEquals(t.advance("s", 2, 1100, [["like", "a"]]), []);
  assertEquals(t.advance("s", 3, 24000, [["like", "a"]])[0].totals.like, 13);
  assertEquals(first[0].totals.like, 12);
});

Deno.test("a new Bluesky snapshot replaces estimates and late snapshots cannot roll it back", () => {
  const t = new Tallies();
  t.reset(snapshot);
  t.advance("old", 15, 22000, [["like", "a"]]);
  t.reset({ ...snapshot, totals: { like: 8, reply: null, repost: 3, asOf: 32000 } });
  t.reset(snapshot);
  assertEquals(t.advance("new", 1, 32001, [["reply", "a"]]), []);
  const [hit] = t.advance("new", 2, 32100, [["like", "a"], ["reply", "a"]]);
  assertEquals(hit.totals, { like: 9, reply: null, repost: 3, asOf: 32000, revision: 1 });
});

Deno.test("stale posts expire and pinned posts resume from fresh totals", () => {
  const t = new Tallies();
  t.reset(snapshot);
  assertEquals(t.advance("s", 1, 92000, [["like", "a"]]), []);
  t.reset({ ...snapshot, totals: { ...snapshot.totals, asOf: 93000 } });
  assertEquals(t.advance("s", 2, 94000, [["like", "a"]])[0].totals.like, 11);
});

Deno.test("a busy chunk produces one acknowledged batch with every changed post", () => {
  const t = new Tallies();
  const lights: Light[] = Array.from({ length: 200 }, (_, i) => ["like", String(i)]);
  const chunk = (index: number, lights: Light[]) =>
    createMessage("sky.activity").metadata({ stream: "chunk", stream_id: "s", index }).payload({ lights })
      .build();
  const msg = chunk(1, lights);
  for (const [, star] of lights) {
    t.reset({ id: star, star, totals: { ...snapshot.totals, asOf: msg.timestampMs - 1 } });
  }
  const batch = t.onActivity(msg);
  assert(batch);
  assertEquals(batch.messageType, "sky.tally");
  assertEquals(batch.causationId, msg.id);
  const { updates } = batch.payloadAs<{ updates: (typeof snapshot)[] }>();
  assertEquals(updates.map((u) => [u.star, u.totals.like]), lights.map(([, star]) => [star, 11]));
  assertEquals(t.onActivity(msg), undefined);
  assertEquals(t.onActivity(chunk(2, [["like", "untracked"]])), undefined);
});
