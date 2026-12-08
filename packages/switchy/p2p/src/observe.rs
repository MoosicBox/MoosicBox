//! Seeing what endpoints and connections do, and why.
//!
//! Every [`Endpoint`](crate::Endpoint) and [`Connection`](crate::Connection)
//! has an [`Observer`]: a live stream of what happens to it (relays
//! connecting and refusing, dials and their attempts, incoming connections
//! accepted or refused, paths opening, a relayed connection going direct)
//! and a bounded history of its latest events, so a connection can be
//! diagnosed after the fact by someone who was not listening when it was
//! made. Snapshots of the current state are [`Endpoint::status`] and
//! [`Connection::routes`]; what a backend knows beyond the contract (a NAT
//! report, a relay's region, a path's MTU) is in its [`Details`].
//!
//! Events are numbered per observer and stamped with the wall clock and the
//! time since the observer started, both from `switchy_time`, so simulated
//! runs stay deterministic. Observing never slows the observed: a backend
//! records into a ring, and a reader that falls behind is told how many
//! events it missed ([`Missed`]) instead of holding the backend up.
//!
//! [`Endpoint::status`]: crate::Endpoint::status
//! [`Connection::routes`]: crate::Connection::routes

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use switchy_async::sync::Notify;

use crate::addr::{AddrHint, IncomingAddr, PeerAddr};
use crate::error::{CloseReason, ConnectError};
use crate::identity::PeerId;
use crate::route::RouteInfo;

/// How many events an observer keeps by default: its history, and how far a
/// reader may fall behind before it misses events.
pub const DEFAULT_HISTORY: usize = 256;

/// What a backend knows beyond the contract, by name: free-form, so any
/// stack can show its own internals without the contract changing.
///
/// Names are `snake_case`; a backend documents the ones it sets.
pub type Details = BTreeMap<String, Detail>;

/// One value in [`Details`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum Detail {
    /// Text.
    Text(String),
    /// Yes or no.
    Flag(bool),
    /// A count.
    Count(u64),
    /// A signed number.
    Number(i64),
    /// A size, in bytes.
    Bytes(u64),
    /// A rate, in bytes per second.
    Rate(u64),
    /// A length of time.
    Duration(Duration),
    /// A socket address.
    Addr(SocketAddr),
    /// Several values.
    List(Vec<Self>),
    /// Named values.
    Map(BTreeMap<String, Self>),
}

impl From<&str> for Detail {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for Detail {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<bool> for Detail {
    fn from(value: bool) -> Self {
        Self::Flag(value)
    }
}

impl From<u64> for Detail {
    fn from(value: u64) -> Self {
        Self::Count(value)
    }
}

impl From<Duration> for Detail {
    fn from(value: Duration) -> Self {
        Self::Duration(value)
    }
}

impl From<SocketAddr> for Detail {
    fn from(value: SocketAddr) -> Self {
        Self::Addr(value)
    }
}

/// One recorded event.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Observed<E> {
    /// Its number: events of one observer are numbered from 0 with no gaps,
    /// so a reader sees exactly which it missed.
    pub seq: u64,
    /// When it happened, by the wall clock.
    pub at: SystemTime,
    /// When it happened, since the observer started (monotonic).
    pub uptime: Duration,
    /// What happened.
    pub event: E,
}

/// Events a reader missed by falling more than the history behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("missed {count} events")]
pub struct Missed {
    /// How many.
    pub count: u64,
}

struct State<E> {
    ring: VecDeque<Observed<E>>,
    next_seq: u64,
    closed: bool,
}

struct Shared<E> {
    state: Mutex<State<E>>,
    notify: Notify,
    capacity: usize,
    started: switchy_time::Instant,
}

impl<E> Shared<E> {
    fn state(&self) -> MutexGuard<'_, State<E>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The recording side of an observer, held by what is observed.
pub struct Recorder<E> {
    shared: Arc<Shared<E>>,
}

impl<E> Clone for Recorder<E> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<E> std::fmt::Debug for Recorder<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Recorder")
            .field("capacity", &self.shared.capacity)
            .finish_non_exhaustive()
    }
}

impl<E: Clone + Send + 'static> Default for Recorder<E> {
    fn default() -> Self {
        Self::new(DEFAULT_HISTORY)
    }
}

impl<E: Clone + Send + 'static> Recorder<E> {
    /// A recorder keeping the latest `capacity` events (at least one).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    ring: VecDeque::new(),
                    next_seq: 0,
                    closed: false,
                }),
                notify: Notify::new(),
                capacity: capacity.max(1),
                started: switchy_time::Instant::now(),
            }),
        }
    }

    /// Record `event`, dropping the oldest past the capacity. Does nothing
    /// once closed.
    pub fn record(&self, event: E) {
        {
            let mut state = self.shared.state();
            if state.closed {
                return;
            }
            let observed = Observed {
                seq: state.next_seq,
                at: switchy_time::now(),
                uptime: self.shared.started.elapsed(),
                event,
            };
            state.next_seq += 1;
            state.ring.push_back(observed);
            while state.ring.len() > self.shared.capacity {
                state.ring.pop_front();
            }
            drop(state);
        }
        self.shared.notify.notify_waiters();
    }

    /// Stop recording: readers get what is left, then `None`.
    pub fn close(&self) {
        self.shared.state().closed = true;
        self.shared.notify.notify_waiters();
    }

    /// The reading side.
    #[must_use]
    pub fn observer(&self) -> Observer<E> {
        Observer {
            shared: Arc::clone(&self.shared),
        }
    }
}

/// The reading side of an observer: its history and its live events.
/// Clones share it.
pub struct Observer<E> {
    shared: Arc<Shared<E>>,
}

impl<E> Clone for Observer<E> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<E> std::fmt::Debug for Observer<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Observer")
            .field("capacity", &self.shared.capacity)
            .finish_non_exhaustive()
    }
}

impl<E: Clone + Send + 'static> Observer<E> {
    /// The events it still holds, oldest first.
    #[must_use]
    pub fn history(&self) -> Vec<Observed<E>> {
        self.shared.state().ring.iter().cloned().collect()
    }

    /// Events from now on.
    #[must_use]
    pub fn subscribe(&self) -> Events<E> {
        let next = self.shared.state().next_seq;
        Events {
            shared: Arc::clone(&self.shared),
            next,
        }
    }

    /// Every event it still holds, then events from now on.
    #[must_use]
    pub fn replay(&self) -> Events<E> {
        let state = self.shared.state();
        let next = state.ring.front().map_or(state.next_seq, |first| first.seq);
        drop(state);
        Events {
            shared: Arc::clone(&self.shared),
            next,
        }
    }

    /// Whether recording stopped (the observed thing is gone).
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.state().closed
    }
}

/// A reader's position in an observer's events.
pub struct Events<E> {
    shared: Arc<Shared<E>>,
    next: u64,
}

impl<E> std::fmt::Debug for Events<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Events")
            .field("next", &self.next)
            .finish_non_exhaustive()
    }
}

impl<E: Clone + Send + 'static> Events<E> {
    /// The next event; `None` once recording stopped and every event was
    /// read.
    ///
    /// # Errors
    ///
    /// * [`Missed`] when events were dropped before this reader got to
    ///   them; the next call continues with the oldest still held
    pub async fn next(&mut self) -> Option<Result<Observed<E>, Missed>> {
        let shared = Arc::clone(&self.shared);
        loop {
            let notified = shared.notify.notified();
            if let Some(result) = self.try_next() {
                return Some(result);
            }
            if shared.state().closed {
                return None;
            }
            notified.await;
        }
    }

    /// The next event if one is waiting, without waiting.
    ///
    /// # Errors
    ///
    /// * [`Missed`], as for [`Events::next`]
    pub fn try_next(&mut self) -> Option<Result<Observed<E>, Missed>> {
        let state = self.shared.state();
        let first = state.ring.front().map_or(state.next_seq, |first| first.seq);
        if self.next < first {
            let count = first - self.next;
            self.next = first;
            return Some(Err(Missed { count }));
        }
        let index = usize::try_from(self.next - first).ok()?;
        let observed = state.ring.get(index)?.clone();
        drop(state);
        self.next = observed.seq + 1;
        Some(Ok(observed))
    }
}

/// Something that happened to an endpoint.
///
/// Dials and incoming connections carry an `attempt` number (unique within
/// the endpoint) tying their events together, and the connection's
/// [`Connection::stable_id`](crate::Connection::stable_id) once there is one.
/// A dial's events also carry the `tag` its caller gave it
/// ([`DialOptions::tag`](crate::DialOptions::tag)), so the caller's own
/// records of the dial join the endpoint's exactly. With the `serde`
/// feature, a `tag` that is `None` is left out, and one missing reads as
/// `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "event", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum EndpointEvent {
    /// It bound its sockets.
    Bound {
        /// The local addresses.
        addrs: Vec<SocketAddr>,
    },
    /// Its address (as peers should be told it) changed.
    AddrChanged {
        /// The new address.
        addr: PeerAddr,
    },
    /// It connected to a relay.
    RelayConnected {
        /// The relay's URL.
        url: String,
        /// The latency measured to it, when known.
        latency: Option<Duration>,
    },
    /// Its connection to a relay ended.
    RelayDisconnected {
        /// The relay's URL.
        url: String,
        /// Why, when known.
        reason: Option<String>,
    },
    /// A relay refused it (an access policy, a quota).
    RelayRefused {
        /// The relay's URL.
        url: String,
        /// What the relay said.
        reason: String,
    },
    /// Peers are now told to reach it through another relay (or none).
    HomeRelayChanged {
        /// The previous home relay.
        from: Option<String>,
        /// The new one.
        to: Option<String>,
    },
    /// It started using more relays than it was configured with (a fallback).
    RelaysAdded {
        /// Their URLs.
        urls: Vec<String>,
        /// Why.
        reason: String,
    },
    /// It stopped using relays.
    RelaysRemoved {
        /// Their URLs.
        urls: Vec<String>,
        /// Why.
        reason: String,
    },
    /// A dial started.
    DialStarted {
        /// The dial's number.
        attempt: u64,
        /// The caller's tag for the dial ([`DialOptions::tag`](crate::DialOptions::tag)).
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        tag: Option<u64>,
        /// The peer.
        peer: PeerId,
        /// The protocol.
        protocol: Vec<u8>,
        /// The hints it was given.
        hints: Vec<AddrHint>,
    },
    /// A dial connected.
    DialSucceeded {
        /// The dial's number.
        attempt: u64,
        /// The caller's tag for the dial ([`DialOptions::tag`](crate::DialOptions::tag)).
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        tag: Option<u64>,
        /// The connection's stable id.
        connection: u64,
        /// The route it connected over.
        route: Option<RouteInfo>,
        /// How long the dial took.
        elapsed: Duration,
    },
    /// A dial failed.
    DialFailed {
        /// The dial's number.
        attempt: u64,
        /// The caller's tag for the dial ([`DialOptions::tag`](crate::DialOptions::tag)).
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        tag: Option<u64>,
        /// Why.
        error: ConnectError,
        /// How long it took to fail.
        elapsed: Duration,
    },
    /// A peer started connecting.
    IncomingStarted {
        /// The incoming connection's number.
        attempt: u64,
        /// Where it came from.
        from: IncomingAddr,
    },
    /// An incoming connection was established.
    IncomingAccepted {
        /// The incoming connection's number.
        attempt: u64,
        /// The connection's stable id.
        connection: u64,
        /// The peer, as the handshake proved it.
        peer: PeerId,
        /// The protocol agreed on.
        protocol: Vec<u8>,
        /// How long the handshake took.
        elapsed: Duration,
    },
    /// An incoming connection was refused before its handshake (by the
    /// application, or an admission limit).
    IncomingRefused {
        /// The incoming connection's number.
        attempt: u64,
        /// Why.
        reason: String,
    },
    /// An incoming connection's handshake failed.
    IncomingFailed {
        /// The incoming connection's number.
        attempt: u64,
        /// Why.
        error: ConnectError,
        /// How long it took to fail.
        elapsed: Duration,
    },
    /// Something backend-specific (a NAT report, a port mapping).
    Note {
        /// What happened, for people.
        message: String,
        /// Its particulars.
        details: Details,
    },
    /// It closed.
    Closed,
}

/// Something that happened to a connection: how it reaches its peer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "event", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum ConnectionEvent {
    /// A path to the peer opened (or was first heard from).
    PathOpened {
        /// The path.
        path: RouteInfo,
    },
    /// A path to the peer closed (or went silent).
    PathClosed {
        /// The path, as last measured.
        path: RouteInfo,
        /// Why, when known.
        reason: Option<String>,
    },
    /// The connection now sends on another path. From relayed to direct is
    /// a successful hole punch.
    PathSelected {
        /// The path it sent on before.
        from: Option<RouteInfo>,
        /// The path it sends on now.
        to: RouteInfo,
        /// How long after the connection was established.
        after: Duration,
    },
    /// Something backend-specific (a path's MTU grew, a migration).
    Note {
        /// What happened, for people.
        message: String,
        /// Its particulars.
        details: Details,
    },
    /// It closed.
    Closed {
        /// Why.
        reason: CloseReason,
    },
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn seqs(events: &mut Events<u32>) -> Vec<Result<u32, Missed>> {
        std::iter::from_fn(|| events.try_next())
            .map(|next| next.map(|observed| observed.event))
            .collect()
    }

    #[test_log::test]
    fn history_keeps_the_latest_and_readers_learn_what_they_missed() {
        let recorder = Recorder::new(3);
        let observer = recorder.observer();
        let mut live = observer.subscribe();
        for event in 0..5 {
            recorder.record(event);
        }
        assert_eq!(
            observer
                .history()
                .iter()
                .map(|observed| (observed.seq, observed.event))
                .collect::<Vec<_>>(),
            vec![(2, 2), (3, 3), (4, 4)]
        );
        assert_eq!(
            seqs(&mut live),
            vec![Err(Missed { count: 2 }), Ok(2), Ok(3), Ok(4)]
        );
        let mut late = observer.subscribe();
        recorder.record(5);
        assert_eq!(seqs(&mut late), vec![Ok(5)]);
        assert_eq!(seqs(&mut observer.replay()), vec![Ok(3), Ok(4), Ok(5)]);
    }

    #[cfg(feature = "serde")]
    #[test_log::test]
    fn a_dial_tag_round_trips_and_may_be_left_out() {
        let failed = |tag| EndpointEvent::DialFailed {
            attempt: 3,
            tag,
            error: ConnectError::dial("no route"),
            elapsed: Duration::from_millis(5),
        };
        let tagged = failed(Some(42));
        let json = serde_json::to_string(&tagged).unwrap();
        assert!(json.contains(r#""tag":42"#), "{json}");
        assert_eq!(
            serde_json::from_str::<EndpointEvent>(&json).unwrap(),
            tagged
        );

        let untagged = failed(None);
        let json = serde_json::to_string(&untagged).unwrap();
        assert!(!json.contains(r#""tag""#), "{json}");
        assert_eq!(
            serde_json::from_str::<EndpointEvent>(&json).unwrap(),
            untagged
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn readers_wait_for_events_and_end_when_closed() {
        let recorder = Recorder::new(8);
        let mut events = recorder.observer().subscribe();
        let reader = switchy_async::task::spawn(async move {
            let mut got = Vec::new();
            while let Some(next) = events.next().await {
                got.push(next.map(|observed| observed.event));
            }
            got
        });
        switchy_async::task::yield_now().await;
        recorder.record(1);
        recorder.record(2);
        recorder.close();
        recorder.record(3);
        assert_eq!(reader.await.unwrap(), vec![Ok(1), Ok(2)]);
    }
}
