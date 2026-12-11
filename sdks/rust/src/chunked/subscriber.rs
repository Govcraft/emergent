use super::{MAX_INDEX, StreamId};
use crate::{
    EmergentMessage, MessageStream,
    types::{CorrelationId, MessageType, PrimitiveName},
};
use futures::{Stream, StreamExt, stream};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::time::Instant;

/// One observation from a [`StreamSubscriber`]. Different IDs may interleave.
#[derive(Debug)]
pub enum StreamEvent {
    /// An explicit start at index zero.
    Start {
        /// The run that opened.
        stream_id: StreamId,
        /// Original start message.
        message: EmergentMessage,
    },
    /// One payload, available immediately without waiting for an end.
    Chunk {
        /// The run containing this chunk.
        stream_id: StreamId,
        /// Position within the run, starting at one.
        index: u64,
        /// Original message including the chunk payload.
        message: EmergentMessage,
    },
    /// Completion or interruption.
    End {
        /// The run that closed.
        stream_id: StreamId,
        /// End position, or the next expected position at EOF.
        index: u64,
        /// Reason for interruption, absent on success.
        error: Option<String>,
        /// Original end message. Absent if the input closed first.
        message: Option<EmergentMessage>,
    },
    /// The next event is the observed frame. Missing frames are never replayed.
    Gap {
        /// The affected run.
        stream_id: StreamId,
        /// First missing position, zero when joining late.
        expected: u64,
        /// Position of the observed frame.
        received: u64,
    },
    /// No new frame arrived before this run's idle deadline.
    Timeout {
        /// The run that expired.
        stream_id: StreamId,
        /// First position that did not arrive.
        expected: u64,
    },
}

impl StreamEvent {
    /// Observed position, or the first missing position for a timeout
    /// or an end synthesized at EOF.
    #[must_use]
    pub fn index(&self) -> u64 {
        match self {
            Self::Start { .. } => 0,
            Self::Chunk { index, .. } | Self::End { index, .. } => *index,
            Self::Gap { received, .. } => *received,
            Self::Timeout { expected, .. } => *expected,
        }
    }

    /// The run associated with any event variant.
    #[must_use]
    pub fn stream_id(&self) -> &StreamId {
        match self {
            Self::Start { stream_id, .. }
            | Self::Chunk { stream_id, .. }
            | Self::End { stream_id, .. }
            | Self::Gap { stream_id, .. }
            | Self::Timeout { stream_id, .. } => stream_id,
        }
    }
}

enum Phase {
    Start,
    Chunk,
    End(Option<String>),
}

impl Phase {
    fn parse(metadata: &Value, index: u64) -> Option<Self> {
        let error = metadata.get("error");
        match (metadata.get("stream")?.as_str()?, index, error) {
            ("start", 0, None) => Some(Self::Start),
            ("chunk", 1..=MAX_INDEX, None) => Some(Self::Chunk),
            ("end", 1..=MAX_INDEX, None) => Some(Self::End(None)),
            ("end", 1..=MAX_INDEX, Some(Value::String(reason))) if !reason.is_empty() => {
                Some(Self::End(Some(reason.clone())))
            }
            _ => None,
        }
    }
}

struct Active {
    source: PrimitiveName,
    topic: MessageType,
    correlation: CorrelationId,
    expected: u64,
    last_seen: Instant,
}

/// No timers or transport here. Input and clock readings are explicit.
/// Only a gap needs to retain a frame across calls.
#[derive(Default)]
struct Tracker {
    active: BTreeMap<StreamId, Active>,
    pending: Option<StreamEvent>,
    finished: HashSet<StreamId>,
    finish_order: VecDeque<StreamId>,
}

impl Tracker {
    // A repeated end or a late chunk after expiry must not reopen the run.
    // Bound this history so a long-lived subscriber can forget old IDs.
    fn finish(&mut self, id: &StreamId) {
        self.active.remove(id);
        if self.finish_order.len() == 1024
            && let Some(old) = self.finish_order.pop_front()
        {
            self.finished.remove(&old);
        }
        self.finish_order.push_back(id.clone());
        self.finished.insert(id.clone());
    }

    fn observe(&mut self, message: EmergentMessage, now: Instant) -> Option<StreamEvent> {
        let metadata = message.metadata.as_ref()?;
        let stream_id = StreamId::parse(metadata.get("stream_id")?.as_str()?)?;
        if self.finished.contains(&stream_id) {
            return None;
        }
        let index = metadata.get("index")?.as_u64()?;
        let phase = Phase::parse(metadata, index)?;
        let correlation = message.correlation_id.as_ref()?;
        let active = self
            .active
            .entry(stream_id.clone())
            .or_insert_with(|| Active {
                source: message.source.clone(),
                topic: message.message_type.clone(),
                correlation: correlation.clone(),
                expected: 0,
                last_seen: now,
            });
        let expected = active.expected;
        if index < expected
            || active.source != message.source
            || active.topic != message.message_type
            || active.correlation != *correlation
        {
            return None;
        }
        active.expected = index + 1;
        active.last_seen = now;

        let gap = (index > expected).then(|| StreamEvent::Gap {
            stream_id: stream_id.clone(),
            expected,
            received: index,
        });
        let event = match phase {
            Phase::Start => StreamEvent::Start { stream_id, message },
            Phase::Chunk => StreamEvent::Chunk {
                stream_id,
                index,
                message,
            },
            Phase::End(error) => {
                self.finish(&stream_id);
                StreamEvent::End {
                    stream_id,
                    index,
                    error,
                    message: Some(message),
                }
            }
        };
        if gap.is_some() {
            self.pending = Some(event);
            gap
        } else {
            Some(event)
        }
    }

    fn oldest(&self) -> Option<(&StreamId, &Active)> {
        self.active.iter().min_by_key(|(_, run)| run.last_seen)
    }

    fn expire(&mut self, now: Instant, idle: Duration) -> Option<StreamEvent> {
        let (id, run) = self.oldest()?;
        if now.duration_since(run.last_seen) < idle {
            return None;
        }
        let stream_id = id.clone();
        let expected = run.expected;
        self.finish(&stream_id);
        Some(StreamEvent::Timeout {
            stream_id,
            expected,
        })
    }

    fn interrupt(&mut self) -> Option<StreamEvent> {
        let (stream_id, run) = self.active.pop_first()?;
        Some(StreamEvent::End {
            stream_id,
            index: run.expected,
            error: Some("interrupted".into()),
            message: None,
        })
    }
}

struct Input {
    messages: MessageStream,
    tracker: Tracker,
    idle: Duration,
    ended: bool,
}

impl Input {
    async fn next(&mut self) -> Option<StreamEvent> {
        if let Some(event) = self.tracker.pending.take() {
            return Some(event);
        }
        loop {
            if self.ended {
                return self.tracker.interrupt();
            }
            if let Some(timeout) = self.tracker.expire(Instant::now(), self.idle) {
                return Some(timeout);
            }
            let deadline = self
                .tracker
                .oldest()
                .and_then(|(_, run)| run.last_seen.checked_add(self.idle));
            let message = match deadline {
                Some(at) => tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(at) => continue,
                    message = self.messages.next() => message,
                },
                None => self.messages.next().await,
            };
            let Some(message) = message else {
                self.ended = true;
                continue;
            };
            if let Some(event) = self.tracker.observe(message, Instant::now()) {
                return Some(event);
            }
        }
    }
}

/// Incrementally group indexed messages by stream ID, source, topic and
/// correlation. Ignores nonframes, malformed frames, duplicates and changes
/// of identity within an active run. Use the raw [`MessageStream`] for mixed
/// subscriptions when ordinary messages must also be consumed.
pub struct StreamSubscriber(stream::BoxStream<'static, StreamEvent>);

impl StreamSubscriber {
    /// Start tracking frames. Each stream has its own idle deadline measured
    /// from its last accepted frame. Poll regularly to observe deadlines.
    ///
    /// ```no_run
    /// # use emergent_client::prelude::*;
    /// # async fn consume(messages: MessageStream) {
    /// use std::time::Duration;
    /// let mut events = StreamSubscriber::new(messages, Duration::from_secs(30));
    /// while let Some(event) = events.next().await {
    ///     if let StreamEvent::Chunk { message, .. } = event {
    ///         println!("{}", message.payload);
    ///     }
    /// }
    /// # }
    /// ```
    #[must_use]
    pub fn new(messages: MessageStream, idle: Duration) -> Self {
        let input = Input {
            messages,
            tracker: Tracker::default(),
            idle,
            ended: false,
        };
        Self(
            stream::unfold(input, |mut input| async move {
                let event = input.next().await?;
                Some((event, input))
            })
            .fuse()
            .boxed(),
        )
    }

    /// Get the next event, or `None` after all open streams have been interrupted at EOF.
    pub async fn next(&mut self) -> Option<StreamEvent> {
        self.0.next().await
    }
}

impl Stream for StreamSubscriber {
    type Item = StreamEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.as_mut().poll_next(cx)
    }
}

#[cfg(test)]
mod tests;
