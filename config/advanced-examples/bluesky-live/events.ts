import { createHash } from "node:crypto";
type Ref = { uri?: string };
export type Frame = {
  did?: string;
  commit?: {
    rkey?: string;
    operation: string;
    collection: string;
    record?: { reply?: { parent?: Ref }; subject?: Ref };
  };
};
export type Batch = { frames: Frame[] };
export type Surge = {
  star?: string;
  part: "counts";
  id: string;
  uri: string;
  stream: string;
  index: number;
  at: number;
  before: number;
  during: number;
};
export const postPattern =
  /^at:\/\/(did:(?:plc|web):[A-Za-z0-9._:%-]+)\/app\.bsky\.feed\.post\/([a-zA-Z0-9._~-]+)$/;

export function action({ did, commit }: Frame) {
  if (!did || commit?.operation !== "create" || !commit.record) return;
  const record = commit.record;
  switch (commit.collection) {
    case "app.bsky.feed.post":
      return record.reply
        ? { type: "reply", did, uri: record.reply.parent?.uri }
        : { type: "post", did, uri: undefined };
    case "app.bsky.feed.like":
      return { type: "like", did, uri: record.subject?.uri };
    case "app.bsky.feed.repost":
      return { type: "repost", did, uri: record.subject?.uri };
  }
}

// Send only a stable short post key, never the reactor or raw record.
export function postKey(uri: string) {
  return createHash("sha256").update(uri).digest("hex").slice(0, 16);
}
export type Light = [kind: "post" | "like" | "reply" | "repost", key: string];
export function counts({ frames }: Batch, lights?: Light[]) {
  const totals = { post: 0, reply: 0, repost: 0, like: 0 };
  for (const frame of frames) {
    const item = action(frame);
    if (!item) continue;
    const kind = item.type as keyof typeof totals;
    totals[kind]++;
    if (!lights) continue;
    // A reply is both its own post and a satellite of its direct parent.
    if ((kind === "post" || kind === "reply") && frame.commit?.rkey) {
      const uri = "at://" + frame.did + "/app.bsky.feed.post/" + frame.commit.rkey;
      if (postPattern.test(uri)) lights.push(["post", postKey(uri)]);
    }
    if (item.uri && postPattern.test(item.uri)) lights.push([kind, postKey(item.uri)]);
  }
  return totals;
}

export const windowMs = 10000;

type Reactions = { at: number; items: { uri: string; did: string }[] };

// Reference counts keep an account in the window until its last reaction leaves.
class ReactionWindow {
  private chunks: Reactions[] = [];
  private accounts = new Map<string, Map<string, number>>();

  count(uri: string) {
    return this.accounts.get(uri)?.size ?? 0;
  }

  push(chunk: Reactions, changed: Set<string>) {
    if (!chunk.items.length) return;
    this.chunks.push(chunk);
    for (const { uri, did } of chunk.items) {
      let actors = this.accounts.get(uri);
      if (!actors) this.accounts.set(uri, actors = new Map());
      actors.set(did, (actors.get(did) ?? 0) + 1);
      changed.add(uri);
    }
  }

  expire(cutoff: number, changed: Set<string>, next?: ReactionWindow) {
    while (this.chunks.length && this.chunks[0].at <= cutoff) {
      const chunk = this.chunks.shift()!;
      for (const { uri, did } of chunk.items) {
        const actors = this.accounts.get(uri)!;
        const remaining = actors.get(did)! - 1;
        if (remaining) actors.set(did, remaining);
        else actors.delete(did);
        if (!actors.size) this.accounts.delete(uri);
        changed.add(uri);
      }
      next?.push(chunk, changed);
    }
  }
}

export class Audience {
  private start?: number;
  private current = new ReactionWindow();
  private previous = new ReactionWindow();
  private above = new Set<string>();
  private changed = new Set<string>();

  add(batch: Batch, at: number) {
    this.start ??= at;
    const items: Reactions["items"] = [];
    for (const frame of batch.frames) {
      const item = action(frame);
      if (item?.uri && postPattern.test(item.uri)) items.push({ uri: item.uri, did: item.did });
    }
    // Evaluate once per chunk, after all arrivals and both boundaries have moved.
    this.current.expire(at - windowMs, this.changed, this.previous);
    this.previous.expire(at - 2 * windowMs, this.changed);
    this.current.push({ at, items }, this.changed);
    if (at - this.start < 2 * windowMs) return [];

    const hits = [];
    for (const uri of this.changed) {
      const before = this.previous.count(uri);
      const during = this.current.count(uri);
      if (during < 5 || during < 2 * before) {
        this.above.delete(uri);
      } else if (!this.above.has(uri)) {
        this.above.add(uri);
        hits.push({ uri, before, during });
      }
    }
    this.changed.clear();
    return hits;
  }
}
