use super::{MAX_INDEX, StreamId};
use crate::{
    ClientError, EmergentMessage, Result,
    publish_watch::PublishWatcher,
    types::{CausationId, CorrelationId, MessageId, MessageType, PrimitiveName, Timestamp},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

/// Only the fields common to all frames survive between sends.
struct Identity {
    id: StreamId,
    topic: MessageType,
    source: PrimitiveName,
    correlation: CorrelationId,
    causation: Option<CausationId>,
}

enum Body {
    Start,
    Chunk(Value),
    End(Option<String>),
}

/// One position in the connection's ordered publish queue.
pub(crate) struct OutgoingFrame {
    identity: Arc<Identity>,
    index: u64,
    body: Body,
}

impl OutgoingFrame {
    fn into_message(self) -> EmergentMessage {
        let (phase, payload, error) = match self.body {
            Body::Start => ("start", json!({}), None),
            Body::Chunk(payload) => ("chunk", payload, None),
            Body::End(error) => ("end", json!({}), error),
        };
        let mut metadata = json!({
            "stream_id": self.identity.id.as_str(), "stream": phase, "index": self.index
        });
        if let Some(error) = error {
            metadata["error"] = Value::String(error);
        }
        EmergentMessage {
            id: MessageId::new(),
            timestamp_ms: Timestamp::now(),
            source: self.identity.source.clone(),
            message_type: self.identity.topic.clone(),
            correlation_id: Some(self.identity.correlation.clone()),
            causation_id: self.identity.causation.clone(),
            payload,
            metadata: Some(metadata),
        }
    }

    fn interrupted(identity: Arc<Identity>, index: u64) -> Self {
        Self {
            identity,
            index,
            body: Body::End(Some("interrupted".into())),
        }
    }
}

/// The watcher alone owns this table. Shutdown finishes only streams whose
/// start passed through the queue without a corresponding end.
#[derive(Default)]
pub(crate) struct OpenStreams(BTreeMap<StreamId, (Arc<Identity>, u64)>);

impl OpenStreams {
    pub(crate) fn observe(&mut self, frame: OutgoingFrame) -> EmergentMessage {
        let id = &frame.identity.id;
        if matches!(frame.body, Body::End(_)) {
            self.0.remove(id);
        } else {
            self.0
                .insert(id.clone(), (frame.identity.clone(), frame.index + 1));
        }
        frame.into_message()
    }

    // When Drop could not queue an end, only this table still owns the
    // identity. Queued frames and a live publisher each hold a strong reference.
    pub(crate) fn interrupt_abandoned(&self) -> Option<OutgoingFrame> {
        let (identity, index) = self
            .0
            .values()
            .find(|(identity, _)| Arc::strong_count(identity) == 1)?;
        Some(OutgoingFrame::interrupted(identity.clone(), *index))
    }

    pub(crate) fn interrupt_next(&self) -> Option<OutgoingFrame> {
        let (_, (identity, index)) = self.0.first_key_value()?;
        Some(OutgoingFrame::interrupted(identity.clone(), *index))
    }
}

/// A single ordered run of messages. Create one with
/// [`EmergentSource::open_stream`](crate::EmergentSource::open_stream) or
/// [`EmergentHandler::open_stream`](crate::EmergentHandler::open_stream).
///
/// Opening and writing wait for space in the connection's bounded queue.
/// Check the primitive's publish statistics for asynchronous refusals.
/// Closing waits for the broker to acknowledge the end. Earlier frames
/// may still have been refused or lost before reaching a subscriber.
///
/// ```no_run
/// # use emergent_client::prelude::*;
/// # async fn publish(source: &EmergentSource) -> Result<()> {
/// let mut stream = source.open_stream("answer.text", None).await?;
/// stream.chunk("Hello").await?;
/// stream.chunk(" world").await?;
/// stream.close().await?;
/// # Ok(())
/// # }
/// ```
#[must_use = "dropping an open stream signals interruption"]
pub struct StreamPublisher {
    watcher: PublishWatcher,
    identity: Arc<Identity>,
    next: u64,
    closed: bool,
}

impl StreamPublisher {
    pub(crate) async fn open(
        watcher: &PublishWatcher,
        source: &str,
        topic: &str,
        cause: Option<&EmergentMessage>,
    ) -> Result<Self> {
        let identity = Arc::new(Identity {
            id: StreamId::new(),
            topic: MessageType::new(topic)
                .map_err(|e| ClientError::PublishFailed(e.to_string()))?,
            source: PrimitiveName::new(source)
                .map_err(|e| ClientError::ConnectionFailed(e.to_string()))?,
            correlation: cause
                .and_then(|msg| msg.correlation_id.clone())
                .unwrap_or_default(),
            causation: cause.map(|msg| msg.id().into()),
        });
        watcher
            .publish_frame(OutgoingFrame {
                identity: identity.clone(),
                index: 0,
                body: Body::Start,
            })
            .await?;
        Ok(Self {
            watcher: watcher.clone(),
            identity,
            next: 1,
            closed: false,
        })
    }

    /// Unique identifier shared by this run's frames.
    #[must_use]
    pub fn stream_id(&self) -> &StreamId {
        &self.identity.id
    }

    /// The initiating message's correlation ID, or a fresh one.
    #[must_use]
    pub fn correlation_id(&self) -> &CorrelationId {
        &self.identity.correlation
    }

    /// Queue the next payload. Failed serialization or cancelled queue
    /// admission leaves the index available for the next call.
    pub async fn chunk(&mut self, payload: impl Serialize) -> Result<()> {
        if self.next >= MAX_INDEX {
            return Err(ClientError::PublishFailed("stream index exhausted".into()));
        }
        self.send(Body::Chunk(serde_json::to_value(payload)?))
            .await?;
        self.next += 1;
        Ok(())
    }

    /// Send a successful end and wait for the broker acknowledgement.
    /// Consuming the publisher prevents further writes.
    pub async fn close(self) -> Result<()> {
        self.finish(None).await
    }

    /// End early and include a reason in `metadata.error`.
    pub async fn interrupt(self, reason: &str) -> Result<()> {
        let reason = if reason.trim().is_empty() {
            "interrupted"
        } else {
            reason
        };
        self.finish(Some(reason.to_owned())).await
    }

    async fn send(&self, body: Body) -> Result<()> {
        self.watcher
            .publish_frame(OutgoingFrame {
                identity: self.identity.clone(),
                index: self.next,
                body,
            })
            .await
    }

    async fn finish(mut self, error: Option<String>) -> Result<()> {
        let frame = OutgoingFrame {
            identity: self.identity.clone(),
            index: self.next,
            body: Body::End(error),
        };
        let budget = acton_reactive::ipc::IpcClientConfig::default().default_timeout;
        tokio::time::timeout(budget, async {
            let reply = self.watcher.finish_stream(frame).await?;
            // If this future is cancelled while waiting for the ack, the
            // watcher still owns the end. Drop must not send a second one.
            self.closed = true;
            reply
                .await
                .map_err(|_| ClientError::ConnectionFailed("stream end lost its reply".into()))?
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }
}

impl Drop for StreamPublisher {
    fn drop(&mut self) {
        if !self.closed {
            self.watcher
                .try_interrupt(OutgoingFrame::interrupted(self.identity.clone(), self.next));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_full_at_drop_preserves_the_last_chunk_before_interrupting()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut streams = OpenStreams::default();
        let identity = Arc::new(Identity {
            id: StreamId::new(),
            topic: MessageType::new("answer.text")?,
            source: PrimitiveName::new("worker")?,
            correlation: CorrelationId::new(),
            causation: None,
        });
        let start = streams.observe(OutgoingFrame {
            identity: identity.clone(),
            index: 0,
            body: Body::Start,
        });
        // A queued chunk still owns a reference even after the publisher drops.
        let queued = OutgoingFrame {
            identity,
            index: 1,
            body: Body::Chunk(json!(7)),
        };
        assert!(streams.interrupt_abandoned().is_none());
        let chunk = streams.observe(queued);
        assert_eq!(chunk.payload, 7);
        let interrupted = streams
            .interrupt_abandoned()
            .ok_or("missing interrupted end")?;
        let end = streams.observe(interrupted);
        assert_eq!(end.correlation_id, start.correlation_id);
        assert_eq!(
            end.metadata,
            Some(json!({
                "stream_id": start.metadata.ok_or("missing metadata")?["stream_id"],
                "stream":"end", "index":2, "error":"interrupted"
            }))
        );
        assert!(streams.interrupt_next().is_none());
        Ok(())
    }
}
