"""
EmergentSource - Publish-only client primitive.

A Source can only publish messages (ingress).
"""

from __future__ import annotations

from typing import TYPE_CHECKING, Any

from ._client import BaseClient
from ._protocol import DEFAULT_FORMAT, Format
from .chunked import StreamPublisher
from .message import MessageBuilder, create_message

if TYPE_CHECKING:
    from collections.abc import AsyncIterable, Iterable

    from .types import DiscoveryInfo, EmergentMessage, PublishStats


class EmergentSource(BaseClient):
    """
    A Source can only publish messages.

    Use this for ingress components that bring data into the Emergent system,
    such as HTTP endpoints, sensors, or external API integrations.

    Example:
        >>> # Simple usage with context manager
        >>> async with await EmergentSource.connect("my_source") as source:
        ...     # Shorthand publish: type + payload
        ...     await source.publish("sensor.reading", {"value": 42.5, "unit": "celsius"})
        ...
        ...     # Full control with builder
        ...     await source.publish(
        ...         create_message("sensor.reading")
        ...         .payload({"value": 42.5, "unit": "celsius"})
        ...         .metadata({"sensor_id": "temp-01"})
        ...     )
    """

    def __init__(
        self,
        name: str,
        *,
        timeout: float = 30.0,
        format_: Format = DEFAULT_FORMAT,
    ) -> None:
        """
        Create a new EmergentSource.

        Use `EmergentSource.connect()` instead of calling this directly.

        Args:
            name: Unique name for this source
            timeout: Request timeout in seconds
            format_: Serialization format
        """
        super().__init__(
            name=name,
            primitive_kind="Source",
            timeout=timeout,
            format=format_,
        )

    @classmethod
    async def connect(
        cls,
        name: str,
        *,
        socket_path: str | None = None,
        timeout: float = 30.0,
        format_: Format = DEFAULT_FORMAT,
    ) -> EmergentSource:
        """
        Connect to the Emergent engine as a Source.

        Args:
            name: Unique name for this source
            socket_path: Custom socket path (overrides EMERGENT_SOCKET env var)
            timeout: Request timeout in seconds
            format_: Serialization format

        Returns:
            A connected EmergentSource instance

        Example:
            >>> source = await EmergentSource.connect("my_source")
            >>> # ... use source ...
            >>> source.close()

            >>> # Or with automatic cleanup:
            >>> async with await EmergentSource.connect("my_source") as source:
            ...     await source.publish("timer.tick", {"count": 1})
        """
        source = cls(name, timeout=timeout, format_=format_)
        await source._connect(socket_path)
        return source

    def publish_stats(self) -> PublishStats:
        """Snapshot of fire-and-forget outcomes. Replies can lag behind publish()."""
        return self._publishes.snapshot()

    async def publish(
        self,
        message_or_type: EmergentMessage | MessageBuilder | str,
        payload: Any = None,
    ) -> None:
        """
        Publish a message.

        Supports multiple calling patterns for maximum ergonomics:

        Args:
            message_or_type: Either a message type string, MessageBuilder, or
                             complete EmergentMessage
            payload: Optional payload when using shorthand (type string)

        Example:
            >>> # 1. Shorthand: type + payload (most common)
            >>> await source.publish("timer.tick", {"count": 1})

            >>> # 2. MessageBuilder (auto-calls .build())
            >>> await source.publish(
            ...     create_message("timer.tick")
            ...     .payload({"count": 1})
            ...     .metadata({"trace_id": "abc"})
            ... )

            >>> # 3. Complete EmergentMessage
            >>> await source.publish(message)
        """
        message: EmergentMessage

        if isinstance(message_or_type, str):
            # Shorthand: publish("type", { payload })
            message = create_message(message_or_type).payload(payload).build()
        elif isinstance(message_or_type, MessageBuilder):
            # MessageBuilder: auto-call build()
            message = message_or_type.build()
        else:
            # Already an EmergentMessage
            message = message_or_type

        await self._publish(message)

    async def publish_ack(
        self,
        message_or_type: EmergentMessage | MessageBuilder | str,
        payload: Any = None,
    ) -> None:
        """
        Publish a message with broker acknowledgment (backpressure).

        Unlike :meth:`publish`, this waits for the engine's message broker to
        confirm processing. Subscriber delivery can still fail.

        Used internally by :meth:`publish_all` and :meth:`publish_stream`.
        """
        message: EmergentMessage

        if isinstance(message_or_type, str):
            message = create_message(message_or_type).payload(payload).build()
        elif isinstance(message_or_type, MessageBuilder):
            message = message_or_type.build()
        else:
            message = message_or_type

        await self._publish_ack(message)

    async def publish_all(
        self,
        messages: Iterable[EmergentMessage | MessageBuilder],
    ) -> int:
        """
        Publish all messages from an iterable.

        Sends each message individually so subscribers begin consuming
        immediately. Stops on the first error.

        Args:
            messages: Iterable of messages to publish

        Returns:
            The number of messages successfully published.

        Example:
            >>> messages = [
            ...     create_message("record.imported").payload(record)
            ...     for record in records
            ... ]
            >>> count = await source.publish_all(messages)
        """
        count = 0
        for message in messages:
            await self.publish_ack(message)
            count += 1
        return count

    async def open_stream(
        self, topic: str, parent: EmergentMessage | None = None
    ) -> StreamPublisher:
        """Start incremental delivery and optionally inherit the parent trace."""
        return await StreamPublisher._open(self, topic, parent)

    async def publish_stream(
        self,
        messages: AsyncIterable[EmergentMessage | MessageBuilder],
    ) -> int:
        """
        Publish messages from an async iterable (stream).

        Consumes the async iterable, publishing each message individually so
        subscribers begin consuming immediately. Stops on the first publish
        error or when the iterable ends.

        Args:
            messages: Async iterable of messages to publish

        Returns:
            The number of messages successfully published.

        Example:
            >>> async def generate_messages():
            ...     for i in range(100):
            ...         yield create_message("batch.item").payload({"index": i})
            >>> count = await source.publish_stream(generate_messages())
        """
        count = 0
        async for message in messages:
            await self.publish_ack(message)
            count += 1
        return count

    async def discover(self) -> DiscoveryInfo:
        """
        Ask the engine's IPC layer what it exposes.

        The reply lists the IPC type names the engine has registered
        (``EmergentMessage``, ``SystemEvent``) and the actors it exposes over
        IPC (``message_broker``). It never lists Emergent topics such as
        ``timer.tick``, and it never lists sources, handlers or sinks.
        ``EmergentSink.get_topology()`` answers that question.

        Returns:
            Discovery information from the engine

        Example:
            >>> info = await source.discover()
            >>> print("IPC type names:", info.message_types)
            >>> print("IPC-exposed actors:", info.primitives)
        """
        return await self._discover()

    async def __aenter__(self) -> EmergentSource:
        """Enter the async context manager."""
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc_val: BaseException | None,
        exc_tb: object,
    ) -> None:
        """Exit the async context manager and disconnect."""
        await self.disconnect()
