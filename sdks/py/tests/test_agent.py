"""Connection-bound proof uses private requests with a fresh challenge."""

import asyncio
from typing import Any

import pytest

from emergent import EmergentMessage, ProtocolError, VerifiedAgent
from emergent._protocol import MessageType

from .test_error_frames import connected_client, wait_for_frame

AGENT = {
    "uri": "agent://agents.example/assistant/chat/llm_chat_01h455vb4pex5vsknk084sn02q",
    "issuer": "agents.example",
    "capabilities": ["assistant/chat"],
    "token_id": "attestation",
    "expires_at": "2027-01-01T00:00:00Z",
}
CHALLENGE = {"name": "py54", "audience": "fabric", "challenge": "ab" * 32}


async def test_proves_possession_on_the_connected_socket() -> None:
    client, writer = connected_client()

    def sign(data: bytes) -> bytes:
        assert data == b"emergent-agent-v1\npy54\nfabric\n" + b"ab" * 32 + b"\ntoken"
        return bytes(range(64))

    task = asyncio.create_task(client.authenticate_agent("fabric", "token", sign))
    for i, (kind, fields, reply) in enumerate(
        [
            ("AgentChallenge", {"name": "py54", "audience": "fabric"}, CHALLENGE),
            (
                "AgentAuthenticate",
                {"token": "token", "signature": bytes(range(64)).hex()},
                {"verified_agent": AGENT},
            ),
        ]
    ):
        await wait_for_frame(writer, i + 1)
        opcode, frame = writer.sent(i)
        assert opcode == MessageType.REQUEST
        assert frame["target"] == "message_broker"
        assert frame["message_type"] == kind
        assert frame["expects_reply"] is True
        assert frame["payload"] == fields
        client._handle_frame(
            MessageType.RESPONSE,
            {"correlation_id": frame["correlation_id"], "success": True, "payload": reply},
        )
    identity = await task
    assert isinstance(identity, VerifiedAgent)
    message = EmergentMessage(
        id="id",
        source="py54",
        message_type="a.b",
        timestamp_ms=1,
        metadata={"verified_agent": AGENT},
    )
    assert message.verified_agent == identity
    assert identity.capabilities == ("assistant/chat",)
    assert not client._pending_requests


@pytest.mark.parametrize(
    "changes",
    [{"audience": "elsewhere"}, {"name": "other"}, {"challenge": "x" * 64}, {"error": "token"}],
)
async def test_checks_the_challenge_before_signing(changes: dict[str, Any]) -> None:
    client, writer = connected_client()

    def reject(_: bytes) -> bytes:
        raise AssertionError("Unexpected call to signer")

    task = asyncio.create_task(client.authenticate_agent("fabric", "token", reject))
    await wait_for_frame(writer)
    client._handle_frame(
        MessageType.RESPONSE,
        {
            "correlation_id": writer.sent()[1]["correlation_id"],
            "success": True,
            "payload": {**CHALLENGE, **changes},
        },
    )
    with pytest.raises(ProtocolError) as exc:
        await task
    assert "token" not in str(exc.value)
    assert len(writer.frames) == 1


@pytest.mark.parametrize("changes", [{"issuer": "other"}, {"capabilities": [None]}, {"uri": ""}])
def test_ignores_malformed_metadata(changes: dict[str, Any]) -> None:
    assert VerifiedAgent.from_metadata({"verified_agent": {**AGENT, **changes}}) is None
