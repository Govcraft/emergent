import { assert, assertEquals, assertNotEquals } from "@std/assert";
import { counts, type Frame, type Light, postKey } from "./events.ts";
import { Field } from "./galaxy.js";
const did = "did:plc:original";
const uri = "at://" + did + "/app.bsky.feed.post/first";
const post: Frame = {
  did,
  commit: { operation: "create", collection: "app.bsky.feed.post", rkey: "first", record: {} },
};
const reply: Frame = {
  did: "did:plc:reader",
  commit: {
    operation: "create",
    collection: "app.bsky.feed.post",
    rkey: "second",
    record: { reply: { parent: { uri } } },
  },
};
function react(kind: string): Frame {
  return {
    did: "did:plc:reader",
    commit: { operation: "create", collection: "app.bsky.feed." + kind, record: { subject: { uri } } },
  };
}
Deno.test("a post and all of its reactions use the same key without exposing actors", () => {
  const lights: Light[] = [];
  const totals = counts({ frames: [post, react("like"), reply, react("repost")] }, lights);
  assertEquals(totals, { post: 1, reply: 1, repost: 1, like: 1 });
  const key = postKey(uri);
  const other = postKey("at://did:plc:reader/app.bsky.feed.post/second");
  assertNotEquals(key, other);
  assertEquals(lights, [["post", key], ["like", key], ["post", other], ["reply", key], ["repost", key]]);
  assert(!JSON.stringify(lights).includes("did:"));
});
Deno.test("stars can enter through an older post's reaction and survive a late history response", () => {
  const sky = new Field(), key = postKey(uri);
  sky.add([["like", key]], 23000);
  sky.add([["post", key], ["like", key], ["reply", key]], 0);
  const star = sky.stars.get(key)!;
  assertEquals(star.last, 23000);
  assertEquals(star.flash, 23000);
  assertEquals(star.first, 0);
  assertEquals(star.like, 2);
  assertEquals(star.moons.length, 1);
  sky.prune(47000, key);
  assert(sky.stars.has(key));
  assertEquals(star.reactions.length, 0);
  sky.prune(47000, null);
  assertEquals(sky.stars.size, 0);
});
Deno.test("each interaction remains counted even when many simultaneous effects share a star", () => {
  const sky = new Field(), key = postKey(uri);
  for (let t = 0; t < 40; t++) sky.add([["reply", key], ["repost", key]], t);
  const star = sky.stars.get(key)!;
  assertEquals(star.reply, 40);
  assertEquals(star.repost, 40);
  assertEquals(star.moons.length, 8);
  assertEquals(star.pulses.length, 5);
  sky.prune(20020, null);
  assertEquals(star.reactions.length, 40);
});

Deno.test("late map history cannot replace a live position, color or pull", () => {
  const sky = new Field(), key = postKey(uri);
  sky.layout({ at: 1000, stars: [[key, .02, .91, "", 0, .29, "steady", null, 980]] });
  sky.layout({ at: 2000, stars: [[key, .93, .1, "Music", .7, .8, "rising", "anchor", 1720]] });
  sky.layout({ at: 1500, stars: [[key, .02, .91, "", .1, .4, "cooling", null, 1300]] });
  const s = sky.stars.get(key)!;
  assertEquals([s.x, s.y, s.last], [.93, .1, 1720]);
  assertEquals(s.map, {
    at: 2000,
    x: .93,
    y: .1,
    topic: "Music",
    size: .7,
    light: .8,
    color: "rising",
    parent: "anchor",
  });
});
