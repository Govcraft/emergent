"""Connection-local accounting for the engine's fire-and-forget replies."""

from __future__ import annotations

import asyncio
import builtins
import logging
from dataclasses import dataclass

from .errors import ConnectionError, TimeoutError
from .types import PublishStats

logger = logging.getLogger("emergent")


@dataclass
class _Pending:
    topic: str
    timer: asyncio.TimerHandle | None = None


class PublishWatch:
    """Retain only correlation IDs and topics until a reply or deadline."""

    def __init__(self, name: str) -> None:
        self._name = name
        self._slots = asyncio.Semaphore(1024)
        self._pending: dict[str, _Pending] = {}
        self._closed = False
        self._accepted = self._rejected = self._unanswered = 0
        self._next_warning = float("-inf")
        self._summary: asyncio.TimerHandle | None = None
        self._held = 0
        self._topic = self._reason = ""

    def snapshot(self) -> PublishStats:
        return PublishStats(self._accepted, self._rejected, self._unanswered)

    async def begin(self, key: str, topic: str, deadline: float, timeout: float) -> None:
        try:
            async with asyncio.timeout_at(deadline):
                await self._slots.acquire()
        except builtins.TimeoutError as exc:
            raise TimeoutError("Publish queue timed out", timeout) from exc
        if self._closed:
            self._slots.release()
            raise ConnectionError("Connection closed")
        self._pending[key] = _Pending(topic)

    def discard(self, key: str) -> _Pending | None:
        entry = self._pending.pop(key, None)
        if entry is not None:
            self._slots.release()
            if entry.timer is not None:
                entry.timer.cancel()
        return entry

    def written(self, key: str, timeout: float) -> None:
        # A reply can arrive while the writer is still draining.
        entry = self._pending.get(key)
        if entry is None:
            return
        if self._closed:
            self._expire(key)
            return
        entry.timer = asyncio.get_running_loop().call_later(min(timeout, 10), self._expire, key)

    def _expire(self, key: str) -> None:
        if self.discard(key) is not None:
            self._unanswered += 1

    def settle(self, key: str, success: bool, reason: str) -> bool:
        entry = self.discard(key)
        if entry is None:
            return False
        if success:
            self._accepted += 1
            return True
        self._rejected += 1
        self._held += 1
        self._topic, self._reason = entry.topic, reason
        if self._summary is None:
            loop = asyncio.get_running_loop()
            if loop.time() >= self._next_warning:
                self._report()
            else:
                self._summary = loop.call_at(self._next_warning, self._report)
        return True

    def _report(self) -> None:
        self._summary = None
        logger.warning(
            "publish rejected primitive=%s rejections=%d message_type=%s reason=%s",
            self._name,
            self._held,
            self._topic,
            self._reason,
        )
        self._held = 0
        if not self._closed:
            self._next_warning = asyncio.get_running_loop().time() + 1

    def close(self) -> None:
        self._closed = True
        for key, entry in list(self._pending.items()):
            if entry.timer is not None:
                self._expire(key)
        if self._summary is not None:
            self._summary.cancel()
            self._report()
