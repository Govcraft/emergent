"""
Emergent Python SDK - Event-driven workflow platform client.

Three primitives for building Emergent clients:
- EmergentSource: Publish messages (Sources can only publish)
- EmergentHandler: Subscribe and publish (Handlers do both)
- EmergentSink: Subscribe only (Sinks consume messages)

Example (Simple Sink - 3 lines):
    >>> from emergent import EmergentSink
    >>>
    >>> async for msg in EmergentSink.messages("my_sink", ["timer.tick"]):
    ...     print(msg.payload)

Example (Handler with causation):
    >>> from emergent import EmergentHandler, create_message
    >>>
    >>> async with await EmergentHandler.connect("processor") as handler:
    ...     async with await handler.subscribe(["raw.event"]) as stream:
    ...         async for msg in stream:
    ...             await handler.publish(
    ...                 create_message("processed.event")
    ...                 .caused_by(msg.id)
    ...                 .payload({"processed": True})
    ...             )
"""

__version__ = "0.17.0"

# Types
# Protocol utilities (for advanced users)
from emergent._client import get_socket_path, socket_exists
from emergent._protocol import Format, generate_message_id

# Indexed push streams
from emergent.chunked import StreamEvent, StreamPublisher, StreamSubscriber

# Errors
from emergent.errors import (
    ConnectionError,
    DiscoveryError,
    DisposedError,
    EmergentError,
    ProtocolError,
    PublishError,
    SocketNotFoundError,
    StreamError,
    SubscriptionError,
    TimeoutError,
    ValidationError,
)
from emergent.handler import EmergentHandler

# Helpers
from emergent.helpers import (
    HelperError,
    run_handler,
    run_sink,
    run_source,
)

# Message Building
from emergent.message import (
    MessageBuilder,
    create_message,
)
from emergent.reconnect import (
    ReconnectPolicy,
    run_reconnecting_handler,
    run_reconnecting_sink,
    run_reconnecting_source,
)
from emergent.sink import EmergentSink
from emergent.source import EmergentSource

# Stream
from emergent.stream import MessageStream

# Subscription topic rules
from emergent.topics import (
    MAX_PATTERN_LEN,
    classify_topic,
    pattern_prefix,
    topic_matches,
)
from emergent.types import (
    DiscoveryInfo,
    EmergentMessage,
    PrimitiveInfo,
    PublishStats,
    SystemEventPayload,
    SystemShutdownPayload,
    TopologyPrimitive,
    TopologyState,
    VerifiedAgent,
)

__all__ = [
    "MAX_PATTERN_LEN",
    "ConnectionError",
    "DiscoveryError",
    "DiscoveryInfo",
    "DisposedError",
    # Errors
    "EmergentError",
    "EmergentHandler",
    # Types
    "EmergentMessage",
    "EmergentSink",
    # Primitives
    "EmergentSource",
    "Format",
    "HelperError",
    "MessageBuilder",
    # Stream
    "MessageStream",
    "PrimitiveInfo",
    "ProtocolError",
    "PublishError",
    "PublishStats",
    "ReconnectPolicy",
    "SocketNotFoundError",
    "StreamError",
    "StreamEvent",
    "StreamPublisher",
    "StreamSubscriber",
    "SubscriptionError",
    # System Event Types
    "SystemEventPayload",
    "SystemShutdownPayload",
    "TimeoutError",
    # Topology Types
    "TopologyPrimitive",
    "TopologyState",
    "ValidationError",
    "VerifiedAgent",
    # Version
    "__version__",
    # Subscription topics
    "classify_topic",
    # Message building
    "create_message",
    "generate_message_id",
    # Utilities
    "get_socket_path",
    "pattern_prefix",
    # Helpers
    "run_handler",
    "run_reconnecting_handler",
    "run_reconnecting_sink",
    "run_reconnecting_source",
    "run_sink",
    "run_source",
    "socket_exists",
    "topic_matches",
]
