//! Live updates for a page from where its routes are answered.
//!
//! Pages name the shared-state channels they follow (`data-shared-state-channel`)
//! and react to `shared-state-*` events with `fx-global-...` actions. In a browser,
//! HyperChad's web runtime receives those events; a native host receives them from
//! a [`LiveSource`], such as a remote origin's server.

use std::collections::BTreeSet;
use std::pin::Pin;

use futures::Future;

/// Something a live source tells the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveMessage {
    /// The source is connected (`shared-state-connected`).
    Connected,
    /// The source lost its connection and is reconnecting
    /// (`shared-state-disconnected`).
    Disconnected,
    /// An event for the page's actions: its global event name (such as
    /// `shared-state-event`) and its JSON value.
    Event {
        /// The global event name, without any prefix.
        name: String,
        /// The event's JSON value.
        value: String,
    },
}

impl LiveMessage {
    /// The global event a page's `fx-global-...` actions see, and its value.
    #[must_use]
    pub fn global_event(&self) -> (&str, Option<&str>) {
        match self {
            Self::Connected => ("shared-state-connected", None),
            Self::Disconnected => ("shared-state-disconnected", None),
            Self::Event { name, value } => (name, Some(value)),
        }
    }
}

/// Where a host receives live updates for the channels its page follows.
pub trait LiveSource: Send + Sync {
    /// Delivers live messages for the channels most recently sent on `channels`
    /// to `sink` until `channels` is closed, reconnecting as needed.
    fn run<'a>(
        &'a self,
        channels: flume::Receiver<BTreeSet<String>>,
        sink: Box<dyn Fn(LiveMessage) + Send + Sync + 'a>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
}
