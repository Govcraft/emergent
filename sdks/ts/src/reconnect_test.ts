/** Exercise the public runners with the same framed protocol as the engine. */
import { assert, assertEquals, assertRejects } from "@std/assert";
import {
  ConnectionError,
  type EmergentSource,
  type ReconnectPolicy,
  runReconnectingHandler,
  runReconnectingSink,
  runReconnectingSource,
  SocketNotFoundError,
  SubscriptionError,
  TimeoutError,
} from "../mod.ts";
import {
  encodeFrame,
  FORMAT_JSON,
  MSG_TYPE_DISCOVER,
  MSG_TYPE_ERROR,
  MSG_TYPE_PUSH,
  MSG_TYPE_REQUEST,
  MSG_TYPE_RESPONSE,
  MSG_TYPE_SUBSCRIBE,
  MSG_TYPE_SUBSCRIBE_PATTERNS,
  tryDecodeFrame,
} from "./protocol.ts";

type Body = Record<string, unknown>;

class Peer {
  closed = false;
  #ended = false;
  #incoming!: ReadableStreamDefaultController<Uint8Array>;
  #outgoing!: ReadableStreamDefaultController<Uint8Array>;
  #input = new ReadableStream<Uint8Array>({
    start: (controller) => {
      this.#incoming = controller;
    },
  }).getReader();
  #output = new ReadableStream<Uint8Array>({
    start: (controller) => {
      this.#outgoing = controller;
    },
  }).getReader();

  async read(buffer: Uint8Array): Promise<number | null> {
    const { value, done } = await this.#input.read();
    if (done) return null;
    buffer.set(value);
    return value.length;
  }

  write(bytes: Uint8Array): Promise<number> {
    if (this.#ended) {
      return Promise.reject(new Deno.errors.BrokenPipe("peer closed"));
    }
    this.#outgoing.enqueue(bytes);
    return Promise.resolve(bytes.length);
  }

  close() {
    this.eof();
    this.#outgoing.close();
    this.closed = true;
  }

  eof() {
    if (!this.#ended) this.#incoming.close();
    this.#ended = true;
  }

  async receive(type: number): Promise<Body> {
    const { value } = await this.#output.read();
    assert(value);
    const frame = tryDecodeFrame(value);
    assert(frame);
    assertEquals(frame.msgType, type);
    return frame.payload as Body;
  }

  send(type: number, body: Body) {
    this.#incoming.enqueue(encodeFrame(type, body, FORMAT_JSON));
  }

  refuse(code = "CONNECTION_LIMIT_REACHED") {
    this.send(MSG_TYPE_ERROR, {
      correlation_id: "__acton_connection_rejected__",
      error_code: code,
      error: "full",
      success: false,
    });
    this.eof();
  }

  ok(request: Body) {
    this.send(MSG_TYPE_RESPONSE, {
      correlation_id: request.correlation_id,
      success: true,
    });
  }

  async subscribe(patterns = false) {
    const exact = await this.receive(MSG_TYPE_SUBSCRIBE);
    assertEquals(exact.message_types, ["task.input", "system.shutdown"]);
    this.ok(exact);
    if (patterns) {
      const pattern = await this.receive(MSG_TYPE_SUBSCRIBE_PATTERNS);
      assertEquals(pattern.patterns, ["task.*"]);
      this.ok(pattern);
    }
  }

  push(topic: string, payload: Body) {
    this.send(MSG_TYPE_PUSH, {
      notification_id: "push_1",
      message_type: topic,
      payload: {
        id: "msg_01m2xt2bjje7gtk69d6b7zqcdp",
        message_type: topic,
        source: "test",
        timestamp_ms: 1758318001000,
        payload,
      },
    });
  }
}

const policy: ReconnectPolicy = {
  initialBackoffMs: 5,
  maxBackoffMs: 10,
  attemptTimeoutMs: 500,
  resubscribe: true,
  socketPath: new URL(import.meta.url).pathname,
};

// CI grants no filesystem writes for a Unix listener. Replace only the dial,
// leaving stat, the reader, request timers and both wire formats intact.
async function withPeers(
  peers: (Peer | Promise<Peer>)[],
  body: () => Promise<void>,
) {
  const descriptor = Object.getOwnPropertyDescriptor(Deno, "connect")!;
  const log = Deno.env.get("EMERGENT_LOG");
  let attempts = 0;
  Deno.env.set("EMERGENT_LOG", "off");
  Object.defineProperty(Deno, "connect", {
    configurable: true,
    value: () => {
      const peer = peers[attempts++];
      assert(peer, "unexpected extra connection");
      return Promise.resolve(peer);
    },
  });
  try {
    await body();
    assertEquals(attempts, peers.length);
    for (const peer of peers) assert((await peer).closed);
  } finally {
    Object.defineProperty(Deno, "connect", descriptor);
    if (log === undefined) Deno.env.delete("EMERGENT_LOG");
    else Deno.env.set("EMERGENT_LOG", log);
  }
}

Deno.test("handler restores original subscriptions without replay", async () => {
  const full = new Peer(), first = new Peer(), second = new Peer();
  full.refuse();
  await withPeers([full, first, second], async () => {
    const topics = ["task.input", "task.*"];
    const seen: unknown[] = [];
    const running = runReconnectingHandler(
      "worker",
      topics,
      async (msg, client) => {
        seen.push(msg.payload);
        topics.length = 0;
        const publish = () => client.publishAck("task.result", msg.payload);
        if (seen.length === 1) {
          await assertRejects(publish, ConnectionError);
        } else {
          await publish();
        }
      },
      policy,
    );

    for (const [index, peer] of [first, second].entries()) {
      await peer.subscribe(true);
      peer.push("system.shutdown", { kind: "sink" });
      peer.push("task.input", { index });
      const request = await peer.receive(MSG_TYPE_REQUEST);
      const envelope = request.payload as { inner: Body };
      assertEquals(envelope.inner.payload, { index });
      if (peer === second) {
        peer.ok(request);
        peer.push("system.shutdown", { kind: "Handler" });
      }
      peer.eof();
    }
    await running;
    assertEquals(seen, [{ index: 0 }, { index: 1 }]);
  });
});

Deno.test("source is called once per admitted connection", async () => {
  const full = new Peer(), first = new Peer(), second = new Peer();
  full.refuse();
  await withPeers([full, first, second], async () => {
    const sessions: EmergentSource[] = [];
    let started = Promise.withResolvers<void>();
    const running = runReconnectingSource("sensor", async (source, stop) => {
      sessions.push(source);
      started.resolve();
      await new Promise<void>((resolve) =>
        stop.addEventListener("abort", () => resolve(), { once: true })
      );
    }, policy);
    for (const [index, peer] of [first, second].entries()) {
      const request = await peer.receive(MSG_TYPE_DISCOVER);
      assertEquals(sessions.length, index);
      peer.ok(request);
      await started.promise;
      started = Promise.withResolvers<void>();
      if (peer === second) peer.push("system.shutdown", { kind: "source" });
      peer.eof();
    }
    await running;
    assertEquals(sessions.length, 2);
    assert(sessions[0] !== sessions[1]);
    assert(sessions.every((s) => s.isDisposed));
  });
});

function noEvent(): Promise<void> {
  return Promise.reject(new Error("unexpected event"));
}

Deno.test("sink requires resubscribe and shares a lifetime budget", async () => {
  for (const resubscribe of [false, true]) {
    const full = new Peer();
    full.refuse();
    const peers = resubscribe ? [new Peer(), new Peer()] : [new Peer()];
    await withPeers([full, ...peers], async () => {
      const running = runReconnectingSink("audit", ["task.input"], noEvent, {
        ...policy,
        resubscribe,
        maxRetries: 2,
      });
      for (const peer of peers) {
        await peer.subscribe();
        peer.eof();
      }
      await assertRejects(
        () => running,
        ConnectionError,
        resubscribe ? "exhausted" : "resubscribe disabled",
      );
    });
  }
});

Deno.test("correlated errors are terminal even with capacity text or code", async () => {
  for (
    const code of ["UNAUTHORIZED", "PARSE_ERROR", "CONNECTION_LIMIT_REACHED"]
  ) {
    const peer = new Peer();
    await withPeers([peer], async () => {
      const running = runReconnectingSink("audit", [], noEvent, policy);
      const request = await peer.receive(MSG_TYPE_SUBSCRIBE);
      peer.send(MSG_TYPE_ERROR, {
        correlation_id: request.correlation_id,
        success: false,
        error: "full",
        error_code: code,
      });
      peer.eof();
      await assertRejects(() => running, SubscriptionError, "full");
    });
  }
});

Deno.test("missing socket, invalid bounds and silent peer are terminal", async () => {
  await withPeers([], async () => {
    await assertRejects(() =>
      runReconnectingSink("audit", [], noEvent, {
        ...policy,
        socketPath: policy.socketPath + ".missing",
      }), SocketNotFoundError);
    for (
      const invalid of [
        { maxRetries: -1 },
        { initialBackoffMs: 11 },
        { attemptTimeoutMs: Infinity },
      ]
    ) {
      await assertRejects(() =>
        runReconnectingSink("audit", [], noEvent, {
          ...policy,
          ...invalid,
        }), RangeError);
    }
  });
  await withPeers([new Peer()], async () => {
    await assertRejects(
      () =>
        runReconnectingSink("audit", [], noEvent, {
          ...policy,
          attemptTimeoutMs: 50,
        }),
      TimeoutError,
      "Admission",
    );
  });
});

Deno.test("a socket arriving after the deadline is closed", async () => {
  const late = Promise.withResolvers<Peer>();
  await withPeers([late.promise], async () => {
    await assertRejects(() =>
      runReconnectingSink("audit", [], noEvent, {
        ...policy,
        attemptTimeoutMs: 50,
      }), TimeoutError);
    late.resolve(new Peer());
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
});

Deno.test("abort closes the socket during admission, backoff and active use", async () => {
  for (const phase of ["admission", "backoff", "active"]) {
    const peer = new Peer();
    await withPeers([peer], async () => {
      const controller = new AbortController();
      const running = runReconnectingSink("audit", ["task.input"], noEvent, {
        ...policy,
        signal: controller.signal,
        initialBackoffMs: 1000,
        maxBackoffMs: 1000,
      });
      if (phase === "active") {
        await peer.subscribe();
      } else {
        await peer.receive(MSG_TYPE_SUBSCRIBE);
      }
      if (phase === "backoff") peer.refuse();
      await new Promise((resolve) => setTimeout(resolve, 10));
      controller.abort();
      await running;
    });
  }
});

Deno.test("connection-level denials preserve the reason and stop", async () => {
  for (const code of ["ACCESS_DENIED", "PROTOCOL_ERROR"]) {
    const peer = new Peer();
    peer.refuse(code);
    await withPeers([peer], async () => {
      await assertRejects(
        () => runReconnectingSink("audit", [], noEvent, policy),
        ConnectionError,
        code,
      );
    });
  }
});

Deno.test("a source error or local close ends the run", async () => {
  for (const close of [false, true]) {
    const peer = new Peer();
    await withPeers([peer], async () => {
      const running = runReconnectingSource("sensor", (source) => {
        if (close) return source.disconnect();
        return Promise.reject(new ConnectionError("application error"));
      }, policy);
      peer.ok(await peer.receive(MSG_TYPE_DISCOVER));
      if (close) await running;
      else {await assertRejects(
          () => running,
          ConnectionError,
          "application error",
        );}
    });
  }
});
