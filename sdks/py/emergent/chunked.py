"""Incremental push delivery over ordinary Emergent subscriptions."""

from __future__ import annotations

import asyncio
import contextlib
import math
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Literal, Self

from ._protocol import generate_correlation_id
from .errors import StreamError
from .message import create_message

if TYPE_CHECKING:
    from collections.abc import AsyncIterator

    from ._client import BaseClient
    from .stream import MessageStream
    from .types import EmergentMessage


class _Publisher:
    """The client owns the state, while callers own the disposable handle."""

    def __init__(self, client: BaseClient, topic: str, parent: EmergentMessage | None):
        self.client = client
        self.topic = topic
        self.stream_id = generate_correlation_id("str")
        self.correlation_id = (parent and parent.correlation_id) or generate_correlation_id("cor")
        self.causation_id = parent.id if parent else None
        self.index = 0
        self.lock = asyncio.Lock()
        self.closed = False
        self.cleanup: asyncio.Task[None] | None = None

    async def send(self, phase: str, payload: Any, error: str | None = None) -> None:
        # Serialize admission to the connection's bounded publish window.
        async with self.lock:
            if self.closed:
                if phase == "end":
                    return
                raise StreamError("Stream already closed", self.stream_id)
            if phase == "chunk" and self.index >= 2**53 - 1:
                raise StreamError("Stream index exhausted", self.stream_id)
            meta: dict[str, Any] = {
                "stream_id": self.stream_id,
                "stream": phase,
                "index": self.index,
            }
            if error:
                meta["error"] = error
            frame = create_message(self.topic).payload(payload).metadata(meta)
            frame.correlated_with(self.correlation_id)
            if self.causation_id:
                frame.caused_by(self.causation_id)
            # Wait for the terminal reply before disconnect can close the socket.
            if phase == "end":
                try:
                    await self.client._publish_ack(frame.build())
                finally:
                    # A lost reply leaves delivery unknown. Never send a second end.
                    self.closed = True
                    self.client._streams.discard(self)
                return
            await self.client._publish(frame.build())
            self.index += 1

    async def interrupt(self) -> None:
        """Best effort when the owner goes away or the connection is closing."""
        with contextlib.suppress(Exception):
            await self.send("end", {}, "interrupted")

    def schedule_interrupt(self) -> None:
        if not self.closed and self.cleanup is None:
            with contextlib.suppress(RuntimeError):
                self.cleanup = asyncio.get_running_loop().create_task(self.interrupt())


class StreamPublisher:
    """Use async with await source.open_stream(topic) for a scoped stream."""

    def __init__(self, state: _Publisher):
        self._state = state

    @classmethod
    async def _open(cls, client: BaseClient, topic: str, parent: EmergentMessage | None) -> Self:
        state = _Publisher(client, topic, parent)
        client._streams.add(state)
        try:
            await state.send("start", {})
        except BaseException:
            client._streams.discard(state)
            raise
        return cls(state)

    @property
    def stream_id(self) -> str:
        return self._state.stream_id

    @property
    def correlation_id(self) -> str:
        return self._state.correlation_id

    async def chunk(self, payload: Any) -> None:
        """Publish one incremental payload."""
        await self._state.send("chunk", payload)

    async def close(self) -> None:
        """Mark the stream complete."""
        await self._state.send("end", {})

    async def interrupt(self, reason: str = "interrupted") -> None:
        """End the stream with a visible failure reason."""
        await self._state.send("end", {}, reason if reason.strip() else "interrupted")

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, exc_type: type[BaseException] | None, *_: object) -> None:
        if exc_type is None:
            await self.close()
        else:
            await self._state.interrupt()

    def __del__(self) -> None:
        self._state.schedule_interrupt()


@dataclass(frozen=True, slots=True)
class StreamEvent:
    """A received frame or a locally detected gap, timeout or interruption."""

    kind: Literal["start", "chunk", "end", "gap", "timeout"]
    stream_id: str
    index: int
    message: EmergentMessage | None = None
    expected: int | None = None
    error: str | None = None

    @property
    def received(self) -> int:
        """The observed index for a gap event."""
        return self.index


@dataclass(slots=True)
class _Cursor:
    identity: tuple[str, str, str]
    expected: int
    deadline: float


class _Tracker:
    def __init__(self, timeout: float):
        self.timeout = timeout
        self.finished: dict[str, None] = {}
        self.active: dict[str, _Cursor] = {}

    def finish(self, key: str) -> None:
        self.active.pop(key, None)
        self.finished[key] = None
        if len(self.finished) > 1024:
            del self.finished[next(iter(self.finished))]

    def receive(self, msg: EmergentMessage, now: float) -> list[StreamEvent]:
        meta = msg.metadata or {}
        key, phase, index = meta.get("stream_id"), meta.get("stream"), meta.get("index")
        if (
            not isinstance(key, str)
            or not key.startswith("str_")
            or len(key) <= 4
            or key in self.finished
            or not msg.correlation_id
            or phase not in ("start", "chunk", "end")
            or not isinstance(index, int)
            or isinstance(index, bool)
            or not 0 <= index < 2**53
            or (index == 0) != (phase == "start")
        ):
            return []
        if "error" in meta and (
            phase != "end" or not isinstance(meta["error"], str) or not meta["error"]
        ):
            return []
        identity = (msg.source, msg.message_type, msg.correlation_id)
        cursor = self.active.get(key)
        expected = cursor.expected if cursor else 0
        if index < expected or (cursor and cursor.identity != identity):
            return []
        events = []
        if index > expected:
            events.append(StreamEvent("gap", key, index, expected=expected))
        error = None
        if phase == "end":
            self.finish(key)
            error = meta.get("error")
        else:
            self.active[key] = _Cursor(identity, index + 1, now + self.timeout)
        events.append(StreamEvent(phase, key, index, msg, error=error))
        return events

    def expire(self, now: float, *, eof: bool = False) -> list[StreamEvent]:
        events = []
        for key, cursor in list(self.active.items()):
            if eof or cursor.deadline <= now:
                self.finish(key)
                events.append(
                    StreamEvent(
                        "end" if eof else "timeout",
                        key,
                        cursor.expected,
                        error="interrupted" if eof else None,
                    )
                )
        return events


class StreamSubscriber:
    """Consume a MessageStream once, reporting idle streams after idle_timeout seconds."""

    def __init__(self, messages: MessageStream, idle_timeout: float = 30.0):
        if not math.isfinite(idle_timeout) or idle_timeout <= 0:
            raise ValueError("idle_timeout must be positive and finite")
        self._messages = messages
        self._tracker = _Tracker(idle_timeout)

    async def __aiter__(self) -> AsyncIterator[StreamEvent]:
        loop = asyncio.get_running_loop()
        tracker = self._tracker
        while True:
            for event in tracker.expire(loop.time()):
                yield event
            deadline = min((s.deadline for s in tracker.active.values()), default=None)
            try:
                async with asyncio.timeout_at(deadline):
                    message = await self._messages.next()
            except TimeoutError:
                continue
            if message is None:
                for event in tracker.expire(loop.time(), eof=True):
                    yield event
                return
            for event in tracker.receive(message, loop.time()):
                yield event
