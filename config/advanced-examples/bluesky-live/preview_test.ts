import { assertEquals } from "@std/assert";
import { snapshot } from "./preview.ts";

const post = {
  uri: "at://did:plc:post/app.bsky.feed.post/id",
  author: { handle: "example.test" },
  record: { text: "A post" },
  likeCount: 2345,
  replyCount: 0,
  repostCount: 14,
};

Deno.test("post totals preserve a reported zero and do not include excerpt or window counts", () => {
  const result = snapshot(post, 123);
  assertEquals(result.totals, { like: 2345, reply: 0, repost: 14, asOf: 123 });
  assertEquals(result.post, { handle: "example.test", text: "A post" });
});

Deno.test("unknown counts are unavailable even when other counts are known", () => {
  assertEquals(snapshot({ ...post, likeCount: undefined, replyCount: -1 }, 456).totals, {
    like: null,
    reply: null,
    repost: 14,
    asOf: 456,
  });
});

Deno.test("numeric totals are independent of filtered text and author details", () => {
  assertEquals(snapshot({ ...post, labels: [{}] }, 789), {
    totals: { like: 2345, reply: 0, repost: 14, asOf: 789 },
  });
});
