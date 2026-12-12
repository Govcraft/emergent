import { DatabaseSync } from "node:sqlite";
import type { Depth, Wall } from "./detector.ts";

export function archive() {
  const root = Deno.env.get("XDG_DATA_HOME") || Deno.env.get("HOME") + "/.local/share";
  return new DatabaseSync(root + "/emergent/liquidity-ocean/events.db", { readOnly: true });
}
type Row = { timestamp_ms: number; payload_json: string; metadata_json: string };

// Validate the entire venue stream, including chunks where this pair didn't change.
// Keep the last observation before the window for the opening frame.
export function extract(rows: Row[], wall: Wall) {
  let last: number | undefined, found = false;
  const frames = [];
  for (const row of rows) {
    const meta = JSON.parse(row.metadata_json);
    if (meta.stream_id !== wall.stream || meta.stream !== "chunk") continue;
    if (last !== undefined && last + 1 !== meta.index) return;
    last = meta.index;
    const t = row.timestamp_ms - wall.at;
    const data: Depth = JSON.parse(row.payload_json);
    const market = data.markets.find((m) => m.asset === wall.asset);
    if (!market || data.venue !== wall.venue) continue;
    const { levels, ...view } = market;
    const value = levels.find(([s, p]) => s === wall.side && p === wall.price)?.[2] ?? null;
    if (meta.index === wall.index && t === 0 && value === wall.after) found = true;
    if (t <= -10000) frames.length = 0;
    frames.push({ t, value, ...view });
  }
  if (found && frames[0].t <= -10000 && frames.at(-1)!.t >= 1500) return frames;
}

export function clip(db: DatabaseSync, wall: Wall) {
  // Use the timestamp index to bound the scan even on a day-long recording.
  const rows = db.prepare(
    `SELECT timestamp_ms,metadata_json,payload_json FROM events INDEXED BY idx_events_timestamp
    WHERE timestamp_ms BETWEEN ? AND ? AND message_type='ocean.depth' AND source=?
    ORDER BY timestamp_ms,rowid`,
  ).all(wall.at - 12000, wall.at + 2000, wall.venue + "-depth");
  return extract(rows as unknown as Row[], wall);
}

// A late viewer can load recent highlights without asking every SSE client to replay them.
export function recentClips(db: DatabaseSync, now: number) {
  const rows = db.prepare(`SELECT payload_json FROM events
    WHERE message_type='ocean.wall' ORDER BY rowid DESC LIMIT 24`).all();
  const assets = new Set<string>();
  const clips = [];
  for (const row of rows) {
    const wall: Wall = JSON.parse(String(row.payload_json));
    if (assets.has(wall.asset) || wall.at < now - 120000 || wall.at > now - 2300) continue;
    const frames = clip(db, wall);
    if (!frames) continue;
    clips.push({ wall, frames });
    assets.add(wall.asset);
    if (assets.size === 3) break;
  }
  return clips;
}
