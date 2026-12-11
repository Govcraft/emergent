import { assertEquals, assertRejects } from "@std/assert";
import { BaseClient } from "./client.ts";
import { Logger } from "./logger.ts";
import { createMessage } from "./message.ts";
import {
  encodeFrame,
  MSG_TYPE_ERROR,
  MSG_TYPE_RESPONSE,
  tryDecodeFrame,
} from "./protocol.ts";
import type { PublishStats } from "../mod.ts";

class Probe extends BaseClient {
  readonly ids: string[] = [];
  constructor(timeout = 5000) {
    Deno.env.set("EMERGENT_LOG", "off");
    super("stats_probe", "Handler", { timeout });
    this.conn = {
      write: (bytes: Uint8Array) => {
        const frame = tryDecodeFrame(bytes);
        if (!frame) throw new Error("missing frame");
        this.ids.push(
          (frame.payload as { correlation_id: string }).correlation_id,
        );
        return Promise.resolve(bytes.length);
      },
      close: () => {},
    } as unknown as Deno.UnixConn;
  }

  send(ack = false): Promise<void> {
    const message = createMessage("burst.tick").build();
    return ack
      ? this.publishInternalAck(message)
      : this.publishInternal(message);
  }

  answer(index: number, success: boolean): void {
    this.receiveBytes(
      encodeFrame(success ? MSG_TYPE_RESPONSE : MSG_TYPE_ERROR, {
        correlation_id: this.ids[index],
        success,
        error_code: "RATE_LIMITED",
        error: "too fast",
      }),
    );
  }

  stats(): PublishStats {
    return this.publishSnapshot();
  }
}

Deno.test("500 replies in reverse order produce exact counts and a trailing warning", async () => {
  const probe = new Probe();
  const before = probe.stats();
  const warnings: unknown[] = [];
  const warn = Logger.prototype.warn;
  Logger.prototype.warn = (_, data) => warnings.push(data);
  try {
    for (let i = 0; i < 500; i++) await probe.send();
    for (let i = 499; i >= 0; i--) probe.answer(i, i < 50);
    assertEquals(before, { accepted: 0, rejected: 0, unanswered: 0 });
    assertEquals(probe.stats(), { accepted: 50, rejected: 450, unanswered: 0 });
    assertEquals(warnings.length, 1);
    probe.close();
    assertEquals(
      warnings,
      [1, 449].map((rejections) => ({
        messageType: "burst.tick",
        reason: "too fast (RATE_LIMITED)",
        rejections,
      })),
    );
  } finally {
    probe.close();
    Logger.prototype.warn = warn;
  }
});

Deno.test("a rejected publishAck is reported to the caller only", async () => {
  const probe = new Probe();
  const result = probe.send(true);
  probe.answer(0, false);
  await assertRejects(() => result);
  probe.close();
  assertEquals(probe.stats(), { accepted: 0, rejected: 0, unanswered: 0 });
});

Deno.test("late replies and connection loss count each write only once", async () => {
  const probe = new Probe(20);
  await probe.send();
  await new Promise((resolve) => setTimeout(resolve, 45));
  assertEquals(probe.stats().unanswered, 1);
  probe.answer(0, true);
  await probe.send();
  probe.close();
  assertEquals(probe.stats(), { accepted: 0, rejected: 0, unanswered: 2 });
});

Deno.test("one reply releases a slot in the bounded publish window", async () => {
  const probe = new Probe();
  try {
    for (let i = 0; i < 1024; i++) await probe.send();
    const queued = probe.send();
    assertEquals(probe.ids.length, 1024);
    probe.answer(0, true);
    await queued;
    assertEquals(probe.ids.length, 1025);
  } finally {
    probe.close();
  }
  assertEquals(probe.stats(), { accepted: 1, rejected: 0, unanswered: 1024 });
});
