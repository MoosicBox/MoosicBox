//! A relay on a simulated node: it forwards packets between the endpoints
//! registered with it, optionally at a limited rate.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use switchy_network::Instant;

use super::wire::Message;

/// The longest a rate-limited relay queues a packet; past it, it drops
/// packets as a full router queue does.
const MAX_QUEUE_DELAY: Duration = Duration::from_millis(500);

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
}

/// A relay running on a simulated node (see [`SimRelay::spawn`] and
/// [`SimRelay::run`]).
pub struct SimRelay {
    node: String,
    stats: Arc<Mutex<RelayStats>>,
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
    /// Bind a relay to `node` and run it in a task until its node goes down
    /// or the returned handle is dropped. With `rate_limit`, it forwards at
    /// most that many bytes per second, queueing up to half a second's worth
    /// and dropping the rest.
    ///
    /// # Errors
    ///
    /// * [`switchy_network::Error::NodeDown`] if `node` is down
    pub fn spawn(
        node: impl Into<String>,
        rate_limit: Option<u64>,
    ) -> Result<Self, switchy_network::Error> {
        let node = node.into();
        let socket = switchy_network::Endpoint::bind(node.clone())?;
        let stats = Arc::new(Mutex::new(RelayStats::default()));
        let task = switchy_async::task::spawn(serve(socket, rate_limit, Arc::clone(&stats)));
        Ok(Self { node, stats, task })
    }

    /// Run a relay on `node` in place, until its node goes down.
    ///
    /// # Errors
    ///
    /// * [`switchy_network::Error::NodeDown`] if `node` is (or goes) down
    /// * [`switchy_network::Error::Closed`] if another socket binds `node`
    pub async fn run(
        node: impl Into<String>,
        rate_limit: Option<u64>,
    ) -> Result<(), switchy_network::Error> {
        let socket = switchy_network::Endpoint::bind(node.into())?;
        serve(socket, rate_limit, Arc::default()).await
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
        *self.stats.lock().unwrap_or_else(PoisonError::into_inner)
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

fn add_forwarded(stats: &Mutex<RelayStats>, size: u64) {
    let mut stats = stats.lock().unwrap_or_else(PoisonError::into_inner);
    stats.forwarded += 1;
    stats.forwarded_bytes += size;
}

struct Queued {
    to: String,
    bytes: Vec<u8>,
}

async fn serve(
    socket: switchy_network::Endpoint,
    rate_limit: Option<u64>,
    stats: Arc<Mutex<RelayStats>>,
) -> Result<(), switchy_network::Error> {
    let mut peers: BTreeMap<[u8; 32], String> = BTreeMap::new();
    let mut queue: BTreeMap<(Instant, u64), Queued> = BTreeMap::new();
    let mut next_seq = 0_u64;
    let mut next_free = Instant::now();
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
                peers.insert(peer, datagram.from.clone());
                socket.send(&datagram.from, Message::RelayRegistered.encode())?;
            }
            Message::RelayForward { from, to, payload } => {
                peers.insert(from, datagram.from.clone());
                let count = |f: fn(&mut RelayStats)| {
                    f(&mut stats.lock().unwrap_or_else(PoisonError::into_inner));
                };
                let Some(node) = peers.get(&to) else {
                    count(|x| x.dropped_unknown += 1);
                    continue;
                };
                let bytes = Message::RelayDeliver { from, payload }.encode();
                let size = bytes.len() as u64;
                let now = Instant::now();
                match rate_limit {
                    None => {
                        add_forwarded(&stats, size);
                        let _ = socket.send(node, bytes);
                    }
                    Some(rate) => {
                        let depart = next_free.max(now);
                        if depart.saturating_duration_since(now) > MAX_QUEUE_DELAY {
                            count(|x| x.dropped_rate += 1);
                            continue;
                        }
                        add_forwarded(&stats, size);
                        let nanos = size.saturating_mul(1_000_000_000) / rate.max(1);
                        next_free = depart + Duration::from_nanos(nanos);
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
            Message::RelayRegistered | Message::RelayDeliver { .. } | Message::Peer(_) => {}
        }
    }
}
