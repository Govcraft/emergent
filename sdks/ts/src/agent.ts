/** Connection-bound Agent URI authentication. @module */
import { ProtocolError, TimeoutError } from "./errors.ts";
import type { IpcResponse } from "./types.ts";

/** Public claims the engine verified for the publishing connection. */
export interface VerifiedAgent {
  readonly uri: string;
  readonly issuer: string;
  readonly capabilities: readonly string[];
  readonly tokenId: string;
  readonly expiresAt: string;
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function text(value: unknown): value is string {
  return typeof value === "string" && !!value.trim() && !/\p{Cc}/u.test(value);
}

/** Read an engine decision. This cannot authenticate imported data. */
export function verifiedAgentFromMetadata(
  metadata: unknown,
): VerifiedAgent | undefined {
  if (!record(metadata) || !record(metadata.verified_agent)) return undefined;
  const { uri, issuer, capabilities, token_id, expires_at } =
    metadata.verified_agent;
  if (
    !text(uri) || !text(issuer) || !text(token_id) || !text(expires_at) ||
    !Array.isArray(capabilities) || !capabilities.length ||
    !capabilities.every(text)
  ) {
    return undefined;
  }
  const prefix = "agent://" + issuer + "/";
  if (
    issuer.includes("/") || !uri.startsWith(prefix) ||
    !text(uri.slice(prefix.length))
  ) {
    return undefined;
  }
  return Object.freeze({
    uri,
    issuer,
    capabilities: Object.freeze([...capabilities]),
    tokenId: token_id,
    expiresAt: expires_at,
  });
}

type Request = (
  kind: string,
  payload: Record<string, string>,
  timeout: number,
) => Promise<IpcResponse>;

function readReply(reply: IpcResponse): Record<string, unknown> {
  if (
    !reply.success || reply.error != null || reply.error_code != null ||
    !record(reply.payload) || "error" in reply.payload
  ) {
    throw new ProtocolError("Agent authentication refused");
  }
  return reply.payload;
}

/** @internal */
export async function authenticate(
  name: string,
  audience: string,
  token: string,
  sign: (data: Uint8Array<ArrayBuffer>) => Uint8Array | Promise<Uint8Array>,
  request: Request,
  timeoutMs: number,
): Promise<VerifiedAgent> {
  if (
    !/^[a-z][a-z0-9_-]{0,63}$/.test(name) || !text(audience) || !text(token)
  ) {
    throw new ProtocolError("Invalid agent authentication inputs");
  }
  const deadline = performance.now() + timeoutMs;
  const timeout = new TimeoutError("Agent authentication timed out", timeoutMs);
  const remaining = () => {
    const ms = deadline - performance.now();
    if (ms <= 0) throw timeout;
    return ms;
  };
  const reply = readReply(
    await request("AgentChallenge", { name, audience }, remaining()),
  );
  const nonce = reply.challenge;
  if (
    reply.name !== name || reply.audience !== audience || !text(nonce) ||
    !/^[0-9a-f]{64}$/.test(nonce)
  ) {
    throw new ProtocolError("Invalid agent challenge");
  }
  const data = new TextEncoder().encode(
    ["emergent-agent-v1", name, audience, nonce, token].join("\n"),
  );
  let timer: ReturnType<typeof setTimeout> | undefined;
  let bytes: Uint8Array;
  try {
    bytes = await Promise.race([
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(timeout), remaining());
      }),
      sign(data),
    ]);
  } finally {
    clearTimeout(timer);
  }
  if (!(bytes instanceof Uint8Array) || bytes.length !== 64) {
    throw new ProtocolError("Expected a 64-byte Ed25519 signature");
  }
  const signature = Array.from(bytes, (b) => b.toString(16).padStart(2, "0"))
    .join("");
  const result = readReply(
    await request("AgentAuthenticate", { token, signature }, remaining()),
  );
  const agent = verifiedAgentFromMetadata(result);
  if (!agent) throw new ProtocolError("Invalid agent authentication response");
  return agent;
}
