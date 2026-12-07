//! How a connection reaches its peer, and how well: what route selection
//! (in `switchy_connect`) scores, and what diagnostics show.

use std::time::Duration;

use crate::observe::Details;

/// How a route reaches the peer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum RouteKind {
    /// Straight to the peer's address (including after hole punching).
    Direct,
    /// Through a relay, named by URL.
    Relayed {
        /// The relay's URL.
        relay: String,
    },
    /// Some other mechanism, named.
    Other {
        /// What the mechanism is.
        kind: String,
    },
}

impl RouteKind {
    /// Whether this route goes through a relay.
    #[must_use]
    pub const fn is_relayed(&self) -> bool {
        matches!(self, Self::Relayed { .. })
    }
}

/// Counters for a route, since it opened. Fields a backend cannot measure
/// are `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RouteStats {
    /// Bytes sent on this route, including protocol overhead.
    pub bytes_sent: u64,
    /// Bytes received on this route, including protocol overhead.
    pub bytes_received: u64,
    /// Packets (or frames) declared lost.
    pub lost: Option<u64>,
    /// Congestion events (the sender backed off).
    pub congestion_events: Option<u64>,
    /// The congestion window, in bytes.
    pub congestion_window: Option<u64>,
    /// The sender's estimate of the route's bandwidth, in bytes per second.
    pub bandwidth_estimate: Option<u64>,
}

/// One route of a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RouteInfo {
    /// How it reaches the peer.
    pub kind: RouteKind,
    /// The remote end, for display (a socket address, a relay URL).
    pub remote: String,
    /// The latest round-trip time, when measured.
    pub rtt: Option<Duration>,
    /// Whether the connection currently sends on this route.
    pub selected: bool,
    /// Its counters, when the backend keeps them.
    pub stats: Option<RouteStats>,
    /// What the backend knows about it beyond the above (local and remote
    /// socket, MTU, path id), by name.
    pub details: Details,
}

/// A relay an endpoint uses or may use.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RelayStatus {
    /// The relay's URL.
    pub url: String,
    /// Whether peers are told to reach this endpoint through it.
    pub home: bool,
    /// Whether the endpoint is connected to it.
    pub connected: bool,
    /// The latest measured latency to it.
    pub latency: Option<Duration>,
    /// Whether the latest network report found it the best relay to use
    /// (the one a home relay is chosen from), whether or not it is home yet.
    pub preferred: bool,
    /// Why it refuses this endpoint, when it does.
    pub refused: Option<String>,
}
