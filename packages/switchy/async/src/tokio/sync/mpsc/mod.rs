//! Multi-producer, single-consumer channel implementation.
//!
//! This module provides MPSC channels for message passing between tasks.

pub mod flume;
pub mod tokio;

pub use tokio::*;

/// Tokio's `mpsc` API: [`channel`] (bounded; its halves are [`BoundedSender`] and
/// [`BoundedReceiver`]) and [`unbounded_channel`], as on the other backends.
pub use ::tokio::sync::mpsc::{
    OwnedPermit, Permit, Receiver as BoundedReceiver, Sender as BoundedSender, UnboundedReceiver,
    UnboundedSender, WeakSender as WeakBoundedSender, WeakUnboundedSender, channel, error,
    unbounded_channel,
};

/// Capacity-limited async channels, including reservations and explicit closure.
pub mod bounded {
    pub use crate::bounded::*;
}
