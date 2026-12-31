//! Convenient re-exports for common usage.
//!
//! This module provides a single import for the most commonly used types:
//!
//! ```rust,ignore
//! use emergent_client::prelude::*;
//!
//! let mut sink = EmergentSink::connect("my_sink").await?;
//! let mut stream = sink.subscribe(["timer.tick"]).await?;
//!
//! while let Some(msg) = stream.next().await {
//!     let payload: MyPayload = msg.payload_as()?;
//!     println!("Received: {:?}", payload);
//! }
//! ```

pub use crate::connection::reconnect::{
    ReconnectPolicy, run_reconnecting_handler, run_reconnecting_sink, run_reconnecting_source,
};
pub use crate::connection::{EmergentHandler, EmergentSink, EmergentSource, VerifiedAgent};
pub use crate::durable::{Delivery, DeliveryStream};
pub use crate::error::ClientError;
pub use crate::message::{EmergentMessage, create_message};
pub use crate::stream::MessageStream;
pub use crate::subscribe::IntoSubscription;
pub use crate::types::{SystemEventPayload, SystemShutdownPayload};
pub use crate::{Result, StreamEvent, StreamId, StreamPublisher, StreamSubscriber};

// Re-export StreamExt for convenient stream operations
pub use futures::StreamExt;
