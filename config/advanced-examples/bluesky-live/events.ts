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
type Reaction = { at: number; uri: string; did: string };
export class Audience {
  private events: Reaction[] = [];
  private start?: number;
  private last = 0;
  add(batch: Batch, at: number) {
    this.start ??= at;
    for (const frame of batch.frames) {
      const item = action(frame);
      if (item?.uri && postPattern.test(item.uri)) this.events.push({ at, uri: item.uri, did: item.did });
    }
    if (at - this.last < 4000) return [];
    this.last = at;
    this.events = this.events.filter((e) => e.at > at - 2 * windowMs);
    if (at - this.start < 2 * windowMs) return [];
    const groups = new Map<string, { before: Set<string>; during: Set<string> }>();
    for (const e of this.events) {
      let group = groups.get(e.uri);
      if (!group) groups.set(e.uri, group = { before: new Set(), during: new Set() });
      (e.at > at - windowMs ? group.during : group.before).add(e.did);
    }
    return [...groups].map(([uri, g]) => ({ uri, before: g.before.size, during: g.during.size }))
      .filter((g) => g.during >= 5 && g.during >= 2 * g.before)
      .sort((a, b) => (b.during - b.before) - (a.during - a.before)).slice(0, 2);
  }
}
