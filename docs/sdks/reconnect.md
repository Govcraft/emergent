# Recovering a connection

Use SDK 0.17.0 or later.

Choose a reconnecting runner when a primitive needs to keep expensive state in
memory across short interruptions. Direct clients and the original run helpers
keep their existing behavior. The engine still owns the process lifecycle.
Keep its restart policy in place for failures that outlast the retry budget.

For [verified agent connections](../agent-identity.md), authenticate on
every new socket. A reconnecting source can do this in its session callback.
Handlers and sinks need an explicit connection so they can authenticate
before subscribing.

## Choose a runner

The SDK guides show the runner for each role.
Run one function per primitive. Keep caches, counters and input cursors outside
the callback and use the client supplied for the current session.

| SDK examples | Source | Handler | Sink |
| --- | --- | --- | --- |
| [Rust](../../sdks/rust/README.md#recovering-a-connection) | `run_reconnecting_source` | `run_reconnecting_handler` | `run_reconnecting_sink` |
| [Python](../../sdks/py/README.md#recovering-a-connection) | `run_reconnecting_source` | `run_reconnecting_handler` | `run_reconnecting_sink` |
| [TypeScript](../../sdks/ts/README.md#recovering-a-connection) | `runReconnectingSource` | `runReconnectingHandler` | `runReconnectingSink` |
| [Go](../../sdks/go/README.md#recovering-a-connection) | `RunReconnectingSource` | `RunReconnectingHandler` | `RunReconnectingSink` |
| [C#](csharp.md#recover-a-connection) | `Source.RunAsync` | `Handler.RunAsync` | `Sink.RunAsync` |

In C#, set `ClientOptions.Reconnect` to a `ReconnectPolicy` to enable recovery.
Pass `TimeSpan` values for durations and set `ClientOptions.SocketPath` to override the socket.

- **Sources** check admission with discovery on the new socket before running
  any application code. On connection loss the SDK signals the current callback
  to stop. Finish cleanup and return success to allow the next session. An
  early return while connected ends the run.
- **Handlers and sinks** check admission by subscribing. Enable `resubscribe`
  to restore the original exact and wildcard topics after a dropped connection.
  With that option off, losing an admitted connection ends the run with an
  error. The SDK subscribes to `system.shutdown` internally each time.

## Set the limits

The initial attempt is immediate. By default, three more attempts are available
over the entire run. The delays are 100 ms, 200 ms and 400 ms. Raising the retry
count continues doubling the delay up to the two-second cap. One capacity refusal
followed by two connection losses spends all three retries. A successful session
never resets the budget. Set the count to zero to make only the first attempt.

| Setting | Rust | Python | TypeScript | Go and C# |
| --- | --- | --- | --- | --- |
| Retry count | `max_retries` | `max_retries` | `maxRetries` | `MaxRetries` |
| First delay | `initial_backoff` | `initial_backoff` | `initialBackoffMs` | `InitialBackoff` |
| Delay cap | `max_backoff` | `max_backoff` | `maxBackoffMs` | `MaxBackoff` |
| Admission deadline | `attempt_timeout` | `attempt_timeout` | `attemptTimeoutMs` | `AttemptTimeout` |
| Restore subscriptions | `resubscribe` | `resubscribe` | `resubscribe` | `Resubscribe` |
| Override `EMERGENT_SOCKET` | `socket_path` | `socket_path` | `socketPath` | `SocketPath` |
| Time units | `Duration` | seconds | milliseconds | `time.Duration` in Go, `TimeSpan` in C# |

The default admission deadline is 30 seconds per attempt, covering the dial
and handshake together. Existing request timeouts also apply. Callback work
has no admission deadline. Use positive delays and a cap at least as large as
the initial delay.

## Know when recovery stops

During admission, only an engine refusal with correlation ID
`__acton_connection_rejected__` and error code `CONNECTION_LIMIT_REACHED`
permits another attempt. A missing socket, a failed dial, a timeout, a protocol
or authorization error and a refusal of an individual request all end the run.
On exhaustion the runner reports an error. Propagate it to the process entry
point if the engine should apply `restart = "on-failure"`.

A matching `system.shutdown`, SIGINT, SIGTERM, explicit close or cancellation
stops recovery. A callback error also ends the run, even if the socket drops at
the same time. Source callbacks must observe their stop signal and return.
Handlers and sinks should complete any work already underway promptly.

**Recovery does not replay work.** A publish that lost its acknowledgement may
have reached the broker. The SDK never resends it. A new subscription receives
future events and can miss events that arrived during the gap. Keep any
application-level deduplication, checkpoints or delivery reconciliation in
your primitive. Publish statistics and open streams belong to one client session.
