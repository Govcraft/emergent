import { createMessage, EmergentHandler } from "@govcraft/emergent";
import { postPattern, type Surge } from "./events.ts";
type Post = {
  uri: string;
  record: { text?: string; labels?: { values?: unknown[] } };
  author: { handle: string; labels?: unknown[] };
  labels?: unknown[];
};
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
  if (!post || post.labels?.length || post.author.labels?.length || post.record.labels?.values?.length) {
    return;
  }
  const text = post.record.text?.replace(/https?:\/\/\S+/gu, "").replace(/\s+/gu, " ").trim();
  return { handle: post.author.handle, text: text?.slice(0, 200) ?? "" };
}
await using handler = await EmergentHandler.connect(Deno.env.get("EMERGENT_NAME")!);
using input = await handler.subscribe("sky.breakout");
for await (const message of input) {
  const { id, uri } = message.payloadAs<Surge>();
  const post = await preview(uri).catch(() => undefined);
  await handler.publishAck(
    createMessage("sky.preview").causedBy(message.id).payload({ id, part: "preview", post }),
  );
}
