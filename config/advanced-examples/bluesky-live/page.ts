import { createMessage, runSource } from "@govcraft/emergent";
import { openStore } from "./store.ts";
const origin = Deno.env.get("STARFIELD_ORIGIN") ?? "http://127.0.0.1:8860";
const files = new Map([
  ["/galaxy.js", "galaxy.js"],
  ["/stars.css", "stars.css"],
  ["/", "index.html"],
  ["/starfield.svg", "deploy/starfield.svg"],
  ["/style.css", "style.css"],
  ["/live.js", "live.js"],
  [
    "/flow.js",
    "flow.js",
  ],
]);
await runSource(undefined, async (source, signal) => {
  const requested = new Map<string, number>();
  const server = Deno.serve({ hostname: "127.0.0.1", port: 8860, signal }, async (req) => {
    const path = new URL(req.url).pathname;
    // A viewer can request a refresh for a previously recorded breakout only.
    // Resolve the URI locally and coalesce requests from concurrent viewers.
    if (path === "/focus" && req.method === "POST") {
      const ref = req.headers.get("X-Breakout");
      if (req.headers.get("origin") !== origin || !ref || !/^msg_[a-z0-9]{26}$/.test(ref)) {
        return new Response(null, { status: 403 });
      }
      const now = Date.now();
      for (const [key, at] of requested) if (now - at >= 30000) requested.delete(key);
      if (requested.has(ref)) return new Response(null, { status: 204 });
      const db = openStore();
      try {
        const row = db.prepare("SELECT payload_json FROM events WHERE id=? AND message_type='sky.breakout'")
          .get(ref);
        if (!row) return new Response(null, { status: 404 });
        const { id, uri } = JSON.parse(String(row.payload_json));
        requested.set(ref, now);
        await source.publishAck(createMessage("sky.focused").causedBy(ref).payload({ id, uri }));
        return new Response(null, { status: 202 });
      } finally {
        db.close();
      }
    }
    if (req.method !== "GET") return new Response(null, { status: 405 });
    const headers = { "Cache-Control": "no-store" };
    if (path === "/sky") {
      const db = openStore();
      try {
        const rows = db.prepare(
          `SELECT message_type,timestamp_ms,payload_json FROM events INDEXED BY idx_events_timestamp
          WHERE timestamp_ms>? AND message_type IN ('sky.activity','sky.map')
          ORDER BY timestamp_ms,rowid`,
        ).all(Date.now() - 24000);
        const activity = [], maps = [];
        for (const row of rows) {
          const data = JSON.parse(String(row.payload_json));
          if (row.message_type === "sky.map") maps.push(data);
          else if (data.lights) activity.push([row.timestamp_ms, data.lights]);
        }
        return Response.json({ activity, maps }, { headers });
      } finally {
        db.close();
      }
    }
    if (path === "/recent") {
      const db = openStore();
      try {
        const rows = db.prepare(
          `SELECT message_type,payload_json,timestamp_ms FROM events INDEXED BY idx_events_timestamp
        WHERE timestamp_ms>? AND message_type IN ('sky.checked','sky.story','sky.partial','sky.totals','sky.tally')
        ORDER BY timestamp_ms,rowid`,
        ).all(Date.now() - 60000);
        return Response.json(
          rows.map((r) => ({
            type: r.message_type,
            payload: JSON.parse(String(r.payload_json)),
            timestamp: r.timestamp_ms,
          })),
          { headers },
        );
      } finally {
        db.close();
      }
    }
    const file = files.get(path);
    if (!file) return new Response(null, { status: 404 });
    const type = file.endsWith(".html")
      ? "text/html"
      : file.endsWith(".svg")
      ? "image/svg+xml"
      : file.endsWith(".css")
      ? "text/css"
      : "text/javascript";
    return new Response(await Deno.readFile(new URL(file, import.meta.url)), {
      headers: { ...headers, "Content-Type": type + "; charset=utf-8" },
    });
  });
  await source.publishAck(createMessage("sky.opened").payload({ port: 8860 }));
  await server.finished;
});
