"""Only fire-and-forget replies belong to publish_stats()."""

import asyncio
import logging

import pytest

from emergent import EmergentHandler, EmergentSource, PublishStats
from emergent._protocol import MessageType

from .conftest import _TestEngine
from .test_error_frames import FakeWriter


async def test_burst_logs_one_warning_and_one_summary(caplog: pytest.LogCaptureFixture) -> None:
    caplog.set_level(logging.WARNING, logger="emergent")
    handler = EmergentHandler("stats_handler")
    writer = FakeWriter()
    handler._writer = writer  # type: ignore[assignment]
    before = handler.publish_stats()
    for _ in range(500):
        await handler.publish("burst.tick", {})
    for i in reversed(range(500)):
        _, request = writer.sent(i)
        assert request["expects_reply"] is False
        handler._handle_frame(
            MessageType.RESPONSE if i < 50 else MessageType.ERROR,
            {
                "correlation_id": request["correlation_id"],
                "success": i < 50,
                "error_code": "RATE_LIMITED",
                "error": "too fast",
            },
        )
    assert handler.publish_stats() == PublishStats(50, 450, 0)
    assert before == PublishStats()
    assert len(caplog.records) == 1
    handler.close()
    assert [r.levelname for r in caplog.records] == ["WARNING", "WARNING"]
    assert "rejections=1 " in caplog.messages[0]
    assert "rejections=449 " in caplog.messages[1]
    assert all(
        "burst.tick" in m and "RATE_LIMITED" in m and "too fast" in m for m in caplog.messages
    )


async def test_timeout_late_response_and_disconnect_count_once() -> None:
    source = EmergentSource("stats_source", timeout=0.05)
    writer = FakeWriter()
    source._writer = writer  # type: ignore[assignment]
    await source.publish("test.tick", {})
    async with asyncio.timeout(1):
        while not source.publish_stats().unanswered:
            await asyncio.sleep(0)
    _, request = writer.sent()
    source._handle_frame(
        MessageType.RESPONSE, {"correlation_id": request["correlation_id"], "success": True}
    )
    await source.publish("test.tick", {})
    source._engine_closed_the_connection()
    source.close()
    assert source.publish_stats() == PublishStats(unanswered=2)


async def test_real_broker_counts_only_fire_and_forget(engine: _TestEngine) -> None:
    async with await EmergentSource.connect(
        "stats_source", socket_path=str(engine.socket_path)
    ) as source:
        await source.publish_ack("test.ack", {})
        for i in range(500):
            await source.publish("burst.tick", {"index": i})
        async with asyncio.timeout(5):
            while (stats := source.publish_stats()).accepted + stats.rejected < 500:
                await asyncio.sleep(0)
    assert stats.accepted + stats.rejected == 500
    assert stats.accepted > 0 and stats.rejected > 0
    assert stats.unanswered == 0
    assert source.publish_stats() == stats
