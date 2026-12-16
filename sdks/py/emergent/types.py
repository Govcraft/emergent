"""
Core types for the Emergent client SDK.

This module defines the public and internal types used throughout the SDK.
"""

from __future__ import annotations

import json
import re
from dataclasses import dataclass
from typing import Any, Literal, TypeGuard, cast

from pydantic import BaseModel, ConfigDict, Field

# Type alias for primitive kinds
PrimitiveKind = Literal["Source", "Handler", "Sink"]
SystemPrimitiveKind = Literal["source", "handler", "sink"]


# ============================================================================
# Public Types
# ============================================================================


@dataclass(frozen=True)
class PublishStats:
    """Outcomes of fire-and-forget publishes. Unanswered means delivery is unknown."""

    accepted: int = 0
    rejected: int = 0
    unanswered: int = 0


def _agent_text(value: object) -> TypeGuard[str]:
    return (
        isinstance(value, str)
        and bool(value.strip())
        and not re.search(r"[\x00-\x1f\x7f-\x9f]", value)
    )


@dataclass(frozen=True)
class VerifiedAgent:
    """Public claims verified by the engine for the publishing connection."""

    uri: str
    issuer: str
    capabilities: tuple[str, ...]
    token_id: str
    expires_at: str

    @classmethod
    def from_metadata(cls, metadata: Any) -> VerifiedAgent | None:
        """Read an engine decision. This cannot authenticate imported data."""
        agent = metadata.get("verified_agent") if isinstance(metadata, dict) else None
        if not isinstance(agent, dict):
            return None
        uri, issuer = agent.get("uri"), agent.get("issuer")
        token_id, expiry = agent.get("token_id"), agent.get("expires_at")
        caps = agent.get("capabilities")
        if not isinstance(caps, list) or not caps or not all(map(_agent_text, caps)):
            return None
        if not _agent_text(uri) or not _agent_text(issuer):
            return None
        if not _agent_text(token_id) or not _agent_text(expiry):
            return None
        prefix = f"agent://{issuer}/"
        if "/" in issuer or not uri.startswith(prefix) or not _agent_text(uri[len(prefix) :]):
            return None
        return cls(uri, issuer, tuple(caps), token_id, expiry)


class EmergentMessage(BaseModel):
    """
    Standard Emergent message envelope.

    Messages are immutable once created. Use `create_message()` to create
    new messages with the fluent builder pattern.

    Attributes:
        id: Unique message ID (MTI format: msg_<timestamp_hex><random_hex>)
        message_type: Message type for routing (e.g., "timer.tick")
        source: Source client that published this message
        correlation_id: Optional correlation ID for request-response patterns
        causation_id: Optional causation ID (ID of message that triggered this one)
        timestamp_ms: Timestamp when message was created (Unix ms)
        payload: User-defined payload
        metadata: Optional metadata for tracing/debugging

    Example:
        >>> msg = EmergentMessage(
        ...     id="msg_abc123",
        ...     message_type="timer.tick",
        ...     source="timer_service",
        ...     timestamp_ms=1234567890123,
        ...     payload={"count": 1},
        ... )
        >>> data = msg.payload_as(dict)
    """

    model_config = ConfigDict(frozen=True, extra="forbid")

    id: str
    message_type: str
    source: str
    correlation_id: str | None = None
    causation_id: str | None = None
    timestamp_ms: int
    payload: Any = None
    metadata: dict[str, Any] | None = None

    @property
    def verified_agent(self) -> VerifiedAgent | None:
        """Return the publisher's verified identity on a trusted engine connection."""
        return VerifiedAgent.from_metadata(self.metadata)

    def payload_as[T](self, model: type[T]) -> T:
        """
        Get the payload as a specific type.

        If the payload is a dict and `model` is a Pydantic BaseModel,
        it will be validated and converted. Otherwise, the payload
        is cast directly.

        Args:
            model: The type to convert the payload to

        Returns:
            The payload as the specified type

        Example:
            >>> class SensorReading(BaseModel):
            ...     value: float
            ...     unit: str
            >>> reading = msg.payload_as(SensorReading)
            >>> print(reading.value, reading.unit)
        """
        if isinstance(self.payload, dict) and issubclass(model, BaseModel):
            return model.model_validate(self.payload)
        return cast("T", self.payload)

    def to_wire(self) -> WireMessage:
        """Convert to wire format for serialization."""
        return WireMessage(
            id=self.id,
            message_type=self.message_type,
            source=self.source,
            correlation_id=self.correlation_id,
            causation_id=self.causation_id,
            timestamp_ms=self.timestamp_ms,
            payload=self.payload,
            metadata=self.metadata,
        )

    @classmethod
    def from_wire(cls, wire: WireMessage) -> EmergentMessage:
        """Create from wire format."""
        return cls(
            id=wire.id,
            message_type=wire.message_type,
            source=wire.source,
            correlation_id=wire.correlation_id,
            causation_id=wire.causation_id,
            timestamp_ms=wire.timestamp_ms,
            payload=wire.payload,
            metadata=wire.metadata if isinstance(wire.metadata, dict) else None,
        )

    def has_stdout_payload(self) -> bool:
        """Check whether this message has an exec-source payload shape."""
        return isinstance(self.payload, dict) and isinstance(self.payload.get("stdout"), str)

    def unwrap_stdout(self) -> EmergentMessage:
        """Unwrap an exec-source payload by extracting and parsing the stdout field.

        If the payload is a dict with a ``stdout`` string key, parses the string
        as JSON.  Returns a new message with the parsed payload, or the original
        message unchanged if the payload doesn't have the exec-source shape.
        """
        if not self.has_stdout_payload():
            return self

        raw: str = self.payload["stdout"]
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError:
            parsed = raw

        return self.model_copy(update={"payload": parsed})


class PrimitiveInfo(BaseModel):
    """
    Information about a registered primitive.

    Attributes:
        name: Name of the primitive
        kind: Type of primitive (Source, Handler, Sink), or None when the
            engine does not report one. A discovery response names each entry
            and says nothing about its kind.
    """

    model_config = ConfigDict(frozen=True)

    name: str
    kind: PrimitiveKind | None = None


class DiscoveryInfo(BaseModel):
    """
    What the engine's IPC layer reports about itself.

    This describes the transport, not the workflow. It never lists Emergent
    topics such as ``timer.tick``, and it never lists sources, handlers or
    sinks. Ask ``EmergentSink.get_topology()`` for the primitives and the
    topics they publish and subscribe to.

    Attributes:
        message_types: IPC type names the engine has registered, such as
            ``EmergentMessage`` and ``SystemEvent``. These are transport
            envelope names, not topics.
        primitives: Actors the engine exposes over IPC, such as
            ``message_broker``. These are engine internals, not the
            primitives in the config.
    """

    model_config = ConfigDict(frozen=True)

    message_types: tuple[str, ...]
    primitives: tuple[PrimitiveInfo, ...]


class ConnectOptions(BaseModel):
    """
    Options for connecting to the Emergent engine.

    Attributes:
        socket_path: Custom socket path (overrides EMERGENT_SOCKET env var)
        timeout: Connection timeout in seconds (default: 30.0)
    """

    socket_path: str | None = None
    timeout: float = 30.0


# ============================================================================
# System Event Types
# ============================================================================


class SystemEventPayload(BaseModel):
    """
    Payload for system lifecycle events.

    This represents the payload for `system.started.*`, `system.stopped.*`,
    and `system.error.*` events. The presence of specific fields varies:

    - `system.started.*`: Always has `pid`, never has `error`
    - `system.stopped.*`: May have `pid`, never has `error`
    - `system.error.*`: May have `pid`, always has `error`

    Attributes:
        name: Name of the primitive
        kind: Kind of the primitive ("source", "handler", or "sink")
        pid: Process ID if available
        publishes: Message types this primitive publishes
        subscribes: Message types this primitive subscribes to
        error: Error message if this is an error event

    Example:
        >>> if msg.message_type.startswith("system.started."):
        ...     payload = msg.payload_as(SystemEventPayload)
        ...     print(f"{payload.name} ({payload.kind}) started")
    """

    model_config = ConfigDict(frozen=True, extra="ignore")

    name: str
    kind: SystemPrimitiveKind
    pid: int | None = None
    publishes: list[str] = Field(default_factory=list)
    subscribes: list[str] = Field(default_factory=list)
    error: str | None = None

    def is_source(self) -> bool:
        """Return True if the primitive is a source."""
        return self.kind == "source"

    def is_handler(self) -> bool:
        """Return True if the primitive is a handler."""
        return self.kind == "handler"

    def is_sink(self) -> bool:
        """Return True if the primitive is a sink."""
        return self.kind == "sink"

    def is_error(self) -> bool:
        """Return True if this is an error event."""
        return self.error is not None


class SystemShutdownPayload(BaseModel):
    """
    Payload for `system.shutdown` events.

    This is sent by the engine when it is shutting down, signaling
    all primitives to gracefully stop. The shutdown is phased:
    1. Sources receive shutdown first
    2. Handlers receive shutdown after sources exit
    3. Sinks receive shutdown after handlers exit

    Attributes:
        kind: The type of primitive this shutdown is targeting

    Example:
        >>> if msg.message_type == "system.shutdown":
        ...     payload = msg.payload_as(SystemShutdownPayload)
        ...     if payload.is_handler_shutdown():
        ...         print("Time to gracefully exit!")
    """

    model_config = ConfigDict(frozen=True, extra="ignore")

    kind: SystemPrimitiveKind

    def is_source_shutdown(self) -> bool:
        """Return True if this shutdown is targeting sources."""
        return self.kind == "source"

    def is_handler_shutdown(self) -> bool:
        """Return True if this shutdown is targeting handlers."""
        return self.kind == "handler"

    def is_sink_shutdown(self) -> bool:
        """Return True if this shutdown is targeting sinks."""
        return self.kind == "sink"


# ============================================================================
# Internal Types (wire format)
# ============================================================================


class WireMessage(BaseModel):
    """
    Wire format message (snake_case for JSON serialization).

    This matches the format expected by the Rust server. A field this SDK does
    not know is ignored, so an engine that adds one to the envelope does not
    silence subscribers built against an older SDK.
    """

    model_config = ConfigDict(extra="ignore")

    id: str
    message_type: str
    source: str
    correlation_id: str | None = None
    causation_id: str | None = None
    timestamp_ms: int
    payload: Any = None
    metadata: Any | None = None


class IpcEnvelope(BaseModel):
    """Request envelope sent to the server."""

    correlation_id: str
    target: str
    message_type: str
    payload: Any
    expects_reply: bool = True


class IpcResponse(BaseModel):
    """
    Response from the server.

    The body of a ``RESPONSE`` frame and of an ``ERROR`` frame. The engine's
    subscription and discovery responses share these fields and add their own
    beside them, so extra fields are kept for the caller that knows the shape.
    """

    model_config = ConfigDict(extra="allow")

    correlation_id: str
    success: bool
    payload: Any | None = None
    error: str | None = None
    error_code: str | None = None


class IpcSubscribeRequest(BaseModel):
    """Subscribe request payload."""

    correlation_id: str
    message_types: list[str]


class IpcPatternSubscribeRequest(BaseModel):
    """Pattern subscribe request payload.

    Patterns are a prefix followed by one ``*``, or ``*`` alone.
    """

    correlation_id: str
    patterns: list[str]


class IpcSubscriptionResponse(BaseModel):
    """Subscription response."""

    success: bool
    subscribed_types: list[str]
    error: str | None = None


class IpcPatternSubscriptionResponse(BaseModel):
    """Pattern subscription response."""

    correlation_id: str
    success: bool
    subscribed_patterns: list[str] = []
    error: str | None = None


class IpcPushNotification(BaseModel):
    """Push notification from subscriptions."""

    notification_id: str
    message_type: str
    payload: Any
    source_actor: str | None = None
    timestamp_ms: int = 0


class IpcDiscoverRequest(BaseModel):
    """Discovery request payload."""

    correlation_id: str
    include_actors: bool = True
    include_message_types: bool = True


class IpcActorInfo(BaseModel):
    """An actor the engine exposes over IPC."""

    name: str
    ern: str | None = None


class IpcDiscoverResponse(BaseModel):
    """
    Discovery response.

    The engine writes these fields at the top level of the frame body, beside
    ``correlation_id`` and ``success``, and not under ``payload``.
    """

    correlation_id: str
    success: bool
    error: str | None = None
    protocol_version: dict[str, Any] | None = None
    actors: list[IpcActorInfo] | None = None
    message_types: list[str] | None = None


# ============================================================================
# Topology Types
# ============================================================================

# State of a registered primitive
PrimitiveState = Literal[
    "configured", "starting", "running", "stopping", "stopped", "failed", "external"
]


class TopologyPrimitive(BaseModel):
    """
    Information about a primitive in the topology.

    Attributes:
        name: Name of the primitive
        kind: Type of primitive (source, handler, sink)
        state: Current state of the primitive
        publishes: Message types this primitive publishes
        subscribes: Message types this primitive subscribes to
        pid: Process ID if available
        error: Error message if in failed state
    """

    model_config = ConfigDict(frozen=True)

    name: str
    kind: str
    state: PrimitiveState
    publishes: tuple[str, ...] = ()
    subscribes: tuple[str, ...] = ()
    pid: int | None = None
    error: str | None = None


class TopologyState(BaseModel):
    """
    Current topology state from the engine.

    Attributes:
        primitives: List of all primitives in the topology
    """

    model_config = ConfigDict(frozen=True)

    primitives: tuple[TopologyPrimitive, ...]
