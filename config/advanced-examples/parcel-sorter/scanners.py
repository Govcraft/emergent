"""Serve the local simulator and publish its scanner inputs."""

import asyncio
from pathlib import Path

from aiohttp import web
from emergent import EmergentSource

ORIGIN = "http://127.0.0.1:8820"
STATIONS = ("label", "weight", "seal")


async def main():
    async with await EmergentSource.connect("scanners") as source:

        async def dashboard(request):
            return web.FileResponse(Path(__file__).with_name("index.html"))

        async def receive(request):
            if (
                request.headers.get("Origin") != ORIGIN
                or request.host != "127.0.0.1:8820"
            ):
                raise web.HTTPForbidden()
            parcel = request.match_info["parcel"]
            station = request.match_info["station"]
            if station == "open":
                await source.publish_ack(
                    "parcel.opened", {"parcel": parcel, "stations": STATIONS}
                )
            elif station in STATIONS:
                await source.publish_ack(
                    "scan.read", {"parcel": parcel, "station": station}
                )
            else:
                raise web.HTTPNotFound()
            return web.Response(status=204)

        app = web.Application()
        app.router.add_get("/", dashboard)
        app.router.add_post(r"/{parcel:[a-f0-9]{32}}/{station}", receive)
        runner = web.AppRunner(app)
        await runner.setup()
        try:
            await web.TCPSite(runner, "127.0.0.1", 8820).start()
            await asyncio.Event().wait()
        finally:
            await runner.cleanup()


if __name__ == "__main__":
    asyncio.run(main())
