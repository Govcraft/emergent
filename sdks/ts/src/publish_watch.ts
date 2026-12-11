/** Connection-local accounting for fire-and-forget replies. */
import type { PublishStats } from "./types.ts";
import { ConnectionError } from "./errors.ts";

interface Pending {
  topic: string;
  timer?: ReturnType<typeof setTimeout>;
}

/** @internal */
export class PublishWatch {
  readonly #pending = new Map<string, Pending>();
  #counts = { accepted: 0, rejected: 0, unanswered: 0 };
  #closed = false;
  #release?: () => void;
  #lastWarning = -Infinity;
  #held = 0;
  #topic = "";
  #reason = "";
  #summary?: ReturnType<typeof setTimeout>;

  constructor(
    private readonly warn: (
      topic: string,
      reason: string,
      count: number,
    ) => void,
  ) {}

  snapshot(): PublishStats {
    return { ...this.#counts };
  }

  has(id: string): boolean {
    return this.#pending.has(id);
  }

  // Only the head of the serialized writer queue can wait here. Waiting for
  // capacity consumes the existing write deadline, before touching the socket.
  waitForSpace(signal: AbortSignal): Promise<void> | undefined {
    if (this.#pending.size < 1024) return;
    return new Promise<void>((resolve, reject) => {
      const abort = () => {
        this.#release = undefined;
        reject(signal.reason);
      };
      signal.addEventListener("abort", abort, { once: true });
      this.#release = () => {
        signal.removeEventListener("abort", abort);
        this.#release = undefined;
        resolve();
      };
    });
  }

  begin(id: string, topic: string): void {
    if (this.#closed) throw new ConnectionError("Connection closed");
    this.#pending.set(id, { topic });
  }

  discard(id: string): Pending | undefined {
    const entry = this.#pending.get(id);
    if (entry) {
      clearTimeout(entry.timer);
      this.#pending.delete(id);
      this.#release?.();
    }
    return entry;
  }

  written(id: string, timeoutMs: number): void {
    const entry = this.#pending.get(id);
    if (!entry) return; // Already answered while writing.
    if (this.#closed) {
      this.#expire(id);
      return;
    }
    entry.timer = setTimeout(
      () => this.#expire(id),
      Math.min(10_000, timeoutMs),
    );
  }

  #expire(id: string): void {
    if (this.discard(id)) this.#counts.unanswered++;
  }

  settle(id: string, success: boolean, reason: string): void {
    const entry = this.discard(id);
    if (!entry) return;
    if (success) {
      this.#counts.accepted++;
      return;
    }
    this.#counts.rejected++;
    this.#held++;
    this.#topic = entry.topic;
    this.#reason = reason;
    if (this.#summary !== undefined) return;
    const delay = this.#lastWarning + 1000 - performance.now();
    if (delay <= 0) this.#report();
    else this.#summary = setTimeout(() => this.#report(), Math.ceil(delay));
  }

  #report(): void {
    this.#summary = undefined;
    this.warn(this.#topic, this.#reason, this.#held);
    this.#held = 0;
    this.#lastWarning = performance.now();
  }

  close(): void {
    this.#closed = true;
    for (const [id, entry] of this.#pending) {
      if (entry.timer !== undefined) this.#expire(id);
    }
    if (this.#summary !== undefined) {
      clearTimeout(this.#summary);
      this.#report();
    }
  }
}
