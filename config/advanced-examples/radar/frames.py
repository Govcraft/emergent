"""Expose SDK stream metadata and subscriber observations to the SSE sink."""

import asyncio

from emergent import EmergentHandler, StreamSubscriber, create_message


async def main():
    async with (
        await EmergentHandler.connect("frames") as handler,
        await handler.subscribe(["radar.volume"]) as messages,
    ):
        async for event in StreamSubscriber(messages, idle_timeout=90):
            payload = {
                "stream": event.stream_id,
                "kind": event.kind,
                "index": event.index,
                "expected": event.expected,
                "error": event.error,
            }
            frame = create_message("radar.frame")
            if event.message is not None:
                payload["data"] = event.message.payload
                frame.caused_by(event.message.id)
                if event.message.correlation_id:
                    frame.correlated_with(event.message.correlation_id)
            await handler.publish_ack(frame.payload(payload))


if __name__ == "__main__":
    asyncio.run(main())
