//! Indexed streams carried by ordinary Emergent messages.

mod publisher;
mod subscriber;

pub use publisher::StreamPublisher;
pub(crate) use publisher::{OpenStreams, OutgoingFrame};
pub use subscriber::{StreamEvent, StreamSubscriber};

use mti::prelude::{MagicTypeIdExt, V7};
use std::{fmt, sync::Arc};

// The largest integer all SDKs, including TypeScript, can represent exactly.
const MAX_INDEX: u64 = (1 << 53) - 1;

/// Identifies a single run of indexed messages, even when several runs
/// share one correlation ID. Publishers generate a fresh `str_` UUIDv7 TypeID.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StreamId(Arc<str>);

impl StreamId {
    fn new() -> Self {
        Self("str".create_type_id::<V7>().to_string().into())
    }

    fn parse(value: &str) -> Option<Self> {
        (!value.strip_prefix("str_")?.is_empty()).then(|| Self(value.into()))
    }

    /// The wire representation in `metadata.stream_id`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
