"""Publish one article.changed event per Wikipedia article revision."""

import asyncio
import json
from urllib.request import Request, urlopen

from emergent import EmergentSource

URL = "https://stream.wikimedia.org/v2/stream/recentchange"


def article(event):
    """Keep public revision metadata and omit usernames and edit summaries."""
    domain = event.get("server_name", "")
    if domain in {"test.wikipedia.org", "test2.wikipedia.org"}:
        return None
    if not domain.endswith(".wikipedia.org") or event.get("namespace") != 0:
        return None
    if event.get("type") not in ("edit", "new"):
        return None

    size = event.get("length") or {}
    return {
        "lang": domain.split(".")[0],
        "title": event["title"],
        "delta": (size.get("new") or 0) - (size.get("old") or 0),
        "bot": bool(event.get("bot")),
        "created": event["type"] == "new",
        "revision": (event.get("revision") or {}).get("new"),
    }


async def main():
    request = Request(
        URL,
        headers={
            "User-Agent": "WikiPulse/0.1 (https://github.com/Govcraft/emergent)",
            "Accept": "text/event-stream",
        },
    )
    async with await EmergentSource.connect("wikipedia") as source:
        # Keep the SDK event loop responsive while waiting for the next line.
        with await asyncio.to_thread(urlopen, request, timeout=15) as feed:
            while line := await asyncio.to_thread(feed.readline):
                if line.startswith(b"data:"):
                    item = article(json.loads(line[5:]))
                    if item:
                        await source.publish("article.changed", item)


if __name__ == "__main__":
    asyncio.run(main())
