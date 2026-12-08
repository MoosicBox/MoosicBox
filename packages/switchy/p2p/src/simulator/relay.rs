//! A relay on a simulated node: it forwards packets between the endpoints
//! registered with it, optionally at a limited rate, and refuses endpoints
//! its [`RelayAccess`] does not admit.
//!
//! # Rate limiting
//!
//! A rate-limited relay limits each endpoint's sending on its own, as a real
//! relay limits each client connection (iroh's relay limits the bytes it
//! reads from each client): one endpoint flooding the relay slows only its
//! own packets, never its peer's acknowledgements coming the other way.
//! Each sender has a bounded queue in front of its limit: a packet waits
//! until the sender's earlier packets have gone out at the limited rate, and
//! is dropped (as a full router queue drops it) when it would wait longer
//! than [`MAX_QUEUE_DELAY`]. So a sender that outruns the limit sees what it
//! would behind a real throttled relay: its round-trip time rises by up to
//! the queue's delay, losses tell its congestion control to back off, and
//! what gets through is a steady stream at the limited rate.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use switchy_network::Instant;

use super::wire::Message;
use crate::identity::PeerId;
use crate::observe::{Detail, Details};

/// The longest a rate-limited relay queues a sender's packet; past it, it
/// drops the sender's packets as a full router queue does.
pub const MAX_QUEUE_DELAY: Duration = Duration::from_millis(500);

/// What a relay has done.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelayStats {
    /// Packets forwarded.
    pub forwarded: u64,
    /// Bytes forwarded.
    pub forwarded_bytes: u64,
    /// Packets dropped because the rate limit's queue was full.
    pub dropped_rate: u64,
    /// Packets dropped because their receiver is not registered.
    pub dropped_unknown: u64,
    /// Packets dropped because their sender or receiver is refused.
    pub dropped_refused: u64,
    /// Registrations refused.
    pub refused: u64,
    /// Endpoints registered now.
    pub registered: u64,
}

/// Which endpoints a relay serves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RelayAccess {
    /// Every endpoint.
    #[default]
    Open,
    /// Only these peers; others are refused, told `reason`.
    Only {
        /// The peers it serves.
        peers: BTreeSet<PeerId>,
        /// What refused peers are told.
        reason: String,
    },
    /// No endpoint: every one is refused, told `reason`.
    Nobody {
        /// What refused peers are told.
        reason: String,
    },
}

impl RelayAccess {
    /// Why `peer` is refused, if it is.
    fn refusal(&self, peer: &[u8; 32]) -> Option<&str> {
        match self {
            Self::Open => None,
            Self::Only { peers, reason } => {
                (!peers.iter().any(|x| x.as_bytes() == peer)).then_some(reason.as_str())
            }
            Self::Nobody { reason } => Some(reason),
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Open => String::from("open"),
            Self::Only { peers, .. } => format!("{} peers only", peers.len()),
            Self::Nobody { .. } => String::from("nobody"),
        }
    }
}

/// How to run a [`SimRelay`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimRelayConfig {
    /// The most bytes per second it forwards from each endpoint (queueing
    /// up to [`MAX_QUEUE_DELAY`]'s worth per endpoint and dropping the
    /// rest); `None` for no limit.
    pub rate_limit: Option<u64>,
    /// Which endpoints it serves.
    pub access: RelayAccess,
}

impl SimRelayConfig {
    /// An open relay without a rate limit.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// This configuration forwarding at most `rate` bytes per second.
    #[must_use]
    pub const fn with_rate_limit(mut self, rate: u64) -> Self {
        self.rate_limit = Some(rate);
        self
    }

    /// This configuration serving only what `access` admits.
    #[must_use]
    pub fn with_access(mut self, access: RelayAccess) -> Self {
        self.access = access;
        self
    }
}

struct RelayState {
    stats: RelayStats,
    access: RelayAccess,
}

#[derive(Clone)]
struct Handle {
    state: Arc<Mutex<RelayState>>,
}

impl Handle {
    fn new(access: RelayAccess) -> Self {
        Self {
            state: Arc::new(Mutex::new(RelayState {
                stats: RelayStats::default(),
                access,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, RelayState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A relay running on a simulated node (see [`SimRelay::spawn`] and
/// [`SimRelay::run`]).
pub struct SimRelay {
    node: String,
    rate_limit: Option<u64>,
    handle: Handle,
    task: switchy_async::task::JoinHandle<Result<(), switchy_network::Error>>,
}

impl std::fmt::Debug for SimRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimRelay")
            .field("node", &self.node)
            .finish_non_exhaustive()
    }
}

impl SimRelay {
    /// Bind an open relay to `node` and run it in a task until its node goes
    /// down or the returned handle is dropped. With `rate_limit`, it forwards
    /// at most that many bytes per second from each endpoint, queueing up
    /// to [`MAX_QUEUE_DELAY`]'s worth per endpoint and dropping the rest
    /// (see the module notes).
    ///
    /// # Errors
    ///
    /// * [`switchy_network::Error::NodeDown`] if `node` is down
    pub fn spawn(
        node: impl Into<String>,
        rate_limit: Option<u64>,
    ) -> Result<Self, switchy_network::Error> {
        Self::spawn_with(
            node,
            SimRelayConfig {
                rate_limit,
                access: RelayAccess::Open,
            },
        )
    }

    /// Bind a relay configured by `config` to `node` and run it in a task
    /// until its node goes down or the returned handle is dropped.
    ///
    /// # Errors
    ///
    /// * [`switchy_network::Error::NodeDown`] if `node` is down
    pub fn spawn_with(
        node: impl Into<String>,
        config: SimRelayConfig,
    ) -> Result<Self, switchy_network::Error> {
        let node = node.into();
        let socket = switchy_network::Endpoint::bind(node.clone())?;
        let handle = Handle::new(config.access);
        let task = switchy_async::task::spawn(serve(socket, config.rate_limit, handle.clone()));
        Ok(Self {
            node,
            rate_limit: config.rate_limit,
            handle,
            task,
        })
    }

    /// Run an open relay on `node` in place, until its node goes down.
    ///
    /// # Errors
    ///
    /// * [`switchy_network::Error::NodeDown`] if `node` is (or goes) down
    /// * [`switchy_network::Error::Closed`] if another socket binds `node`
    pub async fn run(
        node: impl Into<String>,
        rate_limit: Option<u64>,
    ) -> Result<(), switchy_network::Error> {
        Self::run_with(
            node,
            SimRelayConfig {
                rate_limit,
                access: RelayAccess::Open,
            },
        )
        .await
    }

    /// Run a relay configured by `config` on `node` in place, until its node
    /// goes down.
    ///
    /// # Errors
    ///
    /// * [`switchy_network::Error::NodeDown`] if `node` is (or goes) down
    /// * [`switchy_network::Error::Closed`] if another socket binds `node`
    pub async fn run_with(
        node: impl Into<String>,
        config: SimRelayConfig,
    ) -> Result<(), switchy_network::Error> {
        let socket = switchy_network::Endpoint::bind(node.into())?;
        serve(socket, config.rate_limit, Handle::new(config.access)).await
    }

    /// Its node.
    #[must_use]
    pub fn node(&self) -> &str {
        &self.node
    }

    /// Its URL, as endpoints name it in addresses.
    #[must_use]
    pub fn url(&self) -> String {
        super::relay_url(&self.node)
    }

    /// What it has done so far.
    #[must_use]
    pub fn stats(&self) -> RelayStats {
        self.handle.lock().stats
    }

    /// Serve only what `access` admits from now on: registered endpoints it
    /// no longer admits are refused at their next registration or packet.
    pub fn set_access(&self, access: RelayAccess) {
        self.handle.lock().access = access;
    }

    /// What it has done and how it is configured, by name:
    ///
    /// * `node`, `url` (text), `access` (`open`, `N peers only` or `nobody`)
    /// * `rate_limit` (a rate, when it has one)
    /// * `registered` (endpoints registered now), `refused` (registrations
    ///   refused)
    /// * `forwarded`, `forwarded_bytes`
    /// * `dropped_rate`, `dropped_unknown`, `dropped_refused` (packets
    ///   dropped by the rate limit, for an unregistered receiver, for a
    ///   refused sender or receiver)
    /// * `finished` (its node went down)
    #[must_use]
    pub fn details(&self) -> Details {
        let state = self.handle.lock();
        let counts = state.stats;
        let access = state.access.describe();
        drop(state);
        let mut details = Details::new();
        details.insert("node".into(), self.node.as_str().into());
        details.insert("url".into(), self.url().into());
        details.insert("access".into(), access.into());
        if let Some(rate) = self.rate_limit {
            details.insert("rate_limit".into(), Detail::Rate(rate));
        }
        details.insert("registered".into(), counts.registered.into());
        details.insert("refused".into(), counts.refused.into());
        details.insert("forwarded".into(), counts.forwarded.into());
        details.insert(
            "forwarded_bytes".into(),
            Detail::Bytes(counts.forwarded_bytes),
        );
        details.insert("dropped_rate".into(), counts.dropped_rate.into());
        details.insert("dropped_unknown".into(), counts.dropped_unknown.into());
        details.insert("dropped_refused".into(), counts.dropped_refused.into());
        details.insert("finished".into(), self.is_finished().into());
        details
    }

    /// Whether it stopped (its node went down).
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for SimRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Queued {
    to: String,
    bytes: Vec<u8>,
}

#[allow(clippy::too_many_lines)] // one relay's whole receive loop
async fn serve(
    socket: switchy_network::Endpoint,
    rate_limit: Option<u64>,
    handle: Handle,
) -> Result<(), switchy_network::Error> {
    let mut peers: BTreeMap<[u8; 32], String> = BTreeMap::new();
    let mut queue: BTreeMap<(Instant, u64), Queued> = BTreeMap::new();
    let mut next_seq = 0_u64;
    // When each sender's limit next lets a packet out.
    let mut next_free: BTreeMap<[u8; 32], Instant> = BTreeMap::new();
    let refuse = |peers: &mut BTreeMap<[u8; 32], String>, peer: &[u8; 32], to: &str| {
        let mut state = handle.lock();
        let reason = state.access.refusal(peer).map(str::to_owned)?;
        if peers.remove(peer).is_some() {
            log::debug!(
                "relay {}: {} no longer admitted",
                socket.node(),
                hex::encode(&peer[..4])
            );
        }
        state.stats.registered = peers.len() as u64;
        drop(state);
        let _ = socket.send(
            to,
            Message::RelayRefused {
                reason: reason.clone(),
            }
            .encode(),
        );
        Some(reason)
    };
    loop {
        let now = Instant::now();
        while let Some(entry) = queue.first_entry() {
            if entry.key().0 > now {
                break;
            }
            let queued = entry.remove();
            let _ = socket.send(&queued.to, queued.bytes);
        }
        let datagram = match queue.first_key_value() {
            Some(((at, _), _)) => socket.recv_timeout(at.saturating_duration_since(now)).await,
            None => socket.recv().await,
        };
        let datagram = match datagram {
            Ok(datagram) => datagram,
            Err(switchy_network::Error::Timeout) => continue,
            Err(e) => {
                log::debug!("relay {} stops: {e}", socket.node());
                return Err(e);
            }
        };
        let Some(message) = Message::decode(&datagram.payload) else {
            continue;
        };
        match message {
            Message::RelayRegister { peer } => {
                if let Some(reason) = refuse(&mut peers, &peer, &datagram.from) {
                    log::trace!(
                        "relay {}: refused {} from {}: {reason}",
                        socket.node(),
                        hex::encode(&peer[..4]),
                        datagram.from
                    );
                    handle.lock().stats.refused += 1;
                    continue;
                }
                peers.insert(peer, datagram.from.clone());
                handle.lock().stats.registered = peers.len() as u64;
                socket.send(&datagram.from, Message::RelayRegistered.encode())?;
            }
            Message::RelayForward { from, to, payload } => {
                if refuse(&mut peers, &from, &datagram.from).is_some() {
                    handle.lock().stats.dropped_refused += 1;
                    continue;
                }
                peers.insert(from, datagram.from.clone());
                let mut state = handle.lock();
                state.stats.registered = peers.len() as u64;
                if state.access.refusal(&to).is_some() {
                    state.stats.dropped_refused += 1;
                    continue;
                }
                let Some(node) = peers.get(&to) else {
                    state.stats.dropped_unknown += 1;
                    continue;
                };
                let bytes = Message::RelayDeliver { from, payload }.encode();
                let size = bytes.len() as u64;
                let now = Instant::now();
                match rate_limit {
                    None => {
                        state.stats.forwarded += 1;
                        state.stats.forwarded_bytes += size;
                        drop(state);
                        let _ = socket.send(node, bytes);
                    }
                    Some(rate) => {
                        let free = next_free.entry(from).or_insert(now);
                        let depart = (*free).max(now);
                        if depart.saturating_duration_since(now) > MAX_QUEUE_DELAY {
                            state.stats.dropped_rate += 1;
                            continue;
                        }
                        state.stats.forwarded += 1;
                        state.stats.forwarded_bytes += size;
                        drop(state);
                        let nanos = size.saturating_mul(1_000_000_000) / rate.max(1);
                        *free = depart + Duration::from_nanos(nanos);
                        queue.insert(
                            (depart, next_seq),
                            Queued {
                                to: node.clone(),
                                bytes,
                            },
                        );
                        next_seq += 1;
                    }
                }
            }
            Message::RelayRegistered
            | Message::RelayDeliver { .. }
            | Message::Peer(_)
            | Message::RelayRefused { .. } => {}
        }
    }
}
