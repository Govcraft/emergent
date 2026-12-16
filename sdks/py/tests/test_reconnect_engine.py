"""Check admission against Acton's real connection limiter."""

import asyncio
from contextlib import AsyncExitStack
from dataclasses import replace

import pytest

from emergent import EmergentSink, EmergentSource, ReconnectPolicy, run_reconnecting_source
from emergent.errors import ConnectionError

from .conftest import _TestEngine


async def test_full_engine_admits_source_after_a_connection_is_released() -> None:
    engine = _TestEngine()
    starts: list[str] = []

    async def produce(source: EmergentSource, _stop: asyncio.Event) -> None:
        starts.append(source.name)
        await source.publish_ack("task.input", {"n": 1})

    async with AsyncExitStack() as stack:
        stack.callback(engine.stop)
        await engine.start(max_connections=4)
        path = str(engine.socket_path)
        async with asyncio.timeout(5):
            observers = []
            for n in range(4):
                observer = await stack.enter_async_context(
                    await EmergentSink.connect(f"observer{n}", socket_path=path)
                )
                await observer.discover()
                observers.append(observer)

            policy = ReconnectPolicy(socket_path=path)
            with pytest.raises(ConnectionError, match=r"connection limit reached.*0 retries"):
                await run_reconnecting_source(
                    "sensor", produce, policy=replace(policy, max_retries=0)
                )
            assert not starts

            run = asyncio.create_task(run_reconnecting_source("sensor", produce, policy=policy))
            await asyncio.sleep(0.03)
            assert not starts
            observers[0].close()
            await run
            assert starts == ["sensor"]
