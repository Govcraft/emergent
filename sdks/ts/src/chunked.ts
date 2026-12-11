/** Incremental push delivery over ordinary subscriptions. @module */
import type { EmergentMessage } from "./types.ts";
import type { MessageStream } from "./stream.ts";
import { generateCorrelationId } from "./protocol.ts";
import { createMessage } from "./message.ts";
import { PublishError } from "./errors.ts";

type Phase = "start" | "chunk" | "end";
type Send = (frame: EmergentMessage) => Promise<void>;

/** @internal The client retains the state without retaining the disposable handle. */
export class PublisherState {
  readonly id: string = generateCorrelationId("str");
  readonly correlation: string;
  readonly cause?: string;
  #index = 0;
  #tail = Promise.resolve();
  #pending = 0;
  #closed = false;

  constructor(
    private topic: string,
    parent: EmergentMessage | undefined,
    private publish: Send,
    private acknowledge: Send,
    private active: Set<PublisherState>,
  ) {
    this.correlation = parent?.correlationId || generateCorrelationId("cor");
    this.cause = parent?.id;
  }

  send(phase: Phase, payload: unknown, error?: string): Promise<void> {
    // Bound even callers that omit await. Reserve room for a terminal frame.
    if (phase === "chunk" && this.#pending >= 1024) {
      return Promise.reject(new PublishError("Stream queue full", this.topic));
    }
    this.#pending++;
    const write = this.#tail.then(async () => {
      if (this.#closed) {
        if (phase === "end") return;
        throw new PublishError("Stream already closed", this.topic);
      }
      if (phase === "chunk" && this.#index >= Number.MAX_SAFE_INTEGER) {
        throw new PublishError("Stream index exhausted", this.topic);
      }
      const frame = createMessage(this.topic).payload(payload).correlatedWith(
        this.correlation,
      )
        .metadata({
          stream_id: this.id,
          stream: phase,
          index: this.#index,
          ...(error ? { error } : {}),
        });
      if (this.cause) frame.causedBy(this.cause);
      if (phase === "end") {
        // The broker must receive the last frame before disconnect closes the socket.
        try {
          await this.acknowledge(frame.build());
        } finally {
          // A lost reply leaves delivery unknown. Never send a second end.
          this.#closed = true;
          this.active.delete(this);
        }
      } else {
        await this.publish(frame.build());
      }
      this.#index++;
    }).finally(() => {
      this.#pending--;
    });
    this.#tail = write.catch(() => {});
    return write;
  }

  async shutdown(): Promise<void> {
    try {
      await this.send("end", {}, "interrupted");
    } catch {
      // A lost connection cannot deliver an end. Readers expire idle streams.
      this.active.delete(this);
      this.#closed = true;
    }
  }
}

const abandoned = new FinalizationRegistry<PublisherState>((state) => {
  void state.shutdown();
});

/** An ordered stream on one topic. Explicitly close to signal success. */
export class StreamPublisher implements AsyncDisposable {
  readonly #state: PublisherState;
  private constructor(state: PublisherState) {
    this.#state = state;
    abandoned.register(this, state, this);
  }

  /** @internal */
  static async open(
    topic: string,
    parent: EmergentMessage | undefined,
    publish: Send,
    acknowledge: Send,
    active: Set<PublisherState>,
  ): Promise<StreamPublisher> {
    const state = new PublisherState(
      topic,
      parent,
      publish,
      acknowledge,
      active,
    );
    active.add(state);
    try {
      await state.send("start", {});
      return new StreamPublisher(state);
    } catch (err) {
      active.delete(state);
      throw err;
    }
  }

  /** Identifier shared by all frames. */
  get streamId(): string {
    return this.#state.id;
  }
  /** Trace shared by all frames. */
  get correlationId(): string {
    return this.#state.correlation;
  }
  /** Publish an incremental payload. */
  chunk(payload: unknown): Promise<void> {
    return this.#state.send("chunk", payload);
  }
  /** End successfully. */
  async close(): Promise<void> {
    await this.#state.send("end", {});
    abandoned.unregister(this);
  }
  /** Mark incomplete output. */
  async interrupt(reason = "interrupted"): Promise<void> {
    await this.#state.send("end", {}, reason.trim() ? reason : "interrupted");
    abandoned.unregister(this);
  }
  /** Scope exit without explicit close signals an interruption. */
  async [Symbol.asyncDispose](): Promise<void> {
    abandoned.unregister(this);
    await this.#state.shutdown();
  }
}

/** A received frame or a locally detected delivery problem. */
export type StreamEvent =
  & { streamId: string; index: number }
  & (
    | { kind: "start" | "chunk"; message: EmergentMessage }
    | { kind: "end"; message?: EmergentMessage; error?: string }
    | { kind: "gap"; expected: number; received: number }
    | { kind: "timeout" }
  );

interface Cursor {
  source: string;
  topic: string;
  correlation: string;
  expected: number;
  deadline: number;
}

/** @internal */
export class StreamTracker {
  #active = new Map<string, Cursor>();
  #finished = new Set<string>();
  constructor(private timeoutMs: number) {}

  #finish(key: string) {
    this.#active.delete(key);
    this.#finished.add(key);
    if (this.#finished.size > 1024) {
      this.#finished.delete(this.#finished.values().next().value!);
    }
  }

  receive(message: EmergentMessage, now: number): StreamEvent[] {
    const { stream_id: streamId, stream: kind, index, error } =
      message.metadata ?? {};
    if (
      typeof streamId !== "string" || !streamId.startsWith("str_") ||
      streamId.length <= 4 ||
      this.#finished.has(streamId) || !message.correlationId ||
      (kind !== "start" && kind !== "chunk" && kind !== "end") ||
      typeof index !== "number" || !Number.isSafeInteger(index) || index < 0 ||
      (kind === "start") !== (index === 0) ||
      (error !== undefined &&
        (kind !== "end" || typeof error !== "string" || !error))
    ) return [];
    const cursor = this.#active.get(streamId);
    if (
      cursor &&
      (cursor.source !== message.source ||
        cursor.topic !== message.messageType ||
        cursor.correlation !== message.correlationId || index < cursor.expected)
    ) return [];
    const expected = cursor?.expected ?? 0;
    const events: StreamEvent[] = [];
    if (index > expected) {
      events.push({ kind: "gap", streamId, index, expected, received: index });
    }
    if (kind === "end") {
      this.#finish(streamId);
      events.push({ kind, streamId, index, message, error });
    } else {
      this.#active.set(streamId, {
        source: message.source,
        topic: message.messageType,
        correlation: message.correlationId,
        expected: index + 1,
        deadline: now + this.timeoutMs,
      });
      events.push({ kind, streamId, index, message });
    }
    return events;
  }

  expire(now: number, eof = false): StreamEvent[] {
    const events: StreamEvent[] = [];
    for (const [streamId, cursor] of this.#active) {
      if (eof || cursor.deadline <= now) {
        this.#finish(streamId);
        const index = cursor.expected;
        events.push(
          eof
            ? { kind: "end", streamId, index, error: "interrupted" }
            : { kind: "timeout", streamId, index },
        );
      }
    }
    return events;
  }

  deadline(): number {
    let first = Infinity;
    for (const cursor of this.#active.values()) {
      first = Math.min(first, cursor.deadline);
    }
    return first;
  }
}

/** Read a subscription once, tracking each stream's idle deadline independently. */
export class StreamSubscriber implements AsyncIterable<StreamEvent> {
  readonly #tracker: StreamTracker;
  readonly #messages: MessageStream;

  constructor(messages: MessageStream, idleTimeoutMs = 30000) {
    if (!Number.isFinite(idleTimeoutMs) || idleTimeoutMs <= 0) {
      throw new RangeError("idleTimeoutMs must be positive and finite");
    }
    this.#messages = messages;
    this.#tracker = new StreamTracker(idleTimeoutMs);
  }

  async *[Symbol.asyncIterator](): AsyncGenerator<StreamEvent> {
    // Keep the outstanding read across timer ticks. MessageStream has one waiter.
    let read: Promise<EmergentMessage | null> | undefined;
    try {
      while (true) {
        yield* this.#tracker.expire(performance.now());
        read ??= this.#messages.next();
        const deadline = this.#tracker.deadline();
        let timer: ReturnType<typeof setTimeout> | undefined;
        const message = Number.isFinite(deadline)
          ? await Promise.race([
            read,
            new Promise<undefined>((resolve) => {
              timer = setTimeout(
                () => resolve(undefined),
                Math.min(2147483647, Math.max(1, deadline - performance.now())),
              );
            }),
          ]).finally(() => clearTimeout(timer))
          : await read;
        if (message === undefined) continue;
        read = undefined;
        if (!message) {
          yield* this.#tracker.expire(performance.now(), true);
          return;
        }
        yield* this.#tracker.receive(message, performance.now());
      }
    } finally {
      this.#messages.close();
    }
  }
}
