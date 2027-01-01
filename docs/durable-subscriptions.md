# Durable subscriptions

From 0.19.0 a handler or sink can ask the engine to hold each event until the
work on it is finished. If the worker crashes halfway, the event is delivered
again. If the worker is down or slow, its events wait for it.

An ordinary subscription is a live feed. An event reaches the processes that
are connected when it is published, and nobody keeps track of what they did with
it. That suits dashboards, logs and anything where the next event replaces the
last. Use a durable subscription for work that has to happen, such as charging
an order or running an agent task.

You can use them with the marketplace `exec-handler` or with a program written
with the Rust SDK, both from 0.19.0. The other marketplace primitives and the
Python, TypeScript, Go and C# SDKs do not support them yet. The engine refuses the subscription of such a program and says
why, so it can't look healthy while its events pile up.

## Make a worker durable

Add `durable = true` to the primitive, and a restart policy so that a crashed
worker comes back:

```toml
[engine]
name = "orders"
enforce_declarations = "strict"

[[sources]]
name = "shop"
path = "./shop"
publishes = ["task.requested"]

[[handlers]]
name = "worker"
path = "./worker"
subscribes = ["task.requested"]
publishes = ["task.finished"]
durable = true
restart = "on-failure"
```

A worker written with `run_handler` or `run_sink` needs no changes:

```rust
use emergent_client::{EmergentMessage, helpers::run_handler};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_handler(None, &["task.requested"], |event, handler| async move {
        // Do the work here. Return Err to have the event delivered again.
        let done = EmergentMessage::new("task.finished")
            .with_causation_from_message(event.id())
            .with_payload(json!({"task": event.payload["task"]}));
        handler.publish(done).await.map_err(|e| e.to_string())
    })
    .await?;
    Ok(())
}
```

The helper settles each event by what your function does with it:

| What happens | Result |
| --- | --- |
| Returns `Ok`, and the engine accepted everything it published | The event is done |
| Returns `Ok`, but the engine refused something it published | Delivered again |
| Returns `Err` | Delivered again, and the worker keeps running |
| The process crashes or is killed | Delivered again once the replacement connects |
| Nothing is heard for `durable_ack_timeout_ms` | Delivered again |

Without `durable`, a function that returns `Err` ends the primitive. With it,
one bad event cannot take the worker down.

## Run a command for each event

`exec-handler` needs no code at all:

```toml
[[handlers]]
name = "worker"
path = "~/.local/share/emergent/primitives/bin/exec-handler"
args = ["-s", "task.requested", "--timeout", "600000", "--", "./run-task.sh"]
subscribes = ["task.requested"]
publishes = ["task.finished", "task.failed"]
restart = "on-failure"
durable = true
```

The event is done when the command succeeds or filters it out. A failed command
runs again, and `task.failed` is published only when the last attempt fails. The
handler keeps its event for as long as the command runs, up to `--timeout`.
Killing the handler with SIGKILL leaves its command running, so the old and the
new run can overlap.

## Make the work safe to repeat

Delivery is **at least once**. A worker that finishes the work and dies before
the engine hears about it gets the event again. The event keeps its message ID
across deliveries, so use that ID to recognize work you have already done, for
example as the idempotency key of a payment. A command run by `exec-handler` finds
it in `EMERGENT_MESSAGE_ID`.

Results can repeat for the same reason. Where a consumer must act once per task,
put a [`once-handler`](primitives/durable-handlers.md) in front of it.

## Settings

| Key | Default | Meaning |
| --- | --- | --- |
| `durable` | `false` | Hold each subscribed event until it is acknowledged |
| `durable_ack_timeout_ms` | `300000` | How long one delivery may take before it is delivered again |
| `durable_max_deliveries` | `5` | Deliveries of one event before the engine gives up on it |
| `durable_retry_backoff_ms` | `1000` | Wait before the first redelivery. It doubles each time, up to one minute, or up to this value if it is larger |

Set `durable_ack_timeout_ms` above your slowest job. The helpers do not extend
it while your function runs, so a job that outlives it is delivered a second
time while the first is still working. The first worker's late acknowledgement is
then refused. A crash does not wait for this timeout.

The `subscribes` list decides what is held, and the topics your program passes
must be the same list, or empty to use the list as it is. Wildcards work. Only
application topics and `system.dead.*` can be durable. `*` holds application
events and leaves out the engine's other `system.*` events.

## Events that keep failing

After `durable_max_deliveries` attempts the engine stops delivering the event
and publishes `system.dead.<name>`, so one poisonous event does not block the
rest:

```json
{
  "primitive": "worker",
  "message_id": "msg_01KDT0Q6Z5FHKRJ2V4WZT0Y7QG",
  "message_type": "task.requested",
  "deliveries": 5,
  "reason": "no such customer",
  "message": { "message_type": "task.requested", "payload": { "task": "42" } }
}
```

`message` is the whole original event, shortened above. It is `null` when the
event is larger than 8 MiB. The dead letter carries the original's correlation
ID, and its causation ID is the original's message ID. Subscribe to
`system.dead.*` from a sink to raise an alert or keep the event for repair. That
sink can be durable too. It never receives dead letters about itself.

## Take control of the deliveries

The helpers work on one event at a time. To run several at once, or to decide
yourself when an event is done, use `subscribe_durable`:

```rust
let mut handler = EmergentHandler::connect("worker").await?;
let mut deliveries = handler.subscribe_durable(["task.requested"], 4).await?;
while let Some(delivery) = deliveries.next().await {
    let handler = handler.clone();
    tokio::spawn(async move {
        match work(&delivery.message).await {
            Ok(result) => {
                handler.publish_ack(result).await?;
                delivery.ack().await
            }
            Err(reason) => delivery.nack(reason).await,
        }
    });
}
```

Publish the result before you acknowledge the event. A crash in between then
repeats the work instead of losing its result.

| Call | Effect |
| --- | --- |
| `ack()` | The event is done |
| `nack(reason)` | The attempt failed. Deliver again after the backoff |
| `release()` | Give the event back without counting an attempt |
| `extend()` | Restart the acknowledgement timeout during a long job |
| `attempt()`, `is_last_attempt()` | Which attempt this is, from 1 |

Dropping a delivery without settling it counts as a failed attempt. That is what
a panic does. When an attempt has expired and the event has been delivered again,
`ack`, `nack` and `extend` return `ClientError::StaleDelivery`. Stop that work,
because another attempt owns the event.

Up to 64 deliveries can be out at once. With one at a time events arrive in the
order they were published, except that others can overtake one that is waiting to
be retried.

## What survives

The engine writes an event and its place in each durable queue to SQLite in one
transaction, before it tells the publisher the event was accepted.

- **The engine is stopped or killed.** Unfinished events are delivered after the
  next start. An orderly stop does not count as an attempt. A kill does.
- **The worker is down.** Its queue grows until it returns. Nothing limits the
  queue, so watch the disk if a worker can be away for long. Retention does not
  remove events that are still owed.
- **The event cannot be stored.** `publish_ack` returns an error, so the
  publisher knows to try again. A plain `publish` does not report it.
- **You remove the subscription or `durable`.** Events already queued are kept,
  and the engine logs how many at startup. They are delivered if you put it back.
- **The machine loses power.** The last few commits can be lost, as with the rest
  of the [event store](configuration.md#back-up-a-running-store).

A publisher can still lose an event before it reaches the engine. Use
`publish_ack` in a source whose events matter.

## Throughput

Each event costs the worker about one request, plus one for each event it
publishes. These count against the
[rate limit](configuration.md#ipc-rate-limits-and-streaming) of 100 requests a
second per connection, so a worker that publishes one result per event handles
about 50 events a second by default. A worker over the limit slows down and loses
nothing. Raise `requests_per_second` and `burst_size` to go faster.

## What this does not do

Each durable subscription belongs to one configured primitive. Two primitives
that subscribe to the same topic each get every event, as with live
subscriptions. To work on several events in parallel, raise the concurrency of
one worker.
