//! One live link per peer: dialed once, shared, redialed once it closes.
//!
//! A [`LinkPool`] keeps a link for each key the application chooses (a
//! peer, a peer and a protocol, a saved route), over one [`Connector`]:
//!
//! * [`LinkPool::link`] hands out the key's live link, or dials one. Callers
//!   asking for the same key while it is being dialed share that one dial,
//!   and all get its link or its error.
//! * A link that closed is dropped when next looked up, and the key dialed
//!   again; [`LinkPool::forget`] drops one the application found broken.
//! * A peer that refuses the protocol (one without links, or that serves
//!   them no more) ends the dial at once, on the first route that hears so,
//!   as [`PoolError::Unsupported`]. With [`LinkPool::with_unsupported_memory`]
//!   the pool remembers that for a while and answers so without dialing, so
//!   the application goes another way at once.
//! * A [`Fallback`] ([`LinkPool::with_fallback`]) hears of every refusal
//!   as it happens: the protocol refused, or the peer closing the dial with
//!   an application code ([`Refusal`], an
//!   [`Admission`](crate::admission::Admission)'s, say), so the application
//!   can choose an alternative for that key.
//!
//! ```no_run
//! # async fn run(connector: switchy_connect::Connector, addr: switchy_p2p::PeerAddr) {
//! use std::time::Duration;
//! use switchy_connect::pool::{Dial, LinkPool, PoolError};
//!
//! let pool = LinkPool::new(connector)
//!     .with_unsupported_memory(Duration::from_secs(300));
//! let dial = Dial::new(addr.clone(), b"example/1").with_timeout(Duration::from_secs(10));
//! match pool.link(addr.id, dial).await {
//!     Ok(link) => { /* open streams on it */ }
//!     Err(PoolError::Unsupported(_)) => { /* reach the peer another way */ }
//!     Err(error) => eprintln!("{error}"),
//! }
//! # }
//! ```

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;
use switchy_thread::sync::{Arc, Mutex, MutexGuard, PoisonError};

use switchy_async::sync::watch;
use switchy_async::task::spawn;
use switchy_async::time::{Instant, timeout};
use switchy_p2p::{ConnectError, PeerAddr, TransportLimits};

use crate::admission::Refusal;
use crate::observe::ConnectorEvent;
use crate::{Connector, Link};

/// What [`LinkPool::link`] dials when the key has no live link.
#[derive(Clone, Debug)]
pub struct Dial {
    /// Where the peer is.
    pub addr: PeerAddr,
    /// The link protocol.
    pub protocol: Vec<u8>,
    /// The limits its channels are dialed with.
    pub limits: TransportLimits,
    /// How long the dial may take; `None`: as long as the connector's own
    /// handshakes take to give up.
    pub timeout: Option<Duration>,
}

impl Dial {
    /// A dial to `addr` for `protocol`, with the backends' own limits and
    /// no timeout of its own.
    #[must_use]
    pub fn new(addr: PeerAddr, protocol: impl Into<Vec<u8>>) -> Self {
        Self {
            addr,
            protocol: protocol.into(),
            limits: TransportLimits::default(),
            timeout: None,
        }
    }

    /// Its channels dialed with `limits`.
    #[must_use]
    pub const fn with_limits(mut self, limits: TransportLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Given up after `timeout`. Callers that join a dial already under way
    /// share its timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

/// Why [`LinkPool::link`] has no link.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PoolError {
    /// The peer does not take the protocol: it refused it during this dial
    /// (with the dial's error), or did recently and the pool remembers
    /// ([`LinkPool::with_unsupported_memory`], with `None`).
    Unsupported(Option<ConnectError>),
    /// The dial did not finish within its [`Dial::timeout`].
    TimedOut(Duration),
    /// The dial failed; [`PoolError::refusal`] says whether the peer refused
    /// it with an application code.
    Connect(ConnectError),
    /// The pool is closed.
    Closed,
}

impl PoolError {
    /// The connector's error, when the dial got one.
    #[must_use]
    pub const fn connect_error(&self) -> Option<&ConnectError> {
        match self {
            Self::Unsupported(Some(error)) | Self::Connect(error) => Some(error),
            _ => None,
        }
    }

    /// The application code and reason the peer refused the dial with, if
    /// it did.
    #[must_use]
    pub fn refusal(&self) -> Option<Refusal> {
        match self {
            Self::Connect(error) => Refusal::of(error),
            _ => None,
        }
    }

    /// Whether the peer does not take the protocol.
    #[must_use]
    pub const fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported(_))
    }
}

impl fmt::Display for PoolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(Some(error)) => {
                write!(formatter, "the peer does not take the protocol: {error}")
            }
            Self::Unsupported(None) => {
                formatter.write_str("the peer does not take the protocol (recently refused)")
            }
            Self::TimedOut(after) => write!(formatter, "the peer did not answer within {after:?}"),
            Self::Connect(error) => error.fmt(formatter),
            Self::Closed => formatter.write_str("the link pool is closed"),
        }
    }
}

impl std::error::Error for PoolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.connect_error()
            .map(|error| error as &(dyn std::error::Error + 'static))
    }
}

/// How a peer refused a dial, as a [`Fallback`] hears it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DialRefusal {
    /// The peer does not take the protocol.
    Unsupported,
    /// The peer closed the dial with an application code.
    Refused(Refusal),
}

/// Hears, per key, that a peer refused a dial, so the application can
/// choose an alternative for it (another protocol, another way to the
/// peer).
///
/// Any `Fn(&K, &DialRefusal)` is one.
pub trait Fallback<K>: Send + Sync + 'static {
    /// The peer of `key` refused a dial, as `refusal` says.
    fn refused(&self, key: &K, refusal: &DialRefusal);
}

impl<K, F> Fallback<K> for F
where
    F: Fn(&K, &DialRefusal) + Send + Sync + 'static,
{
    fn refused(&self, key: &K, refusal: &DialRefusal) {
        self(key, refusal);
    }
}

type Outcome = Option<Result<Link, PoolError>>;
type OnLink<K> = dyn Fn(&K, &Link) + Send + Sync;

enum Slot {
    Live(Link),
    Dialing {
        dial: u64,
        outcome: watch::Receiver<Outcome>,
    },
}

struct Table<K> {
    /// In key order, so that dropping the pool closes its links in the same order every time.
    entries: BTreeMap<K, Slot>,
    /// Keys whose peer refused the protocol, each until it is dialed again.
    unsupported: BTreeMap<K, Instant>,
    next_dial: u64,
    /// The code and reason the pool closed with, once it has.
    closed: Option<(u64, Vec<u8>)>,
}

struct Shared<K> {
    connector: Connector,
    slots: Mutex<Table<K>>,
}

/// What the application configured, which every dial carries.
struct Hooks<K> {
    memory: Option<Duration>,
    fallback: Option<Arc<dyn Fallback<K>>>,
    on_link: Option<Arc<OnLink<K>>>,
}

impl<K> Clone for Hooks<K> {
    fn clone(&self) -> Self {
        Self {
            memory: self.memory,
            fallback: self.fallback.clone(),
            on_link: self.on_link.clone(),
        }
    }
}

impl<K> Shared<K> {
    fn slots(&self) -> MutexGuard<'_, Table<K>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One live link per key over a [`Connector`] (see the
/// [module documentation](self)).
pub struct LinkPool<K> {
    shared: Arc<Shared<K>>,
    hooks: Hooks<K>,
}

impl<K> fmt::Debug for LinkPool<K> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkPool")
            .field("connector", &self.shared.connector)
            .finish_non_exhaustive()
    }
}

impl<K> LinkPool<K>
where
    K: Ord + Clone + Send + Sync + 'static,
{
    /// A pool of links from `connector`.
    #[must_use]
    pub fn new(connector: Connector) -> Self {
        Self {
            shared: Arc::new(Shared {
                connector,
                slots: Mutex::new(Table {
                    entries: BTreeMap::new(),
                    unsupported: BTreeMap::new(),
                    next_dial: 0,
                    closed: None,
                }),
            }),
            hooks: Hooks {
                memory: None,
                fallback: None,
                on_link: None,
            },
        }
    }

    /// Remember for `memory` that a key's peer refused the protocol: until
    /// then, [`Self::link`] answers `PoolError::Unsupported(None)` for it
    /// without dialing. A refusal is not authenticated on every transport
    /// (QUIC's is not), so keep this short enough that a forged one costs
    /// little.
    #[must_use]
    pub const fn with_unsupported_memory(mut self, memory: Duration) -> Self {
        self.hooks.memory = Some(memory);
        self
    }

    /// Tell `fallback` of every refusal ([`Fallback`]).
    #[must_use]
    pub fn with_fallback(mut self, fallback: impl Fallback<K>) -> Self {
        self.hooks.fallback = Some(Arc::new(fallback));
        self
    }

    /// Call `on_link` with each link the pool dials, before any caller gets
    /// it (to watch its events, say).
    #[must_use]
    pub fn on_link(mut self, on_link: impl Fn(&K, &Link) + Send + Sync + 'static) -> Self {
        self.hooks.on_link = Some(Arc::new(on_link));
        self
    }

    /// The connector its links come from.
    #[must_use]
    pub fn connector(&self) -> &Connector {
        &self.shared.connector
    }

    /// `key`'s live link, dialing `dial` when it has none (or its link
    /// closed). Callers asking for `key` while it is being dialed share
    /// that dial (and its [`Dial::timeout`]).
    ///
    /// # Errors
    ///
    /// * [`PoolError::Unsupported`]: the peer does not take the protocol
    /// * [`PoolError::TimedOut`]: the dial took longer than its timeout
    /// * [`PoolError::Connect`]: no route reached the peer, or the peer
    ///   refused the dial ([`PoolError::refusal`])
    /// * [`PoolError::Closed`]: the pool is closed
    pub async fn link(&self, key: K, dial: Dial) -> Result<Link, PoolError> {
        let mut outcome = {
            let mut slots = self.shared.slots();
            if slots.closed.is_some() {
                return Err(PoolError::Closed);
            }
            let now = Instant::now();
            slots.unsupported.retain(|_, until| now < *until);
            if slots.unsupported.contains_key(&key) {
                return Err(PoolError::Unsupported(None));
            }
            match slots.entries.get(&key) {
                Some(Slot::Live(link)) if link.close_reason().is_none() => {
                    return Ok(link.clone());
                }
                Some(Slot::Dialing { outcome, .. }) => outcome.clone(),
                _ => {
                    let number = slots.next_dial;
                    slots.next_dial += 1;
                    let (sender, outcome) = watch::channel(None);
                    slots.entries.insert(
                        key.clone(),
                        Slot::Dialing {
                            dial: number,
                            outcome: outcome.clone(),
                        },
                    );
                    drop(slots);
                    drop(spawn(run_dial(
                        Arc::clone(&self.shared),
                        self.hooks.clone(),
                        key,
                        number,
                        dial,
                        sender,
                    )));
                    outcome
                }
            }
        };
        // A dial dropped unfinished (its runtime is going away) reads as
        // the pool closing.
        outcome
            .wait_for(Option::is_some)
            .await
            .map_or(Err(PoolError::Closed), |done| {
                done.clone().unwrap_or(Err(PoolError::Closed))
            })
    }

    /// `key`'s link, if one is up (a closed one is dropped).
    #[must_use]
    pub fn existing(&self, key: &K) -> Option<Link> {
        let mut slots = self.shared.slots();
        match slots.entries.get(key) {
            Some(Slot::Live(link)) if link.close_reason().is_none() => Some(link.clone()),
            Some(Slot::Live(_)) => {
                slots.entries.remove(key);
                None
            }
            _ => None,
        }
    }

    /// Drop `key`'s link when it is `link` (and not a newer one), so the
    /// next [`Self::link`] dials again. The link itself is left as it is.
    pub fn forget(&self, key: &K, link: &Link) {
        let mut slots = self.shared.slots();
        if matches!(
            slots.entries.get(key),
            Some(Slot::Live(cached)) if cached.stable_id() == link.stable_id()
        ) {
            slots.entries.remove(key);
        }
    }

    /// Whether the pool remembers that `key`'s peer refused the protocol
    /// ([`Self::with_unsupported_memory`]).
    #[must_use]
    pub fn is_unsupported(&self, key: &K) -> bool {
        let mut slots = self.shared.slots();
        let now = Instant::now();
        slots.unsupported.retain(|_, until| now < *until);
        slots.unsupported.contains_key(key)
    }

    /// How many of its links are up (closed ones are dropped).
    #[must_use]
    pub fn live_links(&self) -> usize {
        let mut slots = self.shared.slots();
        slots
            .entries
            .retain(|_, slot| !matches!(slot, Slot::Live(link) if link.close_reason().is_some()));
        slots
            .entries
            .values()
            .filter(|slot| matches!(slot, Slot::Live(_)))
            .count()
    }

    /// Close every link with `code` and `reason` (and any a dial under way
    /// still brings), then the connector.
    pub async fn close(&self, code: u64, reason: &[u8]) {
        let links: Vec<Link> = {
            let mut slots = self.shared.slots();
            slots.closed = Some((code, reason.to_vec()));
            slots.unsupported.clear();
            std::mem::take(&mut slots.entries)
                .into_values()
                .filter_map(|slot| match slot {
                    Slot::Live(link) => Some(link),
                    Slot::Dialing { .. } => None,
                })
                .collect()
        };
        for link in links {
            link.close(code, reason);
        }
        self.shared.connector.close().await;
    }
}

/// Dial `key`, then settle its slot and tell every caller waiting on it.
async fn run_dial<K>(
    shared: Arc<Shared<K>>,
    hooks: Hooks<K>,
    key: K,
    number: u64,
    dial: Dial,
    sender: watch::Sender<Outcome>,
) where
    K: Ord + Clone + Send + Sync + 'static,
{
    let connect =
        connect_unless_refused(&shared.connector, &dial.addr, &dial.protocol, &dial.limits);
    let result = match dial.timeout {
        Some(limit) => timeout(limit, connect)
            .await
            .unwrap_or(Err(Failure::TimedOut(limit))),
        None => connect.await,
    }
    .map_err(|failure| match failure {
        Failure::TimedOut(limit) => PoolError::TimedOut(limit),
        Failure::Connect(error) if error.is_no_application_protocol() => {
            PoolError::Unsupported(Some(error))
        }
        Failure::Connect(error) => PoolError::Connect(error),
    });
    let result = {
        let mut slots = shared.slots();
        let ours = matches!(
            slots.entries.get(&key),
            Some(Slot::Dialing { dial, .. }) if *dial == number
        );
        match (&result, slots.closed.clone()) {
            (Ok(link), Some((code, reason))) => {
                // The pool closed meanwhile: so does its last link.
                link.close(code, &reason);
                Err(PoolError::Closed)
            }
            (Ok(link), None) => {
                if ours {
                    slots.entries.insert(key.clone(), Slot::Live(link.clone()));
                }
                result
            }
            (Err(error), _) => {
                if ours {
                    slots.entries.remove(&key);
                }
                if let (PoolError::Unsupported(_), Some(memory)) = (error, hooks.memory) {
                    slots
                        .unsupported
                        .insert(key.clone(), Instant::now() + memory);
                }
                result
            }
        }
    };
    match &result {
        Ok(link) => {
            if let Some(on_link) = &hooks.on_link {
                on_link(&key, link);
            }
        }
        Err(error) => {
            let refusal = match error {
                PoolError::Unsupported(_) => Some(DialRefusal::Unsupported),
                other => other.refusal().map(DialRefusal::Refused),
            };
            if let (Some(fallback), Some(refusal)) = (&hooks.fallback, refusal) {
                fallback.refused(&key, &refusal);
            }
        }
    }
    sender.send_replace(Some(result));
}

enum Failure {
    TimedOut(Duration),
    Connect(ConnectError),
}

/// Connect a link to `addr`, ending the attempt as soon as any route's dial
/// is refused for the protocol.
///
/// [`Connector::connect_with`] waits for every route's dial before it
/// returns its best error, and a route the peer is not on only ends when
/// its handshake gives up. A refusal of the protocol is the peer's answer
/// for every route, so it ends the attempt at once with that refusal.
async fn connect_unless_refused(
    connector: &Connector,
    addr: &PeerAddr,
    protocol: &[u8],
    limits: &TransportLimits,
) -> Result<Link, Failure> {
    // Subscribed before the connect starts, so its first event is seen.
    let mut events = connector.observer().subscribe();
    let peer = addr.id;
    let refused = async move {
        let mut attempt = None;
        loop {
            let Some(next) = events.next().await else {
                // The connector closed; the connect ends on its own.
                return std::future::pending().await;
            };
            // Missed events only delay the answer to the connect's own.
            let Ok(observed) = next else { continue };
            match observed.event {
                ConnectorEvent::ConnectStarted {
                    attempt: number,
                    link: None,
                    addr: started,
                    ..
                } if started.id == peer => attempt = Some(number),
                ConnectorEvent::DialFailed {
                    attempt: number,
                    error,
                    ..
                } if Some(number) == attempt && error.is_no_application_protocol() => {
                    return error;
                }
                _ => {}
            }
        }
    };
    switchy_async::select! {
        link = connector.connect_with(addr, protocol, limits) => link.map_err(Failure::Connect),
        error = refused => Err(Failure::Connect(error)),
    }
}
