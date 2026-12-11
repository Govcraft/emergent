import asyncio
import json
from pathlib import Path

import pytest

from emergent import (
    EmergentHandler,
    EmergentSource,
    MessageStream,
    StreamError,
    StreamSubscriber,
    create_message,
)
from emergent.chunked import _Tracker

FIXTURE = Path(__file__).with_name("stream_cases.json")
if not FIXTURE.exists():
    FIXTURE = Path(__file__).parents[2] / "stream_cases.json"
CASES = json.loads(FIXTURE.read_text())


@pytest.mark.parametrize("case", CASES, ids=lambda case: case["name"])
def test_tracker(case):
    tracker = _Tracker(100)
    for step in case["steps"]:
        now = step["at"]
        events = tracker.expire(now)
        if step["stream"] != "tick":
            meta = {"stream_id": step["id"], "stream": step["stream"], "index": step["index"]}
            if "error" in step:
                meta["error"] = step["error"]
            frame = (
                create_message("document.streamed")
                .metadata(meta)
                .source("other" if step.get("foreign") else "writer")
                .correlated_with("cor_01h455vb4pex5vsknk084sn02q")
                .build()
            )
            events.extend(tracker.receive(frame, now))
        assert [event.kind for event in events] == step["expect"]
        for event in events:
            assert event.stream_id == step["id"]
            if event.kind == "gap":
                assert (event.expected, event.received) == (step["expected"], step["index"])
            elif event.kind == "end":
                assert event.error == step.get("error")


@pytest.mark.parametrize("client_class", [EmergentHandler, EmergentSource])
async def test_publish_and_consume(client_class):
    client = client_class("writer")
    messages = MessageStream()
    frames = []

    async def capture(message):
        await asyncio.sleep(0)
        frames.append(message)
        messages.push(message)

    client._publish = capture
    client._publish_ack = capture
    parent = create_message("document.created").correlated_with("cor_test").build()
    async with await client.open_stream("document.streamed", parent) as stream:
        await asyncio.gather(*(stream.chunk(i) for i in range(5)))
    await stream.close()
    with pytest.raises(StreamError):
        await stream.chunk(6)
    assert len({msg.id for msg in frames}) == 7
    assert all(
        msg.correlation_id == parent.correlation_id and msg.causation_id == parent.id
        for msg in frames
    )
    messages.close()
    events = [event async for event in StreamSubscriber(messages)]
    assert [event.kind for event in events] == ["start", *(["chunk"] * 5), "end"]
    assert [event.index for event in events] == list(range(7))
    assert [event.message.payload for event in events[1:-1]] == list(range(5))
    assert all(event.stream_id == stream.stream_id for event in events)


async def test_idle_eof_and_interruption():
    client = EmergentSource("writer")
    messages = MessageStream()
    frames = []

    async def capture(message):
        frames.append(message)
        messages.push(message)

    client._publish = capture
    client._publish_ack = capture
    stream = await client.open_stream("document.streamed")
    iterator = aiter(StreamSubscriber(messages, idle_timeout=0.01))
    assert (await anext(iterator)).kind == "start"
    assert (await asyncio.wait_for(anext(iterator), 1)).kind == "timeout"
    other = await client.open_stream("document.streamed")
    assert (await anext(iterator)).kind == "start"
    messages.close()
    assert (await anext(iterator)).error == "interrupted"
    with pytest.raises(StopAsyncIteration):
        await anext(iterator)
    del stream
    await asyncio.sleep(0)
    assert frames[-1].metadata["error"] == "interrupted"
    await client.disconnect()
    assert frames[-1].metadata["stream_id"] == other.stream_id
    assert frames[-1].metadata["error"] == "interrupted"
    assert len(frames) == 4


async def test_lost_end_reply_never_duplicates_the_terminal_frame():
    client = EmergentSource("writer")
    attempts = []

    async def capture(message):
        attempts.append(message)
        if message.metadata["stream"] == "end":
            raise TimeoutError("missing acknowledgement")

    client._publish = capture
    client._publish_ack = capture
    stream = await client.open_stream("tests.output")
    with pytest.raises(TimeoutError):
        await stream.close()
    with pytest.raises(StreamError):
        await stream.chunk("late")
    await client.disconnect()
    assert [frame.metadata["stream"] for frame in attempts] == ["start", "end"]
