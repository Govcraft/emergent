import { assertEquals, assertRejects } from "@std/assert";
import { StreamTracker } from "./chunked.ts";
import { BaseClient } from "./client.ts";
import {
  createMessage,
  type EmergentMessage,
  MessageStream,
  PublishError,
  StreamSubscriber,
} from "../mod.ts";

const cases: {
  name: string;
  steps: {
    stream: string;
    index: number;
    id: string;
    at: number;
    foreign?: boolean;
    error?: string;
    expected?: number;
    expect: string[];
  }[];
}[] = JSON.parse(
  await Deno.readTextFile(new URL("../../stream_cases.json", import.meta.url)),
);

for (const test of cases) {
  Deno.test(test.name, () => {
    const tracker = new StreamTracker(100);
    for (const step of test.steps) {
      const events = tracker.expire(step.at);
      if (step.stream !== "tick") {
        const msg = createMessage("document.streamed").metadata({
          stream: step.stream,
          index: step.index,
          stream_id: step.id,
          error: step.error,
        }).source(step.foreign ? "other" : "writer").correlatedWith(
          "cor_01h455vb4pex5vsknk084sn02q",
        ).build();
        events.push(...tracker.receive(msg, step.at));
      }
      assertEquals(events.map((e) => e.kind), step.expect);
      for (const event of events) {
        assertEquals(event.streamId, step.id);
        if (event.kind === "gap") {
          assertEquals([event.expected, event.received], [
            step.expected,
            step.index,
          ]);
        }
        if (event.kind === "end") assertEquals(event.error, step.error);
      }
    }
  });
}

class Probe extends BaseClient {
  frames: EmergentMessage[] = [];
  messages = new MessageStream();
  constructor() {
    Deno.env.set("EMERGENT_LOG", "off");
    super("writer", "Handler");
  }
  override publishInternal(frame: EmergentMessage) {
    this.frames.push(frame);
    this.messages.push(frame);
    return Promise.resolve();
  }
  override publishInternalAck(frame: EmergentMessage) {
    assertEquals(frame.metadata?.stream, "end");
    return this.publishInternal(frame);
  }
  open(parent?: EmergentMessage) {
    return this.openStreamInternal("document.streamed", parent);
  }
}

Deno.test("concurrent writes remain ordered and carry the parent trace", async () => {
  const client = new Probe();
  const parent = createMessage("document.created").correlatedWith("cor_test")
    .build();
  await using stream = await client.open(parent);
  await Promise.all([stream.chunk("A"), stream.chunk("B"), stream.close()]);
  await assertRejects(() => stream.chunk("C"), PublishError);
  client.messages.close();
  const events = await Array.fromAsync(new StreamSubscriber(client.messages));
  assertEquals(events.map((e) => e.kind), ["start", "chunk", "chunk", "end"]);
  assertEquals(events.map((e) => e.index), [0, 1, 2, 3]);
  assertEquals(new Set(client.frames.map((f) => f.id)).size, 4);
  assertEquals(client.frames.map((f) => f.payload), [{}, "A", "B", {}]);
  for (const frame of client.frames) {
    assertEquals(frame.correlationId, parent.correlationId);
    assertEquals(frame.causationId, parent.id);
    assertEquals(frame.metadata?.stream_id, stream.streamId);
  }
  await client.disconnect();
});

Deno.test("scope exit and graceful disconnect interrupt unfinished output", async () => {
  const client = new Probe();
  {
    await using stream = await client.open();
    await stream.chunk("partial");
  }
  const stream = await client.open();
  await client.disconnect();
  assertEquals(client.frames.map((f) => f.metadata?.stream), [
    "start",
    "chunk",
    "end",
    "start",
    "end",
  ]);
  assertEquals(client.frames[4].metadata?.stream_id, stream.streamId);
  assertEquals(client.frames[2].metadata?.error, "interrupted");
  assertEquals(client.frames[4].metadata?.error, "interrupted");
});

Deno.test("expiry preserves pending read and EOF interrupts remaining streams", async () => {
  const client = new Probe();
  const a = await client.open();
  const events = new StreamSubscriber(client.messages, 10)
    [Symbol.asyncIterator]();
  assertEquals((await events.next()).value?.kind, "start");
  assertEquals((await events.next()).value?.kind, "timeout");
  const b = await client.open();
  assertEquals((await events.next()).value?.streamId, b.streamId);
  client.messages.close();
  assertEquals((await events.next()).value, {
    kind: "end",
    streamId: b.streamId,
    index: 1,
    error: "interrupted",
  });
  assertEquals((await events.next()).done, true);
  await a.close();
  await client.disconnect();
});

Deno.test("a lost reply cannot duplicate the terminal frame", async () => {
  const client = new Probe();
  client.publishInternalAck = (frame) => {
    client.frames.push(frame);
    return Promise.reject(new PublishError("missing acknowledgement"));
  };
  const stream = await client.open();
  await assertRejects(() => stream.close(), PublishError);
  await assertRejects(() => stream.chunk("late"), PublishError);
  await client.disconnect();
  assertEquals(client.frames.map((f) => f.metadata?.stream), ["start", "end"]);
});
