# Wait for results, detect silence and limit duplicates

[Try the interactive parcel sorter](../../config/advanced-examples/parcel-sorter/)
to test all three handlers from a browser.

Use the three durable handlers in emergent-primitives 0.13.0 when a decision
depends on earlier messages. Each instance owns its state and publishes
ordinary Emergent events. Their own subscriptions are live. To have a worker's
event delivered again after a crash, use a
[durable subscription](../durable-subscriptions.md).

| Question | Handler | What to configure |
|---|---|---|
| Did every expected worker respond? | [join-handler](https://github.com/Govcraft/emergent-primitives/tree/v0.13.0/primitives/join-handler) | Declare the expected IDs or a count. Send incomplete results to a separate timeout topic. |
| Has a worker gone quiet? | [timer-handler](https://github.com/Govcraft/emergent-primitives/tree/v0.13.0/primitives/timer-handler) | Arm on start, reset on progress and cancel on finish. |
| Have we already seen this event? | [once-handler](https://github.com/Govcraft/emergent-primitives/tree/v0.13.0/primitives/once-handler) | Choose a key, retention window and capacity. Optionally publish duplicates. |

## Run a two-worker build

Use Emergent 0.15.0 or later and `jq`. Marketplace installation needs engine 0.14.0
or later. The [example](../../config/examples/durable-handlers/emergent.toml)
uses the default Linux install directory. Adjust the paths if your
binaries live elsewhere. Run from the Emergent repository root.

```bash
emergent marketplace install exec-source exec-handler exec-sink
emergent marketplace install join-handler timer-handler once-handler
emergent --config config/examples/durable-handlers/emergent.toml
```

The splitter declares two shards, `fast` and `slow`. The fast worker
finishes. The slow worker opens its shard and stays silent. After 1.5
seconds the timer publishes `shard.silent` with the opening payload.

The join accepts both `shard.finished` and `shard.silent` as terminal
outcomes. The printed `stage.first` payload contains `join.received = 2`,
`join.missing = []` and `once.event = "first"`. One result has a `timer`
object. **A complete join means every shard has an outcome.** Inspect
`join.results` before declaring a build successful.

Press Ctrl+C to stop. To exercise the partial path, change `--delay-ms`
from `1500` to `8000` and run again. At five seconds the join sends
`stage.partial` with `join.timed_out = true` and `join.missing = ["slow"]`.
The later timer event reaches a closed key and goes to `handler.error`
because the example omits `--late-as`. Each run uses a fresh start
message ID, so it cannot finish a previous run's join.

## Choose keys and topics

- Repeat `--key` to form an ordered key from payload fields. The example
  groups results by `.run_id` and `.stage_id`. The timer adds `.shard_id`,
  giving each worker its own clock. Use `--item-key .shard_id` inside
  the join to count one result per worker.
- Paths accept fields and array indices such as `.items[0].id`. A missing,
  null or nonscalar component goes to `--error-as` without creating a key.
  Correlation IDs trace related messages. A long-lived source can stamp
  many jobs with one correlation ID.
- Declare all input and output topics, including `handler.error` or the
  configured replacement. Set `--changed-as` for intermediate updates and
  choose dedicated late or conflict topics when they need different handling.
- Prefer `--arm-on` with `--expect-items-field` when a producer knows the
  membership. For a count, use either `--expect` or `--expect-field`.
  A timeout must have a different topic from a completed join.

## Plan for restarts

The handlers keep one SQLite file per instance. With automatic sockets
the default is `$XDG_STATE_HOME/emergent/<engine>/<primitive>.db` or
`~/.local/state/emergent/<engine>/<primitive>.db`. Use a dedicated
`--state` file on persistent storage for each instance in a container.
The engine's event log and these state files have separate lifetimes.

On restart, overdue timers fire with `timer.late = true` unless configured
with `--on-missed drop`. Open joins retain their deadlines. Once windows
run from the first occurrence and duplicates do not extend them.
`--ttl-ms 0` keeps a key until it is forgotten or evicted at the capacity
limit.

A committed output can be published again with the same ID if the handler
lost its acknowledgment. The once handler can filter repeats within its
retention window. Its own output can also replay. Use an idempotency key at
the destination for actions that must never run twice. See the
[storage and recovery guide](https://github.com/Govcraft/emergent-primitives/tree/v0.13.0/primitives/keyed-handler#state-and-delivery).
