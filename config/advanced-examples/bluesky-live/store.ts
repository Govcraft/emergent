import { DatabaseSync } from "node:sqlite";
import { action, type Batch, type Surge, windowMs } from "./events.ts";
export function openStore() {
  const root = Deno.env.get("XDG_DATA_HOME") || Deno.env.get("HOME") + "/.local/share";
  return new DatabaseSync(root + "/emergent/bluesky-live/events.db", { readOnly: true });
}
type Row = { timestamp_ms: number; payload_json: string; metadata_json: string };
// Only a continuous observation through the full ten seconds can produce a verdict.
export function follow(rows: Row[], hit: Surge) {
  const accounts = new Set<string>();
  let expected = hit.index + 1;
  for (const row of rows) {
    const meta = JSON.parse(row.metadata_json);
    if (meta.stream_id !== hit.stream || meta.index < expected) continue;
    if (meta.stream !== "chunk" || meta.index !== expected++) return null;
    if (row.timestamp_ms > hit.at + windowMs) return accounts.size;
    const batch = JSON.parse(row.payload_json) as Batch;
    for (const frame of batch.frames) {
      const item = action(frame);
      if (item?.uri === hit.uri) accounts.add(item.did);
    }
  }
  return null;
}
export function measure(db: DatabaseSync, hit: Surge) {
  const rows = db.prepare(
    `SELECT timestamp_ms,metadata_json,payload_json FROM events INDEXED BY idx_events_timestamp
 WHERE timestamp_ms BETWEEN ? AND ? AND message_type='jet.frame' ORDER BY timestamp_ms,rowid`,
  ).all(hit.at, hit.at + windowMs + 700);
  return follow(rows as unknown as Row[], hit);
}
