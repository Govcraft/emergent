"""Opt-in, bounded connection recovery for long-lived primitives."""

from __future__ import annotations

import asyncio
import math
import signal
import threading
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from typing import TYPE_CHECKING

from emergent._client import BaseClient, get_socket_path, logger
from emergent.errors import ConnectionError
from emergent.errors import TimeoutError as AdmissionTimeout
from emergent.handler import EmergentHandler
from emergent.helpers import _resolve_name
from emergent.sink import EmergentSink
from emergent.source import EmergentSource

if TYPE_CHECKING:
    from collections.abc import Awaitable, Callable, Iterator, Sequence
    from types import FrameType

    from emergent.helpers import HandlerProcessFn, SinkConsumeFn, SourceRunFn
    from emergent.stream import MessageStream


@dataclass(frozen=True, slots=True)
class ReconnectPolicy:
    """Retry limits for an entire run, with all durations in seconds.

    The initial connection is immediate. Every new connection consumes one
    retry, including a replacement after successful admission. Only an Acton
    capacity rejection or loss of an admitted connection can trigger a retry.
    """

    max_retries: int = 3
    initial_backoff: float = 0.1
    max_backoff: float = 2.0
    attempt_timeout: float = 30.0
    resubscribe: bool = False
    socket_path: str | None = None

    def __post_init__(self) -> None:
        if type(self.max_retries) is not int or not 0 <= self.max_retries <= 2**32 - 1:
            raise ValueError("max_retries must be an integer between 0 and 4294967295")
        values = (self.initial_backoff, self.max_backoff, self.attempt_timeout)
        if any(type(v) not in (int, float) or not math.isfinite(v) or v <= 0 for v in values):
            raise ValueError("backoff delays and attempt timeout must be positive and finite")
        if self.max_backoff < self.initial_backoff:
            raise ValueError("max_backoff must be at least initial_backoff")


_DEFAULT_POLICY = ReconnectPolicy()


async def _admit(
    client: BaseClient, path: str, topics: tuple[str, ...] | None, timeout: float
) -> MessageStream | None:
    """Check this socket before giving application code a chance to write."""
    try:
        async with asyncio.timeout(timeout):
            await client._connect(path)
            client._admitting = True
            try:
                if topics is not None:
                    return await client._subscribe(list(topics))
                await client._discover()
                return None
            except ConnectionError as error:
                # A failed write can race a refusal sent before the first request.
                if (
                    isinstance(
                        error.__cause__,
                        (BrokenPipeError, ConnectionResetError, ConnectionAbortedError),
                    )
                    and client._read_task is not None
                ):
                    await asyncio.shield(client._read_task)
                raise
            finally:
                client._admitting = False
    except TimeoutError as error:
        raise AdmissionTimeout("Admission timed out", timeout) from error


class _Shutdown:
    """Interrupt setup, then let application code finish cooperatively."""

    def __init__(self) -> None:
        self.requested = asyncio.Event()
        self.admission: asyncio.Task[MessageStream | None] | None = None
        self.active: BaseClient | None = None

    def request(self) -> None:
        self.requested.set()
        if self.admission is not None:
            self.admission.cancel()
        if self.active is not None:
            self.active._shutdown_requested = True
            if self.active._session_stop is not None:
                self.active._session_stop.set()
            if self.active._message_stream is not None:
                self.active._message_stream.close()


# Several runners can share one event loop. Restore the application's
# handlers when the last one exits, even on cancellation or callback error.
_listeners: set[Callable[[], None]] = set()
_restore = ExitStack()


def _on_signal(_number: int, _frame: FrameType | None) -> None:
    for notify in tuple(_listeners):
        notify()


@contextmanager
def _process_signals(stop: _Shutdown) -> Iterator[None]:
    if threading.current_thread() is not threading.main_thread():
        yield  # Only the main thread can install process signal handlers.
        return

    loop = asyncio.get_running_loop()

    def notify() -> None:
        loop.call_soon_threadsafe(stop.request)

    try:
        if not _listeners:
            for sig in (signal.SIGTERM, signal.SIGINT):
                previous = signal.getsignal(sig)
                if previous is not None:
                    signal.signal(sig, _on_signal)
                    _restore.callback(signal.signal, sig, previous)
        _listeners.add(notify)
        yield
    finally:
        _listeners.discard(notify)
        if not _listeners:
            _restore.close()


async def _run[T: BaseClient](
    policy: ReconnectPolicy,
    make_client: Callable[[], T],
    topics: tuple[str, ...] | None,
    serve: Callable[[T, MessageStream | None], Awaitable[None]],
) -> None:
    stop = _Shutdown()
    with _process_signals(stop):
        await _sessions(policy, make_client, topics, serve, stop)


async def _sessions[T: BaseClient](
    policy: ReconnectPolicy,
    make_client: Callable[[], T],
    topics: tuple[str, ...] | None,
    serve: Callable[[T, MessageStream | None], Awaitable[None]],
    stop: _Shutdown,
) -> None:
    path = policy.socket_path if policy.socket_path is not None else get_socket_path()
    delay = policy.initial_backoff
    for attempt in range(policy.max_retries + 1):
        client = make_client()
        try:
            try:
                stop.admission = asyncio.create_task(
                    _admit(client, path, topics, policy.attempt_timeout)
                )
                stream = await stop.admission
            except asyncio.CancelledError:
                current = asyncio.current_task()
                if stop.requested.is_set() and current is not None and not current.cancelling():
                    return
                raise
            except ConnectionError as error:
                refusal = client._rejection
                if (
                    error.code != "CONNECTION_FAILED"
                    or refusal is None
                    or client._shutdown_requested
                ):
                    raise
                if refusal.error_code != "CONNECTION_LIMIT_REACHED":
                    reason = refusal.error or "Engine refused the connection"
                    raise ConnectionError(f"{refusal.error_code or 'REFUSED'}: {reason}") from error
                reason = "engine connection limit reached"
            else:
                if stop.requested.is_set():
                    return
                stop.admission = None
                stop.active = client
                # Errors from a callback are always terminal, including publish
                # errors. Never carry a pending request into a new connection.
                await serve(client, stream)
                if client.is_disposed or client._shutdown_requested or not client._connection_lost:
                    await client.disconnect()
                    return
                if topics is not None and not policy.resubscribe:
                    raise ConnectionError("engine disconnected, resubscribe disabled")
                reason = "engine disconnected"
        finally:
            stop.active = None
            stop.admission = None
            client.close()
        if stop.requested.is_set():
            return
        if attempt == policy.max_retries:
            raise ConnectionError(f"{reason}: reconnect budget exhausted after {attempt} retries")
        logger.warning("%s, retry %d in %g seconds", reason, attempt + 1, delay)
        try:
            await asyncio.wait_for(stop.requested.wait(), timeout=delay)
            return
        except TimeoutError:
            delay = min(policy.max_backoff, 2 * delay)


async def run_reconnecting_source(
    name: str | None, run_fn: SourceRunFn, *, policy: ReconnectPolicy = _DEFAULT_POLICY
) -> None:
    """Call run_fn once per admitted source session. Retain state outside it.

    Return normally after the stop event signals EOF to allow recovery.
    Returning early, raising or cancelling the task stops the helper.
    """
    resolved = _resolve_name(name, "source")

    async def serve(source: EmergentSource, _stream: MessageStream | None) -> None:
        stop = asyncio.Event()
        source._session_stop = stop
        if source._connection_lost or source._shutdown_requested:
            stop.set()
        await run_fn(source, stop)

    await _run(policy, lambda: EmergentSource(resolved), None, serve)


async def run_reconnecting_handler(
    name: str | None,
    subscriptions: Sequence[str],
    process_fn: HandlerProcessFn,
    *,
    policy: ReconnectPolicy = _DEFAULT_POLICY,
) -> None:
    """Process events with a fresh handler per connection and no automatic replay.

    Enable policy.resubscribe to restore the original exact and wildcard topics
    after unexpected EOF. A matching engine shutdown always ends the run.
    """
    resolved = _resolve_name(name, "handler")

    async def serve(handler: EmergentHandler, stream: MessageStream | None) -> None:
        assert stream is not None
        async for message in stream:
            if handler._shutdown_requested or handler.is_disposed:
                break
            await process_fn(message, handler)

    await _run(policy, lambda: EmergentHandler(resolved), tuple(subscriptions), serve)


async def run_reconnecting_sink(
    name: str | None,
    subscriptions: Sequence[str],
    consume_fn: SinkConsumeFn,
    *,
    policy: ReconnectPolicy = _DEFAULT_POLICY,
) -> None:
    """Consume events. Enable policy.resubscribe to restore topics on a new socket."""
    resolved = _resolve_name(name, "sink")

    async def serve(sink: EmergentSink, stream: MessageStream | None) -> None:
        assert stream is not None
        async for message in stream:
            if sink._shutdown_requested or sink.is_disposed:
                break
            await consume_fn(message)

    await _run(policy, lambda: EmergentSink(resolved), tuple(subscriptions), serve)
