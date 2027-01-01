//! Durable subscriptions: events the engine holds until they are acknowledged.
//!
//! Set `durable = true` on a `[[handlers]]` or `[[sinks]]` table and the engine
//! keeps every event the primitive subscribes to until the primitive
//! acknowledges it. [`run_handler`](crate::helpers::run_handler) and
//! [`run_sink`](crate::helpers::run_sink) then acknowledge for you: an event is
//! done when your function returns `Ok`, and is redelivered when it returns
//! `Err` or the process dies.
//!
//! For control over concurrency or timing, take the deliveries yourself:
//!
//! ```rust,no_run
//! use emergent_client::prelude::*;
//!
//! # async fn work(_: &EmergentMessage) -> std::result::Result<(), String> { Ok(()) }
//! # async fn example() -> Result<()> {
//! let mut handler = EmergentHandler::connect("worker").await?;
//! // Work on up to four events at a time.
//! let mut deliveries = handler.subscribe_durable(["task.requested"], 4).await?;
//! while let Some(delivery) = deliveries.next().await {
//!     let handler = handler.clone();
//!     tokio::spawn(async move {
//!         match work(&delivery.message).await {
//!             Ok(()) => {
//!                 let done = EmergentMessage::new("task.finished")
//!                     .with_causation_from_message(delivery.message.id());
//!                 // Publish first, so a crash in between repeats the work
//!                 // instead of losing its result.
//!                 handler.publish_ack(done).await?;
//!                 delivery.ack().await
//!             }
//!             Err(reason) => delivery.nack(reason).await,
//!         }
//!     });
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Delivery is at least once. A worker that dies after its work and before its
//! acknowledgement gets the event again, so make the work safe to repeat, for
//! example by keying side effects on the message ID, which does not change
//! between deliveries.

use crate::connection::{
    PushReceiver, extract_shutdown_kind, subscribe_topics, unwraps_stdout_by_env,
};
use crate::error::ClientError;
use crate::ipc_runtime::IpcConnection;
use crate::message::EmergentMessage;
use crate::publish_watch::{BUSY_RETRY, PublishStats, PublishWatcher, is_busy, rejection_reason};
use crate::{Result, within_ipc_budget};
use acton_reactive::ipc::{IpcClientConfig, IpcEnvelope, IpcError};
use acton_reactive::runtime::time;
use futures::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

/// Most deliveries one subscription may hold, which is the engine's limit on
/// one request.
const MAX_CONCURRENCY: usize = 64;
/// The engine takes at most this many settlements in one request.
const MAX_SETTLEMENTS: usize = 256;
/// How often to ask without being told to, in case a doorbell was dropped.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Wait before repeating a request the engine's event store failed on.
const STORE_RETRY: Duration = Duration::from_secs(1);

/// Whether the engine started this primitive with `durable = true`.
#[must_use]
pub fn is_durable() -> bool {
    std::env::var("EMERGENT_DURABLE").is_ok_and(|v| v == "true")
}

/// One attempt at processing one event.
///
/// Settle it with [`ack`](Self::ack), [`nack`](Self::nack) or
/// [`release`](Self::release). Dropping it unsettled, as a panic or an early
/// return does, counts as a failed attempt.
#[derive(Debug)]
pub struct Delivery {
    /// The event.
    pub message: EmergentMessage,
    attempt: u32,
    max_deliveries: u32,
    ack_timeout: Duration,
    settler: Settler,
}

impl Delivery {
    /// Which attempt this is, starting at 1.
    #[must_use]
    pub const fn attempt(&self) -> u32 {
        self.attempt
    }

    /// Whether the engine gives up on the event if this attempt fails.
    #[must_use]
    pub const fn is_last_attempt(&self) -> bool {
        self.attempt >= self.max_deliveries
    }

    /// How long the engine waits for this delivery to be settled before it
    /// hands the event out again. Longer work calls [`extend`](Self::extend).
    #[must_use]
    pub const fn ack_timeout(&self) -> Duration {
        self.ack_timeout
    }

    /// The event was processed. The engine forgets it.
    ///
    /// Anything this handler published earlier on the same connection is
    /// handed to the engine first. Use
    /// [`publish_ack`](crate::EmergentHandler::publish_ack) for an output that
    /// must not be lost: a plain `publish` can still be refused.
    ///
    /// # Errors
    ///
    /// [`ClientError::StaleDelivery`] when the ack timeout passed first: the
    /// event has been or will be delivered again. Any other error means the
    /// engine could not be told, with the same result.
    pub async fn ack(mut self) -> Result<()> {
        self.settler.settle(Outcome::Ack, None).await
    }

    /// The event could not be processed. The engine delivers it again after a
    /// backoff, or publishes `system.dead.<name>` with this reason if this was
    /// the last attempt.
    ///
    /// # Errors
    ///
    /// The same as [`ack`](Self::ack).
    pub async fn nack(mut self, reason: impl Into<String>) -> Result<()> {
        self.settler
            .settle(Outcome::Nack, Some(reason.into()))
            .await
    }

    /// Hand the event back untouched. It is delivered again at once and this
    /// attempt does not count.
    ///
    /// # Errors
    ///
    /// The same as [`ack`](Self::ack).
    pub async fn release(mut self) -> Result<()> {
        self.settler.settle(Outcome::Release, None).await
    }

    /// Restart the ack timeout, for work that takes longer than
    /// [`ack_timeout`](Self::ack_timeout).
    ///
    /// # Errors
    ///
    /// The same as [`ack`](Self::ack). On [`ClientError::StaleDelivery`], stop
    /// working: somebody else has the event.
    pub async fn extend(&self) -> Result<()> {
        self.settler.send(Outcome::Extend, None).await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Ack,
    Nack,
    Release,
    Extend,
}

impl Outcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ack => "ack",
            Self::Nack => "nack",
            Self::Release => "release",
            Self::Extend => "extend",
        }
    }
}

struct Settlement {
    id: String,
    outcome: Outcome,
    error: Option<String>,
    /// Absent when the delivery was dropped and nobody is listening.
    reply: Option<oneshot::Sender<Result<()>>>,
}

/// A delivery's way of telling the engine what became of it.
struct Settler {
    id: String,
    settled: bool,
    tx: mpsc::UnboundedSender<Settlement>,
    publishes: Option<PublishWatcher>,
}

impl std::fmt::Debug for Settler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settler")
            .field("id", &self.id)
            .field("settled", &self.settled)
            .finish()
    }
}

impl Settler {
    async fn settle(&mut self, outcome: Outcome, error: Option<String>) -> Result<()> {
        // Set only once the settlement is sent. A caller cancelled during the
        // flush has settled nothing, and drop still reports it.
        self.flush().await;
        self.settled = true;
        self.send(outcome, error).await
    }

    async fn flush(&self) {
        if let Some(publishes) = &self.publishes {
            publishes.flush().await;
        }
    }

    async fn send(&self, outcome: Outcome, error: Option<String>) -> Result<()> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Settlement {
                id: self.id.clone(),
                outcome,
                error,
                reply: Some(reply),
            })
            .map_err(|_| disconnected())?;
        answer.await.unwrap_or_else(|_| Err(disconnected()))
    }

    fn give_up(&mut self, outcome: Outcome, error: Option<String>) {
        if !std::mem::replace(&mut self.settled, true) {
            let _ = self.tx.send(Settlement {
                id: std::mem::take(&mut self.id),
                outcome,
                error,
                reply: None,
            });
        }
    }
}

impl Drop for Settler {
    fn drop(&mut self) {
        self.give_up(
            Outcome::Nack,
            Some("dropped without being acknowledged".into()),
        );
    }
}

fn disconnected() -> ClientError {
    ClientError::ConnectionFailed("the connection closed before the delivery was settled".into())
}

/// The events of a durable subscription, each to be settled.
///
/// Returned by `subscribe_durable`. It ends when the engine asks the primitive
/// to stop or the connection closes. Deliveries already taken can still be
/// settled after an orderly stop.
pub struct DeliveryStream {
    receiver: mpsc::Receiver<Delivery>,
    publishes: Option<PublishWatcher>,
}

impl DeliveryStream {
    /// The next delivery, or `None` once the subscription has ended.
    pub async fn next(&mut self) -> Option<Delivery> {
        self.receiver.recv().await
    }

    /// Settle a delivery by what the caller's function returned.
    ///
    /// The publishes the function queued are part of its work. One the engine
    /// refused fails the attempt, so its event is not acknowledged with the
    /// result missing.
    pub(crate) async fn conclude(
        &self,
        delivery: Delivery,
        before: Option<PublishStats>,
        result: std::result::Result<(), String>,
    ) {
        let id = delivery.message.id.clone();
        let result = match (&self.publishes, before) {
            (Some(publishes), Some(before)) if result.is_ok() => {
                publishes.flush().await;
                let lost = lost_since(before, publishes.stats());
                if lost == 0 {
                    result
                } else {
                    Err(format!("the engine did not take {lost} published event(s)"))
                }
            }
            _ => result,
        };
        let settled = match result {
            Ok(()) => delivery.ack().await,
            Err(reason) => {
                warn!(message.id = %id, attempt = delivery.attempt(), "event not processed: {reason}");
                delivery.nack(reason).await
            }
        };
        if let Err(error) = settled {
            warn!(message.id = %id, "event will be delivered again: {error}");
        }
    }

    /// The publish counters to compare against in [`conclude`](Self::conclude).
    pub(crate) fn publish_stats(&self) -> Option<PublishStats> {
        self.publishes.as_ref().map(PublishWatcher::stats)
    }
}

/// How many publishes were refused or went unanswered between two readings.
const fn lost_since(before: PublishStats, now: PublishStats) -> u64 {
    (now.rejected + now.unanswered) - (before.rejected + before.unanswered)
}

impl Stream for DeliveryStream {
    type Item = Delivery;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.receiver.poll_recv(cx)
    }
}

impl Drop for DeliveryStream {
    fn drop(&mut self) {
        // Nobody started on these, so they do not cost their events an attempt.
        self.receiver.close();
        while let Ok(mut delivery) = self.receiver.try_recv() {
            delivery.settler.give_up(Outcome::Release, None);
        }
    }
}

#[derive(Deserialize)]
struct Reply {
    deliveries: Vec<Handed>,
    stale: HashSet<String>,
    max_deliveries: u32,
    ack_timeout_ms: u64,
}

#[derive(Deserialize)]
struct Handed {
    delivery: String,
    attempt: u32,
    message: EmergentMessage,
}

/// Why one request got no answer that can be used.
enum Refused {
    /// The engine never looked at it. Repeating it is safe.
    Busy(Duration),
    /// No reply came. It may have been applied.
    Unanswered,
    /// The engine will not serve this primitive, or is gone.
    Final(ClientError),
}

/// One request to the engine: settle these, and hand over up to `max` more.
async fn exchange(
    client: &IpcConnection,
    topics: Option<&[String]>,
    settlements: &[Settlement],
    max: usize,
) -> std::result::Result<Reply, Refused> {
    let settle: Vec<Value> = settlements
        .iter()
        .map(|s| json!({"delivery": s.id, "outcome": s.outcome.as_str(), "error": s.error}))
        .collect();
    let mut payload = json!({ "settle": settle, "max": max });
    if let Some(topics) = topics {
        payload["topics"] = json!(topics);
    }
    let envelope = IpcEnvelope::new_request("message_broker", "DeliveryRequest", payload);
    let budget = IpcClientConfig::default().default_timeout;
    let response = match within_ipc_budget(budget, client.request(envelope)).await {
        Ok(response) => response,
        Err(IpcError::Timeout) => return Err(Refused::Unanswered),
        Err(error) => return Err(Refused::Final(error.into())),
    };
    if !response.success {
        return Err(match response.error_code.as_deref() {
            code if is_busy(code) => Refused::Busy(BUSY_RETRY),
            Some("TIMEOUT") => Refused::Unanswered,
            code => Refused::Final(ClientError::SubscriptionFailed(rejection_reason(
                code,
                response.error.as_deref(),
            ))),
        });
    }
    let payload = response.payload.unwrap_or_default();
    if let Some(reason) = payload.get("error").and_then(Value::as_str) {
        // The engine's store failed, and rolled the whole request back.
        if payload.get("retry").and_then(Value::as_bool) == Some(true) {
            warn!("the engine could not deliver, trying again: {reason}");
            return Err(Refused::Busy(STORE_RETRY));
        }
        return Err(Refused::Final(ClientError::SubscriptionFailed(
            reason.into(),
        )));
    }
    serde_json::from_value(payload).map_err(|error| {
        Refused::Final(ClientError::ProtocolError(format!(
            "invalid delivery reply: {error}"
        )))
    })
}

/// Open a durable subscription on a connection that has no stream yet.
pub(crate) async fn subscribe(
    client: &Arc<IpcConnection>,
    publishes: Option<PublishWatcher>,
    name: &str,
    kind: &'static str,
    topics: Vec<String>,
    concurrency: usize,
) -> Result<DeliveryStream> {
    if !(1..=MAX_CONCURRENCY).contains(&concurrency) {
        return Err(ClientError::SubscriptionFailed(format!(
            "concurrency must be between 1 and {MAX_CONCURRENCY}, got {concurrency}"
        )));
    }
    // Ask first. A refusal says what to change, and subscribing to a doorbell
    // on an engine that has none would look like a quiet topic.
    loop {
        match exchange(client, Some(&topics), &[], 0).await {
            Ok(_) => break,
            Err(Refused::Busy(wait)) => time::sleep(wait).await,
            Err(Refused::Unanswered) => return Err(ClientError::Timeout),
            Err(Refused::Final(error)) => return Err(error),
        }
    }
    let doorbell = format!("DeliveriesReady.{name}");
    subscribe_topics(client, vec![doorbell.clone()]).await?;
    let push = client.take_push_receiver().ok_or_else(|| {
        ClientError::SubscriptionFailed("this client already has a message stream".into())
    })?;

    if let Some(publishes) = &publishes {
        publishes.wait_when_busy();
    }
    info!(primitive.name = %name, concurrency, "durable subscription open");
    let (tx, receiver) = mpsc::channel(concurrency);
    let (settle_tx, settle_rx) = mpsc::unbounded_channel();
    let pump = Pump {
        client: Arc::clone(client),
        publishes: publishes.clone(),
        name: name.to_string(),
        kind,
        doorbell,
        concurrency,
        unwrap_stdout: unwraps_stdout_by_env(),
        tx: Some(tx),
        settle_tx: Some(settle_tx),
        settle_rx,
    };
    client.spawn(pump.run(push));
    Ok(DeliveryStream {
        receiver,
        publishes,
    })
}

/// Moves deliveries and settlements between the engine and the primitive.
///
/// It keeps at most `concurrency` deliveries out at once, which is also the
/// capacity of the channel it hands them over on, so sending never waits.
struct Pump {
    client: Arc<IpcConnection>,
    publishes: Option<PublishWatcher>,
    name: String,
    kind: &'static str,
    doorbell: String,
    concurrency: usize,
    unwrap_stdout: bool,
    /// Gone once the primitive is stopping.
    tx: Option<mpsc::Sender<Delivery>>,
    /// Cloned into each delivery. Dropped on stop, so that `settle_rx` ends
    /// with the last outstanding one.
    settle_tx: Option<mpsc::UnboundedSender<Settlement>>,
    settle_rx: mpsc::UnboundedReceiver<Settlement>,
}

impl Pump {
    async fn run(mut self, mut push: PushReceiver) {
        let mut held = 0;
        // Whether the engine may have more than it last handed over.
        let mut more = true;
        let mut pending: Vec<Settlement> = Vec::new();
        loop {
            while pending.len() < MAX_SETTLEMENTS
                && let Ok(settlement) = self.settle_rx.try_recv()
            {
                pending.push(settlement);
            }
            if self.tx.as_ref().is_some_and(mpsc::Sender::is_closed) {
                self.stop();
            }
            let finished = pending
                .iter()
                .filter(|s| s.outcome != Outcome::Extend)
                .count();
            let max = match &self.tx {
                Some(_) if more => self.concurrency - (held - finished),
                _ => 0,
            };

            if !pending.is_empty() || max > 0 {
                match exchange(&self.client, None, &pending, max).await {
                    Ok(reply) => {
                        for settlement in pending.drain(..) {
                            settlement.answer(&reply.stale);
                        }
                        held = held - finished + reply.deliveries.len();
                        if max > 0 {
                            more = reply.deliveries.len() == max;
                        }
                        self.hand_over(reply);
                    }
                    Err(Refused::Busy(wait)) => time::sleep(wait).await,
                    // Settlements that did arrive come back as stale, which
                    // is the honest answer: nobody knows.
                    Err(Refused::Unanswered) => {
                        warn!(primitive.name = %self.name, "the engine did not answer, asking again");
                    }
                    Err(Refused::Final(error)) => {
                        warn!(primitive.name = %self.name, "durable subscription ended: {error}");
                        return;
                    }
                }
                // Look at the doorbell without waiting on it.
                while let Ok(notification) = push.try_recv() {
                    more |= self.notice(&notification);
                }
                continue;
            }

            tokio::select! {
                settlement = self.settle_rx.recv() => match settlement {
                    Some(settlement) => pending.push(settlement),
                    None => break,
                },
                notification = push.recv() => match notification {
                    Some(notification) => more |= self.notice(&notification),
                    None => {
                        debug!(primitive.name = %self.name, "engine connection closed");
                        return;
                    }
                },
                () = time::sleep(POLL_INTERVAL), if self.tx.is_some() => more = true,
            }
        }
        debug!(primitive.name = %self.name, "durable subscription closed");
    }

    /// Take no more events. What is out can still be settled.
    fn stop(&mut self) {
        self.tx = None;
        self.settle_tx = None;
    }

    /// React to a push. Returns whether it was the doorbell.
    fn notice(&mut self, push: &acton_reactive::ipc::IpcPushNotification) -> bool {
        if push.message_type == "system.shutdown"
            && extract_shutdown_kind(&push.payload).as_deref() == Some(self.kind)
        {
            info!(primitive.name = %self.name, "shutting down (engine requested)");
            self.stop();
        }
        push.message_type == self.doorbell
    }

    fn hand_over(&self, reply: Reply) {
        let (Some(tx), Some(settle_tx)) = (&self.tx, &self.settle_tx) else {
            return;
        };
        for handed in reply.deliveries {
            let message = if self.unwrap_stdout {
                handed.message.unwrap_stdout()
            } else {
                handed.message
            };
            let delivery = Delivery {
                message,
                attempt: handed.attempt,
                max_deliveries: reply.max_deliveries,
                ack_timeout: Duration::from_millis(reply.ack_timeout_ms),
                settler: Settler {
                    id: handed.delivery,
                    settled: false,
                    tx: settle_tx.clone(),
                    publishes: self.publishes.clone(),
                },
            };
            if let Err(error) = tx.try_send(delivery) {
                // The stream was dropped while the request was out.
                error.into_inner().settler.give_up(Outcome::Release, None);
            }
        }
    }
}

impl Settlement {
    fn answer(self, stale: &HashSet<String>) {
        let result = if stale.contains(&self.id) {
            Err(ClientError::StaleDelivery)
        } else {
            Ok(())
        };
        if let Some(reply) = self.reply {
            let _ = reply.send(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery(id: &str) -> (Delivery, mpsc::UnboundedReceiver<Settlement>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let delivery = Delivery {
            message: EmergentMessage::new("task"),
            attempt: 2,
            max_deliveries: 3,
            ack_timeout: Duration::from_secs(1),
            settler: Settler {
                id: id.into(),
                settled: false,
                tx,
                publishes: None,
            },
        };
        (delivery, rx)
    }

    #[tokio::test]
    async fn dropping_a_delivery_reports_a_failed_attempt() -> std::result::Result<(), String> {
        let (delivery, mut rx) = delivery("1.2");
        assert!(!delivery.is_last_attempt());
        drop(delivery);
        let settlement = rx.recv().await.ok_or("nothing settled")?;
        assert_eq!(settlement.id, "1.2");
        assert_eq!(settlement.outcome, Outcome::Nack);
        assert!(rx.recv().await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn a_settled_delivery_is_reported_once_with_the_engines_verdict()
    -> std::result::Result<(), String> {
        for (stale, expected) in [
            (HashSet::new(), true),
            (HashSet::from(["1.2".into()]), false),
        ] {
            let (delivery, mut rx) = delivery("1.2");
            let engine = async {
                if let Some(settlement) = rx.recv().await {
                    assert_eq!(settlement.outcome, Outcome::Ack);
                    settlement.answer(&stale);
                }
                rx.recv().await
            };
            let (acked, extra) = tokio::join!(delivery.ack(), engine);
            assert_eq!(acked.is_ok(), expected);
            assert!(extra.is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn an_acknowledgement_fails_when_the_connection_is_gone() {
        let (delivery, rx) = delivery("1.2");
        drop(rx);
        assert!(matches!(
            delivery.ack().await,
            Err(ClientError::ConnectionFailed(_))
        ));
    }

    #[tokio::test]
    async fn dropping_the_stream_releases_what_nobody_started() -> std::result::Result<(), String> {
        let (tx, receiver) = mpsc::channel(1);
        let (delivery, mut rx) = delivery("7.1");
        tx.try_send(delivery).map_err(|e| e.to_string())?;
        drop(DeliveryStream {
            receiver,
            publishes: None,
        });
        let settlement = rx.recv().await.ok_or("nothing settled")?;
        assert_eq!(settlement.outcome, Outcome::Release);
        assert!(rx.recv().await.is_none());
        Ok(())
    }
}
