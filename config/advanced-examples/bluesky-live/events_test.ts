import { assertEquals } from "@std/assert";
import { Audience, counts, type Frame, type Surge } from "./events.ts";
import { follow } from "./store.ts";

const uri = "at://did:plc:abc/app.bsky.feed.post/abc123";
function event(did: string, kind = "like", target = uri): Frame {
  return {
    did,
    commit: {
      operation: "create",
      collection: "app.bsky.feed." + (kind === "reply" ? "post" : kind),
      record: kind === "reply" ? { reply: { parent: { uri: target } } } : { subject: { uri: target } },
    },
  };
}
const accounts = (n: number) => Array.from({ length: n }, (_, i) => event("did:plc:" + i));
Deno.test("four exclusive action lanes ignore identity, deletes and edits", () => {
  const frames = ["post", "reply", "repost", "like"].map((k) => event("a", k));
  frames.push({}, { did: "b", commit: { operation: "delete", collection: "app.bsky.feed.post" } }, {
    did: "b",
    commit: { operation: "update", collection: "app.bsky.feed.post", record: {} },
  });
  assertEquals(counts({ frames }), { post: 1, reply: 1, repost: 1, like: 1 });
});
Deno.test("an account counts once per window regardless of reaction kind", () => {
  const a = new Audience();
  a.add({ frames: accounts(90) }, 0);
  a.add({ frames: accounts(2) }, 10000);
  const frames = [
    ...accounts(4),
    event("did:plc:1", "reply"),
    event("did:plc:1", "repost"),
    event("b", "like", uri + "2"),
  ];
  assertEquals(a.add({ frames }, 20000), []);
  assertEquals(a.add({ frames: [event("did:plc:4", "reply")] }, 24000), [{ uri, before: 2, during: 5 }]);
});
Deno.test("requires two complete windows, five accounts and at least a doubling", () => {
  for (const [first, second, expected] of [[1, 4, 0], [3, 5, 0], [3, 6, 1], [0, 8, 1]]) {
    const a = new Audience();
    a.add({ frames: [] }, 0);
    assertEquals(a.add({ frames: accounts(first) }, 10000), []);
    const hits = a.add({ frames: accounts(second) }, 20000);
    assertEquals(hits.length, expected);
    if (expected) assertEquals(hits[0], { uri, before: first, during: second });
  }
});
Deno.test("stored frames must cover the full next window in the same stream", () => {
  const hit: Surge = {
    id: "case",
    uri,
    stream: "original",
    at: 20000,
    index: 4,
    part: "counts",
    before: 2,
    during: 7,
  };
  const row = (index: number, at: number, frames: Frame[], stream = "original") => ({
    metadata_json: JSON.stringify({ index, stream_id: stream, stream: "chunk" }),
    timestamp_ms: at,
    payload_json: JSON.stringify({ frames }),
  });
  const rows = [
    row(4, 20000, accounts(8)),
    row(5, 20500, accounts(3)),
    row(6, 21000, accounts(9), "other"),
    row(6, 30000, [event("did:plc:2", "repost"), event("new", "reply")]),
    row(7, 30120, accounts(9)),
  ];
  assertEquals(follow(rows, hit), 4);
  assertEquals(follow(rows.slice(0, -1), hit), null);
  assertEquals(follow(rows.filter((r) => r.timestamp_ms !== 20500), hit), null);
  assertEquals(follow([row(5, 25000, []), row(6, 30100, [])], hit), 0);
});

Deno.test("the crossing chunk fires once and a drop below the threshold re-arms the post", () => {
  const a = new Audience();
  a.add({ frames: [] }, 0);
  assertEquals(a.add({ frames: accounts(4) }, 20000), []);
  assertEquals(a.add({ frames: [event("fifth")] }, 20080), [{ uri, before: 0, during: 5 }]);
  assertEquals(a.add({ frames: [event("sixth")] }, 20160), []);
  assertEquals(a.add({ frames: [event("seventh")] }, 25000), []);
  // Four reactions move to the prior window. Three remain, so eight are now required.
  assertEquals(a.add({ frames: [] }, 30000), []);
  assertEquals(a.add({ frames: accounts(5) }, 30040), [{ uri, before: 4, during: 8 }]);
});

Deno.test("an expiring baseline can trigger a crossing without another reaction to that post", () => {
  const a = new Audience();
  a.add({ frames: [] }, 0);
  a.add({ frames: [event("first")] }, 80);
  a.add({ frames: accounts(2) }, 10000);
  assertEquals(a.add({ frames: accounts(5) }, 20000), []);
  assertEquals(a.add({ frames: [event("other", "like", uri + "2")] }, 20080), [
    { uri, before: 2, during: 5 },
  ]);
});

Deno.test("moving an older reaction leaves the same account's newer reaction in the current window", () => {
  const a = new Audience();
  a.add({ frames: [] }, 0);
  a.add({ frames: [event("did:plc:0")] }, 10080);
  a.add({ frames: accounts(4) }, 20000);
  assertEquals(a.add({ frames: [event("fifth")] }, 20080), [{ uri, before: 1, during: 5 }]);
});

Deno.test("warm-up retains qualifying posts and emits every simultaneous crossing", () => {
  const a = new Audience();
  const targets = [uri, uri + "2", uri + "3"];
  const frames = targets.flatMap((target) => accounts(5).map((f) => event(f.did!, "like", target)));
  a.add({ frames: [] }, 0);
  assertEquals(a.add({ frames }, 19920), []);
  assertEquals(a.add({ frames: [] }, 20000), targets.map((uri) => ({ uri, before: 0, during: 5 })));
  assertEquals(a.add({ frames }, 20080), []);
  assertEquals(a.add({ frames: [] }, 40080), []);
  assertEquals(a.add({ frames: accounts(5) }, 40160), [{ uri, before: 0, during: 5 }]);
});
