import { createMessage, EmergentHandler } from "@govcraft/emergent";
import { postKey, postPattern, type Surge } from "./events.ts";
type Post = {
  uri: string;
  likeCount?: number;
  replyCount?: number;
  repostCount?: number;
  record: { text?: string; labels?: { values?: unknown[] } };
  author: { handle: string; labels?: unknown[] };
  labels?: unknown[];
};
// A missing count is different from a reported zero. Keep the public snapshot
// separate from locally observed creates, which overlap it and exclude deletes.
export function snapshot(post: Post, asOf: number) {
  const count = (value?: number) =>
    value !== undefined && Number.isSafeInteger(value) && value >= 0 ? value : null;
  const totals = {
    like: count(post.likeCount),
    reply: count(post.replyCount),
    repost: count(post.repostCount),
    asOf,
  };
  if (post.labels?.length || post.author.labels?.length || post.record.labels?.values?.length) {
    return { totals };
  }
  const text = post.record.text?.replace(/https?:\/\/\S+/gu, "").replace(/\s+/gu, " ").trim();
  return { totals, post: { handle: post.author.handle, text: text?.slice(0, 200) ?? "" } };
}
async function preview(uri: string) {
  if (!postPattern.test(uri)) return;
  const url = new URL("https://public.api.bsky.app/xrpc/app.bsky.feed.getPosts");
  url.searchParams.set("uris", uri);
  const response = await fetch(url, { signal: AbortSignal.timeout(1800) });
  if (!response.ok) {
    await response.body?.cancel();
    return;
  }
  const { posts } = await response.json() as { posts: Post[] };
  const post = posts.find((p) => p.uri === uri);
  return post ? snapshot(post, Date.now()) : undefined;
}
if (import.meta.main) {
  await using handler = await EmergentHandler.connect(Deno.env.get("EMERGENT_NAME")!);
  using input = await handler.subscribe("sky.breakout", "sky.focused");
  for await (const message of input) {
    const { id, uri } = message.payloadAs<Surge>();
    const star = postKey(uri);
    const result = await preview(uri).catch(() => undefined);
    if (message.messageType === "sky.focused") {
      if (result) {
        await handler.publishAck(
          createMessage("sky.totals").causedBy(message.id).payload({ id, star, totals: result.totals }),
        );
      }
    } else {
      await handler.publishAck(
        createMessage("sky.preview").causedBy(message.id).payload({
          id,
          star,
          part: "preview",
          ref: message.id,
          ...result,
        }),
      );
    }
  }
}
