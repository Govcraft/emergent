import { createMessage, runSource } from "@govcraft/emergent";
import { openStore } from "./store.ts";
const files = new Map([
  ["/galaxy.js", "galaxy.js"],
  ["/stars.css", "stars.css"],
  ["/", "index.html"],
  ["/style.css", "style.css"],
  ["/live.js", "live.js"],
  [
    "/flow.js",
    "flow.js",
  ],
]);
await runSource(undefined, async (source, signal) => {
  const server = Deno.serve({ hostname: "127.0.0.1", port: 8860, signal }, async (req) => {
    const path = new URL(req.url).pathname;
    if (req.method !== "GET") return new Response(null, { status: 405 });
    const headers = { "Cache-Control": "no-store" };
    if (path === "/sky") {
      const db = openStore();
      try {
        const rows = db.prepare(`SELECT timestamp_ms,payload_json FROM events INDEXED BY idx_events_timestamp
          WHERE timestamp_ms>? AND message_type='sky.activity'
          ORDER BY timestamp_ms,rowid`).all(Date.now() - 20000);
        return Response.json(
          rows.map((r) => [r.timestamp_ms, JSON.parse(String(r.payload_json)).lights]).filter(([, lights]) =>
            lights
          ),
          { headers },
        );
      } finally {
        db.close();
      }
    }
    if (path === "/recent") {
      const db = openStore();
      try {
        const rows = db.prepare(
          `SELECT message_type,payload_json,timestamp_ms FROM events INDEXED BY idx_events_timestamp
        WHERE timestamp_ms>? AND message_type IN ('sky.checked','sky.story','sky.partial')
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
