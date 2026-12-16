"""Drive the public reconnect helpers against an isolated Unix socket."""

from __future__ import annotations

import asyncio
import signal
import sys
from dataclasses import replace
from tempfile import TemporaryDirectory
from typing import TYPE_CHECKING, Any

import pytest

from emergent import (
    ReconnectPolicy,
    run_reconnecting_handler,
    run_reconnecting_sink,
    run_reconnecting_source,
)
from emergent._protocol import Format, MessageType, encode_frame, try_decode_frame
from emergent.errors import ConnectionError, SocketNotFoundError, SubscriptionError, TimeoutError

if TYPE_CHECKING:
    from collections.abc import AsyncIterator

    from emergent import EmergentHandler, EmergentMessage, EmergentSource


class Peer:
    def __init__(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        self.reader = reader
        self.writer = writer

    async def receive(self, expected: MessageType) -> dict[str, Any]:
        header = await asyncio.wait_for(self.reader.readexactly(7), timeout=2)
        body = await self.reader.readexactly(int.from_bytes(header[:4], "big"))
        frame = try_decode_frame(header + body)
        assert frame is not None and frame.msg_type == expected
        assert isinstance(frame.payload, dict)
        return frame.payload

    def send(self, kind: MessageType, **body: Any) -> None:
        self.writer.write(encode_frame(kind, body, Format.JSON))

    def ok(self, request: dict[str, Any]) -> None:
        self.send(MessageType.RESPONSE, correlation_id=request["correlation_id"], success=True)

    def refuse(self, code: str = "CONNECTION_LIMIT_REACHED") -> None:
        self.send(
            MessageType.ERROR,
            correlation_id="__acton_connection_rejected__",
            success=False,
            error="full",
            error_code=code,
        )
        self.writer.close()

    async def subscribe(self, *, patterns: bool = False) -> None:
        request = await self.receive(MessageType.SUBSCRIBE)
        assert request["message_types"] == ["task.input", "system.shutdown"]
        self.ok(request)
        if patterns:
            request = await self.receive(MessageType.SUBSCRIBE_PATTERNS)
            assert request["patterns"] == ["task.*"]
            self.ok(request)

    def push(self, topic: str, **payload: Any) -> None:
        self.send(
            MessageType.PUSH,
            notification_id="push_1",
            message_type=topic,
            payload={
                "id": "msg_01m2xt2bjje7gtk69d6b7zqcdp",
                "source": "test",
                "message_type": topic,
                "timestamp_ms": 1758318001000,
                "payload": payload,
            },
        )


class Engine:
    def __init__(self, path: str) -> None:
        self.policy = ReconnectPolicy(
            initial_backoff=0.005, max_backoff=0.01, socket_path=path, resubscribe=True
        )
        self.pending: asyncio.Queue[Peer] = asyncio.Queue()
        self.connections: list[Peer] = []

    async def accept(self) -> Peer:
        return await asyncio.wait_for(self.pending.get(), timeout=2)

    def connected(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        peer = Peer(reader, writer)
        self.connections.append(peer)
        self.pending.put_nowait(peer)


@pytest.fixture
async def engine() -> AsyncIterator[Engine]:
    with TemporaryDirectory() as directory:
        path = f"{directory}/sock"
        instance = Engine(path)
        server = await asyncio.start_unix_server(instance.connected, path)
        async with server:
            try:
                yield instance
            finally:
                for peer in instance.connections:
                    peer.writer.close()


async def test_handler_restores_original_topics_and_never_replays_a_publish(engine: Engine) -> None:
    seen: list[int] = []
    topics = ["task.input", "task.*"]

    async def process(message: EmergentMessage, client: EmergentHandler) -> None:
        seen.append(message.payload["n"])
        if len(seen) == 1:
            topics.clear()
            with pytest.raises(ConnectionError, match="closed"):
                await client.publish_ack("task.result", message.payload)
        else:
            await client.publish_ack("task.result", message.payload)

    run = asyncio.create_task(
        run_reconnecting_handler("worker", topics, process, policy=engine.policy)
    )
    (await engine.accept()).refuse()
    for n in (1, 2):
        peer = await engine.accept()
        await peer.subscribe(patterns=True)
        peer.push("system.shutdown", kind="sink")
        peer.push("task.input", n=n)
        publish = await peer.receive(MessageType.REQUEST)
        assert publish["payload"]["inner"]["payload"] == {"n": n}
        if n == 2:
            peer.ok(publish)
            peer.push("system.shutdown", kind="Handler")
        peer.writer.close()

    await run
    assert seen == [1, 2]
    assert len(engine.connections) == 3


async def test_source_uses_a_fresh_socket_with_the_same_callback(engine: Engine) -> None:
    sessions: list[EmergentSource] = []
    started = asyncio.Event()

    async def produce(source: EmergentSource, stop: asyncio.Event) -> None:
        sessions.append(source)
        started.set()
        await stop.wait()

    run = asyncio.create_task(run_reconnecting_source("sensor", produce, policy=engine.policy))
    (await engine.accept()).refuse()
    for n in (1, 2):
        peer = await engine.accept()
        request = await peer.receive(MessageType.DISCOVER)
        assert len(sessions) == n - 1
        peer.ok(request)
        await asyncio.wait_for(started.wait(), timeout=2)
        started.clear()
        if n == 2:
            peer.push("system.shutdown", kind="source")
        peer.writer.close()
    await run
    assert len(sessions) == 2 and sessions[0] is not sessions[1]
    assert all(client.is_disposed for client in sessions)


async def unexpected(_message: EmergentMessage) -> None:
    pytest.fail("unexpected application message")


@pytest.mark.parametrize("restore", [True, False])
async def test_sink_replacement_uses_a_single_lifetime_budget(
    engine: Engine, restore: bool
) -> None:
    policy = replace(engine.policy, resubscribe=restore, max_retries=2)
    run = asyncio.create_task(
        run_reconnecting_sink("audit", ["task.input"], unexpected, policy=policy)
    )
    (await engine.accept()).refuse()
    for _ in range(2 if restore else 1):
        peer = await engine.accept()
        await peer.subscribe()
        peer.writer.close()
    with pytest.raises(ConnectionError, match="exhausted" if restore else "resubscribe disabled"):
        await run
    assert len(engine.connections) == (3 if restore else 2)


@pytest.mark.parametrize("code", ["UNAUTHORIZED", "PARSE_ERROR", "CONNECTION_LIMIT_REACHED"])
async def test_correlated_refusal_is_terminal(engine: Engine, code: str) -> None:
    run = asyncio.create_task(
        run_reconnecting_sink("audit", ["task.input"], unexpected, policy=engine.policy)
    )
    peer = await engine.accept()
    request = await peer.receive(MessageType.SUBSCRIBE)
    peer.send(
        MessageType.ERROR,
        correlation_id=request["correlation_id"],
        success=False,
        error="full",
        error_code=code,
    )
    peer.writer.close()
    with pytest.raises(SubscriptionError, match="full"):
        await run
    assert len(engine.connections) == 1


async def test_missing_socket_and_silent_peer_are_terminal(engine: Engine) -> None:
    policy = replace(engine.policy, socket_path=f"{engine.policy.socket_path}-missing")
    with pytest.raises(SocketNotFoundError):
        await run_reconnecting_sink("audit", [], unexpected, policy=policy)
    policy = replace(engine.policy, attempt_timeout=0.05)
    with pytest.raises(TimeoutError, match="Admission"):
        await run_reconnecting_sink("audit", [], unexpected, policy=policy)
    assert len(engine.connections) == 1
    peer = await engine.accept()
    await peer.receive(MessageType.SUBSCRIBE)
    assert await peer.reader.read() == b""


@pytest.mark.parametrize("phase", ["admission", "backoff", "active"])
async def test_task_cancellation_closes_socket_and_stops_retries(
    engine: Engine, phase: str
) -> None:
    policy = replace(engine.policy, initial_backoff=1, max_backoff=1)
    run = asyncio.create_task(
        run_reconnecting_sink("audit", ["task.input"], unexpected, policy=policy)
    )
    peer = await engine.accept()
    if phase == "active":
        await peer.subscribe()
    else:
        await peer.receive(MessageType.SUBSCRIBE)
    if phase == "backoff":
        peer.refuse()
    await asyncio.sleep(0.01)
    run.cancel()
    with pytest.raises(asyncio.CancelledError):
        await run
    assert await peer.reader.read() == b""
    assert len(engine.connections) == 1


def test_policy_rejects_invalid_bounds() -> None:
    with pytest.raises(ValueError):
        ReconnectPolicy(max_retries=-1)
    with pytest.raises(ValueError):
        ReconnectPolicy(attempt_timeout=float("inf"))
    with pytest.raises(ValueError):
        ReconnectPolicy(initial_backoff=1, max_backoff=0.1)


@pytest.mark.parametrize("code", ["ACCESS_DENIED", "PROTOCOL_ERROR"])
async def test_connection_level_denials_keep_the_reason_and_stop(engine: Engine, code: str) -> None:
    run = asyncio.create_task(run_reconnecting_sink("audit", [], unexpected, policy=engine.policy))
    (await engine.accept()).refuse(code)
    with pytest.raises(ConnectionError, match=code):
        await run
    assert len(engine.connections) == 1


@pytest.mark.parametrize("close", [False, True])
async def test_source_error_or_local_close_ends_the_run(engine: Engine, close: bool) -> None:
    async def produce(source: EmergentSource, _stop: asyncio.Event) -> None:
        if close:
            source.close()
            return
        raise ConnectionError("application error")

    run = asyncio.create_task(run_reconnecting_source("sensor", produce, policy=engine.policy))
    peer = await engine.accept()
    peer.ok(await peer.receive(MessageType.DISCOVER))
    if close:
        await run
    else:
        with pytest.raises(ConnectionError, match="application error"):
            await run
    assert await peer.reader.read() == b""
    assert len(engine.connections) == 1


_SIGNAL_CHILD = """
import asyncio
import signal
import sys
from emergent import ReconnectPolicy, run_reconnecting_source, run_reconnecting_sink

async def produce(source, stop):
    print("active", flush=True)
    await stop.wait()
    print("finished", flush=True)

async def consume(message):
    print("active", flush=True)
    await asyncio.sleep(0.1)
    print("finished", flush=True)

async def main():
    signals = (signal.SIGTERM, signal.SIGINT)
    previous = [signal.getsignal(sig) for sig in signals]
    policy = ReconnectPolicy(
        socket_path=sys.argv[1], initial_backoff=30, max_backoff=30, resubscribe=True
    )
    if sys.argv[2] == "sink":
        await run_reconnecting_sink("audit", ["task.input"], consume, policy=policy)
    else:
        await run_reconnecting_source("sensor", produce, policy=policy)
    assert [signal.getsignal(sig) for sig in signals] == previous
    print("restored", flush=True)

asyncio.run(main())
"""


@pytest.mark.parametrize(
    ("phase", "sig"),
    [
        ("admission", signal.SIGTERM),
        ("backoff", signal.SIGINT),
        ("source", signal.SIGTERM),
        ("sink", signal.SIGINT),
    ],
)
async def test_process_signals_stop_gracefully_and_restore_handlers(
    engine: Engine, phase: str, sig: signal.Signals
) -> None:
    assert engine.policy.socket_path is not None
    child = await asyncio.create_subprocess_exec(
        sys.executable,
        "-c",
        _SIGNAL_CHILD,
        engine.policy.socket_path,
        phase,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    try:
        assert child.stdout is not None
        peer = await engine.accept()
        if phase == "sink":
            await peer.subscribe()
            peer.push("task.input", n=1)
        else:
            request = await peer.receive(MessageType.DISCOVER)
            if phase == "source":
                peer.ok(request)
            elif phase == "backoff":
                peer.refuse()
                await asyncio.sleep(0.05)
        active = phase in ("source", "sink")
        if active:
            assert await asyncio.wait_for(child.stdout.readline(), timeout=2) == b"active\n"
        child.send_signal(sig)
        stdout, stderr = await asyncio.wait_for(child.communicate(), timeout=2)
        assert child.returncode == 0, stderr
        assert stdout.splitlines() == ([b"finished", b"restored"] if active else [b"restored"])
        assert len(engine.connections) == 1
    finally:
        if child.returncode is None:
            child.kill()
            await child.wait()
