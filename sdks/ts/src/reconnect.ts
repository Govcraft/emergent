/**
 * Opt-in, bounded connection recovery for long-lived primitives.
 * @module
 */

import { type BaseClient, getSocketPath } from "./client.ts";
import { ConnectionError, TimeoutError } from "./errors.ts";
import { EmergentHandler } from "./handler.ts";
import {
  type HandlerProcessFn,
  resolveName,
  type SinkConsumeFn,
  type SourceRunFn,
} from "./helpers.ts";
import { EmergentSink } from "./sink.ts";
import { EmergentSource } from "./source.ts";

/** Bounds for one run. A successful session does not refill the budget. */
export interface ReconnectPolicy {
  /** New connections permitted after the initial attempt. Default 3. */
  maxRetries?: number;
  /** Delay before the first retry, doubled for each subsequent one. Default 100. */
  initialBackoffMs?: number;
  /** Upper bound for the delay. Default 2000. */
  maxBackoffMs?: number;
  /** Deadline for a dial and its admission handshake together. Default 30000. */
  attemptTimeoutMs?: number;
  /** Restore a handler or sink's initial exact and wildcard topics after EOF. */
  resubscribe?: boolean;
  /** Override EMERGENT_SOCKET. */
  socketPath?: string;
  /** Abort the run, including any pending admission or backoff. */
  signal?: AbortSignal;
}

interface Role<C extends BaseClient, T> {
  connect(path: string): Promise<C>;
  admit(client: C): Promise<T>;
  serve(client: C, admission: T): Promise<void>;
  subscriber: boolean;
}

/** Invoke runFn once per admitted source session. Keep state outside runFn.
 * Return normally when the session signal aborts on EOF to allow recovery.
 * Returning early, closing the source or throwing ends the run.
 */
export function runReconnectingSource(
  name: string | undefined,
  runFn: SourceRunFn,
  policy: ReconnectPolicy = {},
): Promise<void> {
  const resolved = resolveName(name, "source");
  return run(policy, {
    subscriber: false,
    connect: (socketPath) => EmergentSource.connect(resolved, { socketPath }),
    admit: (source) => source.discover(),
    serve: (source) => runFn(source, source.sessionOutcome.stop),
  });
}

/** Process events on a fresh handler per connection. Enable resubscribe to
 * restore the original topics. A callback error always ends the run.
 */
export function runReconnectingHandler(
  name: string | undefined,
  subscriptions: readonly string[],
  processFn: HandlerProcessFn,
  policy: ReconnectPolicy = {},
): Promise<void> {
  const resolved = resolveName(name, "handler");
  const topics = [...subscriptions];
  return run(policy, {
    subscriber: true,
    connect: (socketPath) => EmergentHandler.connect(resolved, { socketPath }),
    admit: (handler) => handler.subscribe(topics),
    async serve(handler, stream) {
      for await (const message of stream) {
        if (handler.isDisposed) return;
        await processFn(message, handler);
      }
    },
  });
}

/** Consume events. Enable resubscribe to restore the original topics on a
 * new connection. A matching system.shutdown always ends the run.
 */
export function runReconnectingSink(
  name: string | undefined,
  subscriptions: readonly string[],
  consumeFn: SinkConsumeFn,
  policy: ReconnectPolicy = {},
): Promise<void> {
  const resolved = resolveName(name, "sink");
  const topics = [...subscriptions];
  return run(policy, {
    subscriber: true,
    connect: (socketPath) => EmergentSink.connect(resolved, { socketPath }),
    admit: (sink) => sink.subscribe(topics),
    async serve(sink, stream) {
      for await (const message of stream) {
        if (sink.isDisposed) return;
        await consumeFn(message);
      }
    },
  });
}

function delay(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    const finish = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", finish);
      resolve();
    };
    const timer = setTimeout(finish, ms);
    signal.addEventListener("abort", finish, { once: true });
    if (signal.aborted) finish();
  });
}

async function run<C extends BaseClient, T>(
  policy: ReconnectPolicy,
  role: Role<C, T>,
): Promise<void> {
  const {
    maxRetries = 3,
    initialBackoffMs = 100,
    maxBackoffMs = 2000,
    attemptTimeoutMs = 30000,
    resubscribe = false,
  } = policy;
  if (
    !Number.isInteger(maxRetries) || maxRetries < 0 || maxRetries > 0xffffffff
  ) {
    throw new RangeError(
      "maxRetries must be an integer between 0 and 4294967295",
    );
  }
  for (const ms of [initialBackoffMs, maxBackoffMs, attemptTimeoutMs]) {
    if (!Number.isInteger(ms) || ms <= 0 || ms > 0x7fffffff) {
      throw new RangeError(
        "durations must be integers between 1 and 2147483647 ms",
      );
    }
  }
  if (initialBackoffMs > maxBackoffMs) {
    throw new RangeError("initialBackoffMs must not exceed maxBackoffMs");
  }
  const stop = new AbortController();
  const signal = policy.signal
    ? AbortSignal.any([stop.signal, policy.signal])
    : stop.signal;
  if (signal.aborted) return;
  const path = policy.socketPath ?? getSocketPath();
  const shutdown = () => stop.abort();
  Deno.addSignalListener("SIGTERM", shutdown);
  Deno.addSignalListener("SIGINT", shutdown);
  try {
    let backoff = initialBackoffMs;
    for (let attempt = 0; !signal.aborted; attempt++) {
      const reason = await session(role, path, attemptTimeoutMs, signal);
      if (signal.aborted || !reason) return;
      if (reason === "engine disconnected" && role.subscriber && !resubscribe) {
        throw new ConnectionError("engine disconnected, resubscribe disabled");
      }
      if (attempt === maxRetries) {
        throw new ConnectionError(
          reason + ": reconnect budget exhausted after " + attempt + " retries",
        );
      }
      await delay(backoff, signal);
      backoff = Math.min(maxBackoffMs, backoff * 2);
    }
  } finally {
    Deno.removeSignalListener("SIGTERM", shutdown);
    Deno.removeSignalListener("SIGINT", shutdown);
  }
}

type Retry = "engine connection limit reached" | "engine disconnected";

// Admission is the only operation raced against the deadline. User code is
// always awaited and its errors are never interpreted as permission to retry.
async function session<C extends BaseClient, T>(
  role: Role<C, T>,
  path: string,
  timeout: number,
  signal: AbortSignal,
): Promise<Retry | undefined> {
  let client: C | undefined;
  let ended = false;
  const cancelled = Promise.withResolvers<undefined>();
  const abort = () => {
    cancelled.resolve(undefined);
    client?.close();
  };
  signal.addEventListener("abort", abort, { once: true });
  const timer = setTimeout(
    () => cancelled.reject(new TimeoutError("Admission timed out", timeout)),
    timeout,
  );

  const open = async () => {
    const fresh = await role.connect(path);
    // Deno.connect may finish after the deadline or cancellation.
    if (ended || signal.aborted) {
      fresh.close();
      return;
    }
    client = fresh;
    try {
      if (fresh.sessionOutcome.lost) {
        throw new ConnectionError("Connection closed before admission");
      }
      const admission = await role.admit(fresh);
      return { fresh, admission };
    } catch (error) {
      if (
        error instanceof ConnectionError && error.code === "CONNECTION_FAILED"
      ) {
        // The first write can fail before the reader sees the refusal.
        if (error.cause && !fresh.sessionOutcome.stop.aborted) {
          await new Promise<void>((resolve) =>
            fresh.sessionOutcome.stop.addEventListener(
              "abort",
              () => resolve(),
              { once: true },
            )
          );
        }
        const { refusal, shutdown } = fresh.sessionOutcome;
        if (refusal && !shutdown) {
          if (refusal.code === "CONNECTION_LIMIT_REACHED") {
            return "full" as const;
          }
          throw new ConnectionError(refusal.message, "CONNECTION_FAILED", {
            cause: error,
          });
        }
      }
      throw error;
    }
  };

  try {
    const ready = await Promise.race([open(), cancelled.promise]);
    clearTimeout(timer);
    if (!ready || signal.aborted) return;
    if (ready === "full") return "engine connection limit reached";
    await role.serve(ready.fresh, ready.admission);
    const { lost, shutdown } = ready.fresh.sessionOutcome;
    if (lost && !shutdown && !ready.fresh.isDisposed) {
      return "engine disconnected";
    }
    await ready.fresh.disconnect();
  } finally {
    ended = true;
    clearTimeout(timer);
    signal.removeEventListener("abort", abort);
    client?.close();
  }
}
