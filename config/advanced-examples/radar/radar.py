"""Stream one NOAA radar volume, or replay the bundled low-elevation sweep."""

import asyncio
import gzip
import json
import logging
from pathlib import Path
from time import monotonic

import aiohttp
from aiohttp import web
from emergent import EmergentSource
from nexrad import BUCKET, decode, discover, parts

SITES = {"KRTX", "KATX", "KTLX", "KBOX", "KLOT", "KAMX", "KHGX", "KFTG"}
HOST = "127.0.0.1:8830"
HERE = Path(__file__).parent


async def replay(output, skip):
    with gzip.open(HERE / "krtx.json.gz") as recording:
        groups = json.load(recording)
    await output.chunk({"site": "KRTX", "stamp": "20261212-003359", "recorded": True})
    for group in groups:
        await asyncio.sleep(0.9)
        if skip and group["part"] == 4:
            continue
        await output.chunk(group)


async def live(http, output, site, number, stamp, objects):
    await output.chunk({"site": site, "stamp": stamp, "volume": number})
    # Part 1 is the volume header. MetPy reads subsequent compressed pieces directly.
    seq = 2
    while True:
        deadline = monotonic() + 60
        while seq not in objects:
            if monotonic() >= deadline:
                await output.interrupt(f"No radar part {seq} after 60 seconds")
                return
            await asyncio.sleep(1)
            current, objects = await parts(http, site, number)
            if current != stamp:
                await output.interrupt("Volume no longer available")
                return
        key, kind = objects[seq]
        async with http.get(BUCKET + key) as response:
            response.raise_for_status()
            raw = await response.read()
        rays = await asyncio.to_thread(decode, raw)
        await output.chunk({"part": seq, "rays": rays})
        if kind == "E":
            return
        seq += 1


async def serve(source, http):
    lock = asyncio.Lock()

    async def dashboard(request):
        return web.FileResponse(HERE / "index.html")

    async def scan(request):
        if request.host != HOST or request.headers.get("Origin") != f"http://{HOST}":
            raise web.HTTPForbidden()
        site = request.match_info["site"]
        if site not in SITES | {"replay", "gap"}:
            raise web.HTTPNotFound()
        if lock.locked():
            raise web.HTTPConflict(text="A scan is already running in another tab.")
        async with lock:
            try:
                if site in SITES:
                    number, stamp, objects = await discover(http, site)
                    if stamp <= request.query.get("after", ""):
                        return web.Response(status=204)
                    async with await source.open_stream("radar.volume") as output:
                        await live(http, output, site, number, stamp, objects)
                else:
                    async with await source.open_stream("radar.volume") as output:
                        await replay(output, site == "gap")
            except (aiohttp.ClientError, OSError, ValueError) as error:
                raise web.HTTPBadGateway(text=str(error)) from error
        return web.Response(text=output.stream_id)

    app = web.Application()
    app.router.add_get("/", dashboard)
    app.router.add_post("/scan/{site}", scan)
    runner = web.AppRunner(app, handler_cancellation=True)
    await runner.setup()
    try:
        await web.TCPSite(runner, "127.0.0.1", 8830).start()
        await asyncio.Event().wait()
    finally:
        await runner.cleanup()


async def main():
    # MetPy warns about missing earlier elevations on every independent chunk.
    logging.getLogger("metpy.io.nexrad").setLevel(logging.ERROR)
    async with (
        await EmergentSource.connect("radar") as source,
        aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=20)) as http,
    ):
        await serve(source, http)


if __name__ == "__main__":
    asyncio.run(main())
