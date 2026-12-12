/** Loopback-only static display. The UI has no exchange credentials or control channel. */
import { createMessage, runSource } from "@govcraft/emergent";
const assets = new Map([["/", "index.html"], ["/ocean.js", "ocean.js"], [
  "/ocean.css",
  "ocean.css",
], ["/surface.js", "surface.js"]]);
await runSource(undefined, async (source, signal) => {
  const server = Deno.serve(
    { hostname: "127.0.0.1", port: 8840, signal },
    async (req) => {
      const file = assets.get(new URL(req.url).pathname);
      if (!file || req.method !== "GET") {
        return new Response("Not found", { status: 404 });
      }
      const type = file.endsWith(".html")
        ? "text/html"
        : file.endsWith(".css")
        ? "text/css"
        : "text/javascript";
      return new Response(await Deno.readFile(new URL(file, import.meta.url)), {
        headers: {
          "Content-Type": type + "; charset=utf-8",
          "Cache-Control": "no-store",
        },
      });
    },
  );
  await source.publishAck(
    createMessage("ocean.opened").payload({ port: 8840 }),
  );
  await server.finished;
});
