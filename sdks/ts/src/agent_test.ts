import { assertEquals, assertRejects } from "@std/assert";
import { authenticate, verifiedAgentFromMetadata } from "./agent.ts";
import { ProtocolError, TimeoutError } from "./errors.ts";
import { EmergentMessage } from "./types.ts";

const agent = {
  uri:
    "agent://agents.example/assistant/chat/llm_chat_01h455vb4pex5vsknk084sn02q",
  issuer: "agents.example",
  capabilities: ["assistant/chat"],
  token_id: "attestation",
  expires_at: "2027-01-01T00:00:00Z",
};
const challenge = {
  name: "assistant",
  audience: "fabric",
  challenge: "ab".repeat(32),
};
const reply = (payload: unknown) =>
  Promise.resolve({ success: true, correlation_id: "req", payload });

Deno.test("proves possession over the entire challenge and token", async () => {
  const metadata = { verified_agent: agent };
  const calls: string[] = [];
  const verified = await authenticate(
    "assistant",
    "fabric",
    "token",
    (data) => {
      assertEquals(
        new TextDecoder().decode(data),
        "emergent-agent-v1\nassistant\nfabric\n" + challenge.challenge +
          "\ntoken",
      );
      return Promise.resolve(new Uint8Array(64).fill(10));
    },
    (kind, fields) => {
      calls.push(kind);
      if (kind === "AgentChallenge") {
        assertEquals(fields, { name: "assistant", audience: "fabric" });
        return reply(challenge);
      }
      assertEquals(fields, { token: "token", signature: "0a".repeat(64) });
      return reply(metadata);
    },
    1000,
  );
  assertEquals(calls, ["AgentChallenge", "AgentAuthenticate"]);
  const msg = new EmergentMessage({
    id: "msg",
    messageType: "a.b",
    source: "assistant",
    timestampMs: 1,
    payload: null,
    metadata,
  });
  assertEquals(msg.verifiedAgent, verified);
  assertEquals(verified.tokenId, "attestation");
  assertEquals(verified.capabilities, ["assistant/chat"]);
});

Deno.test("rejects unexpected challenges before signing", async () => {
  for (
    const fields of [{ name: "other" }, { audience: "other" }, {
      challenge: "z".repeat(64),
    }, { error: "token" }]
  ) {
    const error = await assertRejects(
      () =>
        authenticate("assistant", "fabric", "token", () => {
          throw new Error("unexpected call to signer");
        }, () =>
          reply({ ...challenge, ...fields }), 1000),
      ProtocolError,
    );
    assertEquals(error.message.includes("token"), false);
  }
});

Deno.test("limits the time available to an async signer", async () => {
  await assertRejects(
    () =>
      authenticate(
        "assistant",
        "fabric",
        "token",
        () => new Promise<Uint8Array>(() => {}),
        () => reply(challenge),
        15,
      ),
    TimeoutError,
  );
});

Deno.test("ignores malformed agent metadata", () => {
  for (
    const fields of [{ issuer: "other" }, { uri: "" }, { capabilities: [null] }]
  ) {
    assertEquals(
      verifiedAgentFromMetadata({ verified_agent: { ...agent, ...fields } }),
      undefined,
    );
  }
});
