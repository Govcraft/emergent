# Verify agent identities on Emergent connections

Use an [Agent URI](https://github.com/Govcraft/agent-uri-rs) when a consumer needs to know which agent published an event. A trust root signs a time-limited attestation that binds a URI, an audience and capabilities to the agent's public key. Emergent challenges the connecting process to prove it holds the matching private key. It records the result on messages from that connection.

The topology still controls access. For example, an assistant can propose an action and receive triage decisions. Only the policy handlers should be able to publish an authorization decision.

This feature is opt-in. Use engine and SDK 0.17.0 or later. The engine verifies signatures locally using configured public keys. No identity service or network lookup is required.

## Set up an external agent

These commands use the `agent-uri` CLI 0.5.1, a shell, Cargo, uv and sqlite3. Run them from the Emergent checkout. The commands create temporary credentials so you can check the integration without touching a running engine.

### Issue a short-lived credential

For this local check, generate both keys in a private directory. In production, keep the issuer key with the issuer and the agent key with the agent. Give the issuer only the agent's public key.

```bash
umask 077
work=$(mktemp -d)
agent-uri key generate --out "$work/issuer.key"
agent-uri key generate --out "$work/assistant.key"
issuer_public=$(agent-uri key public --key "$work/issuer.key")
agent_public=$(agent-uri key public --key "$work/assistant.key")
uri=agent://agents.example/assistant/chat/llm_chat_01h455vb4pex5vsknk084sn02q
agent-uri attest issue --key "$work/issuer.key" \
  --agent "$uri" --agent-key "$agent_public" \
  --capability assistant/chat/propose --audience emergent:work --ttl 15m \
  > "$work/assistant.token"
```

Choose an audience unique to the intended engine or trust domain. The token must explicitly name it. A token issued without an audience cannot log in.

### Grant exact topics

This configuration uses a private socket and event store. Only the public issuer key goes in TOML. `enforce_declarations = "strict"` is required. The separate `authenticate_connections = "strict"` check limits unmanaged peers to the engine's operating-system user.

```bash
cat > "$work/emergent.toml" <<EOF
[engine]
socket_path = "$work/engine.sock"
api_port = 0
enforce_declarations = "strict"
authenticate_connections = "strict"

[event_store]
sqlite_path = "$work/events.db"
json_log_dir = "$work/logs"

[agent_identity]
audience = "emergent:work"
trusted_roots = { "agents.example" = ["$issuer_public"] }
revoked_tokens = []
revoked_keys = []

[agent_identity.external.assistant]
uri = "$uri"
capability = "assistant/chat/propose"
publishes = ["action.proposed"]
subscribes = ["triage.confident"]
EOF
cargo build --locked -p emergent-engine
target/debug/emergent validate --config "$work/emergent.toml" --json
target/debug/emergent --log-stdout --config "$work/emergent.toml" &
engine_pid=$!
```

Wait for `Engine ready`. An external name must be unique across sources, handlers and sinks. Omitted topic lists grant nothing. Use exact application topics. Wildcards and `system.*` entries are rejected. The engine allows the SDK's `system.shutdown` subscription automatically.

### Prove possession and publish

Run this in the same shell. The Python signer uses `cryptography` for this check. The SDK accepts a signing callback so the private key can stay in a credential provider.

```bash
uv run --project sdks/py --frozen --with cryptography python - "$work" <<'PY'
import asyncio
import sys
from pathlib import Path
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from emergent import EmergentHandler, PublishError

async def main(directory):
    token = (directory / "assistant.token").read_text().strip()
    seed = bytes.fromhex((directory / "assistant.key").read_text())
    key = Ed25519PrivateKey.from_private_bytes(seed)
    socket = str(directory / "engine.sock")
    async with await EmergentHandler.connect("assistant", socket_path=socket) as client:
        agent = await client.authenticate_agent("emergent:work", token, key.sign)
        print("Authenticated", agent.uri)
        async with await client.subscribe("triage.confident"):
            await client.publish_ack("action.proposed", {"action": "draft_reply"})
            try:
                await client.publish_ack("authorization.granted", {})
            except PublishError:
                print("Authorization correctly refused")
            else:
                raise RuntimeError("Unexpected authorization grant")

asyncio.run(main(Path(sys.argv[1])))
PY
kill -TERM "$engine_pid"
wait "$engine_pid"
```

Check that the engine recorded the agent URI on the proposal. This query should return one row. Delete the temporary credential directory when finished.

```bash
sqlite3 "$work/events.db" "
  SELECT message_type, source, json_extract(metadata_json, '$.verified_agent.uri')
  FROM events WHERE message_type IN ('action.proposed', 'authorization.granted')"
```

## Require proof from a managed primitive

To protect a primitive launched by the engine, bind its existing name under `primitives`. For example, to require the same proof from an existing handler named `reviewer`, add the following binding under the same `[agent_identity]` policy. Remove the external binding if only that handler should use the credential.

```toml
[agent_identity.primitives.reviewer]
uri = "agent://agents.example/assistant/chat/llm_chat_01h455vb4pex5vsknk084sn02q"
capability = "assistant/chat/propose"
```

The engine must recognize the connecting process as `reviewer` and verify its proof. The handler must call the SDK authentication method itself. Keep `publishes` and `subscribes` in the existing `[[handlers]]` entry. A sink still cannot publish application events. Primitives without a binding continue to use process identity and declarations.

Agent identity disables the fallback to self-reported process names on platforms without process ancestry lookup. If a launcher hides a managed child's identity there, point `path` at the executable that opens the socket.

## Use the verified publisher

| SDK | Authenticate immediately after connecting | Read the publishing agent |
| --- | --- | --- |
| [Rust](../sdks/rust/README.md#authenticate-an-agent) | `client.authenticate_agent(audience, token, sign).await?` | `message.verified_agent()` |
| [Python](../sdks/py/README.md#authenticate-an-agent) | `await client.authenticate_agent(audience, token, sign)` | `message.verified_agent` |
| [TypeScript](../sdks/ts/README.md#authenticate-an-agent) | `await client.authenticateAgent(audience, token, sign)` | `message.verifiedAgent` |
| [Go](../sdks/go/README.md#authenticate-an-agent) | `client.AuthenticateAgent(ctx, audience, token, sign)` | `message.VerifiedAgent()` |
| [C#](sdks/csharp.md#authenticate-an-agent) | `await client.AuthenticateAgentAsync(audience, token, sign)` | `message.VerifiedAgent` |

The engine sets `EMERGENT_SOCKET` for managed processes. External agents should pass the socket path when connecting or set `EMERGENT_SOCKET` to the trusted socket path before using the SDK examples.

Use explicit connections and subscribe with explicit topics after authentication. Convenience helpers that subscribe before invoking your code cannot complete this handshake. Discard a connection after a failed or cancelled login. Each new socket needs a fresh proof.

The engine sets `metadata.verified_agent` before delivering the message or writing it to SQLite and JSONL. The record contains `uri`, `issuer`, `capabilities`, `token_id` and `expires_at`. The attested capabilities describe the credential. The topology determines topic permissions. The engine removes any caller-supplied value at this reserved key, even when identity is disabled. Other metadata and the payload stay intact. Verified publishers must use an object for metadata or omit it.

Trust this record only on messages from a trusted engine running this code or its protected event store. It describes the immediate publishing connection at the time of admission. There is no signature over the message body. Forwarding a message gives it the forwarder's identity, if any. Treat all payload fields as untrusted, including any similarly named identity fields. Older rows and imported messages have no such guarantee.

## Operate the trust policy

- Pin one or more Ed25519 public keys per trust root. Use the CLI's 64 hex digits or the attestation library's padded standard base64. During rotation, list both keys while previously issued credentials remain valid.
- Use canonical Agent URIs without a query or fragment. The required capability must equal or descend from the URI's capability path. The token must cover it. A signed capability never adds a topic.
- Put withdrawn token IDs (`jti`) in `revoked_tokens`. Put compromised issuer or agent public keys in `revoked_keys`. Restart the engine to apply changes and end existing sessions. No live registry is queried.
- At credential expiry, the engine refuses new publishes and subscriptions and stops delivery on existing subscriptions. Connect again with a current credential. Expiry does not retract messages already accepted or queued.
- Protect the Unix socket, credential files and event store. Authenticate only to a trusted engine. These settings apply to the IPC connection. Ordinary local clients retain protocol discovery and topology queries under their own names. The HTTP API has separate [access controls](configuration.md#engine-section).

## Upgrade an existing deployment

Leave `[agent_identity]` out until the participating clients support the handshake. First check your topology with [declaration enforcement](configuration.md#engine-section) in `warn` mode and correct undeclared topics. Then enable strict declarations and add the agent bindings. Move any application data that used `metadata.verified_agent` to another key before upgrading the engine.

Rust code constructing `EmergentConfig` with an exhaustive struct literal must add `agent_identity: None` for an ordinary topology. Exhaustive matches on `IssueCode` must cover `InvalidAgentIdentity`.

## Wire protocol

Use two private IPC requests to `message_broker` with `expects_reply = true`, no stream and distinct correlation IDs. The engine registers these message types only when the policy is enabled.

1. Send `AgentChallenge` with `{"name":"assistant","audience":"emergent:work"}`. Check that the reply echoes both values and carries `challenge` as 64 lowercase hex characters. The engine generates 32 random bytes for this socket. The challenge expires after 30 seconds.
2. Join the five lines below with LF, encode as UTF-8 without a final newline and sign with the agent's Ed25519 key. Use the challenge as hex text and the exact PASETO v4.public token.

```text
emergent-agent-v1
<name>
<audience>
<challenge>
<token>
```

3. Send `AgentAuthenticate` with `token` and the 64-byte detached `signature` encoded as 128 hex characters. The engine consumes the challenge on the first proof attempt. Check the IPC success flag, reject errors and require a complete `verified_agent` in the reply payload.

Neither request is published as an event. The engine retains the verified public claims on the connection. It does not store the token, proof or private key in the event store.
