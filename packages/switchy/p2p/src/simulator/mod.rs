//! A peer-to-peer backend over [`switchy_network`], the deterministic
//! simulated network of switchy simulations.
//!
//! Each [`SimEndpoint`] is bound to a network node (named by a string) and
//! implements [`Endpoint`]. Since the network loses, duplicates, delays and
//! reorders datagrams as its link policies say, connections run a small
//! transport of their own (see the `conn` module): a three-way handshake that
//! proves both identities (each side signs the other's challenge), a
//! reliable, ordered packet sequence with cumulative and selective
//! acknowledgements, loss detection, retransmission timers and a congestion
//! window, per-stream receive windows and stream limits, an idle timeout,
//! and unreliable datagrams.
//!
//! # Addresses and routes
//!
//! An endpoint's address carries its node as an [`AddrHint::Other`] with
//! scheme `"sim"` and the node's name as value, and each of its relays as an
//! [`AddrHint::Relay`] with URL `sim://<relay node>`. A [`SimRelay`] runs on its
//! own node and forwards between the endpoints registered with it (an
//! endpoint registers with its configured relays, and implicitly with any
//! relay it sends through), optionally at a limited rate.
//!
//! A dial sends its hello on every route it knows (direct and through each
//! relay); the connection then uses the direct route whenever the peer
//! answers on it, and falls back to a relay when the direct route goes quiet
//! (a partition, say). Routes not in use are probed every
//! [`PROBE_INTERVAL`], so a connection that started
//! relayed upgrades to direct once the two nodes can reach each other, as
//! hole punching would. [`Connection::routes`] reports every route heard
//! from, with its counters.
//!
//! # Faults
//!
//! A crashed node ([`switchy_network::node_down`]) closes its endpoint and
//! its connections; its peers see their connections [`CloseReason::Reset`]
//! (the network says the peer's incarnation changed, as `switchy_tcp`'s
//! simulator does). A peer that just goes silent times out after the idle
//! timeout ([`CloseReason::TimedOut`]).
//!
//! # Running
//!
//! Everything runs on the simulated clock: in a simulation run (simvar), or
//! with [`simulate`], which runs a future on a fresh simulation context and
//! runtime whose clock moves a millisecond per step.

mod conn;
mod relay;
mod wire;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use async_trait::async_trait;
use switchy_async::io::{AsyncRead, AsyncWrite, ReadBuf};
use switchy_network::Instant;

pub use conn::{
    DEFAULT_IDLE_TIMEOUT, DEFAULT_MAX_STREAMS, DEFAULT_WINDOW, MAX_DATAGRAM, PATH_ALIVE,
    PROBE_INTERVAL,
};
pub use relay::{RelayStats, SimRelay};

use crate::addr::{AddrHint, IncomingAddr, PeerAddr};
use crate::endpoint::{
    Connection, Endpoint, EndpointConfig, EndpointStatus, Incoming, RecvStream, SendStream,
    Stopped, TransportLimits,
};
use crate::error::{
    CloseReason, ConnectError, DatagramError, NO_APPLICATION_PROTOCOL, StreamError,
};
use crate::identity::{PeerId, SecretKey, Signature};
use crate::route::{RelayStatus, RouteInfo};
use conn::{Conn, LocalSide, PathKey, Phase};
use wire::{Hello, HelloReply, Hints, Message, Packet, Params};

/// The [`AddrHint::Other`] scheme of a simulated node.
pub const SCHEME: &str = "sim";

/// How often an endpoint runs its timers.
const TICK: Duration = Duration::from_millis(1);
/// Incoming connections waiting for the application before more are refused.
const MAX_PENDING_INCOMING: usize = 256;
/// How long a closed connection with no handles still answers its peer.
const DRAIN_TIME: Duration = Duration::from_secs(3);
/// How often an endpoint registers with a relay it is not registered with.
const REGISTER_RETRY: Duration = Duration::from_millis(250);
/// How often an endpoint refreshes a relay registration.
const REGISTER_REFRESH: Duration = Duration::from_secs(2);
/// How long a registration lasts without the relay answering.
const REGISTER_EXPIRY: Duration = Duration::from_secs(6);

/// The URL of the relay on `node`: `sim://<node>`.
#[must_use]
pub fn relay_url(node: &str) -> String {
    format!("{SCHEME}://{node}")
}

/// The node of a relay URL made by [`relay_url`].
#[must_use]
pub fn relay_node(url: &str) -> Option<&str> {
    url.strip_prefix(SCHEME)?.strip_prefix("://")
}

/// The address hint of a simulated node.
#[must_use]
pub fn node_hint(node: &str) -> AddrHint {
    AddrHint::Other {
        scheme: SCHEME.to_owned(),
        value: node.to_owned(),
    }
}

/// How to bind a [`SimEndpoint`].
#[derive(Clone, Debug)]
pub struct SimEndpointConfig {
    /// The network node the endpoint is bound to.
    pub node: String,
    /// Identity, protocols and limits.
    pub endpoint: EndpointConfig,
    /// The nodes of the relays it registers with (the first is its home).
    pub relays: Vec<String>,
    /// Whether its connections carry datagrams.
    pub datagrams: bool,
}

impl SimEndpointConfig {
    /// An endpoint on `node` with `endpoint`'s identity, without relays,
    /// carrying datagrams.
    #[must_use]
    pub fn new(node: impl Into<String>, endpoint: EndpointConfig) -> Self {
        Self {
            node: node.into(),
            endpoint,
            relays: vec![],
            datagrams: true,
        }
    }

    /// This configuration also registering with the relay on `node`.
    #[must_use]
    pub fn with_relay(mut self, node: impl Into<String>) -> Self {
        self.relays.push(node.into());
        self
    }

    /// This configuration carrying datagrams, or not.
    #[must_use]
    pub const fn with_datagrams(mut self, datagrams: bool) -> Self {
        self.datagrams = datagrams;
        self
    }
}

/// Why an endpoint could not be bound.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BindError {
    /// The network refused the node.
    #[error(transparent)]
    Network(#[from] switchy_network::Error),
}

struct RelayLink {
    node: String,
    registered: bool,
    last_sent: Option<Instant>,
    last_ack: Option<Instant>,
    latency: Option<Duration>,
}

type HelloKey = ([u8; 32], u64);

struct State {
    node: String,
    secret: SecretKey,
    id: PeerId,
    protocols: Vec<Vec<u8>>,
    limits: TransportLimits,
    datagrams: bool,
    relays: Vec<RelayLink>,
    closed: bool,
    conns: BTreeMap<u64, Conn>,
    draining: BTreeMap<u64, (Conn, Instant)>,
    by_hello: BTreeMap<HelloKey, u64>,
    ignored: BTreeSet<HelloKey>,
    refused: BTreeSet<HelloKey>,
    incoming: VecDeque<u64>,
    wakers: Vec<Waker>,
    woken: Vec<Waker>,
    raw_out: Vec<(String, Vec<u8>)>,
}

struct Shared {
    net: switchy_network::Endpoint,
    state: Mutex<State>,
}

impl Shared {
    /// Run `f` on the state, then send what it queued and wake what it woke.
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let result = f(&mut state);
        let mut woken = std::mem::take(&mut state.woken);
        let mut out = std::mem::take(&mut state.raw_out);
        let local = state.id;
        let wrap = |out: &mut Vec<(String, Vec<u8>)>, conn: &mut Conn| {
            for (path, bytes) in conn.out.drain(..) {
                out.push(wrap(&path, &local, &conn.remote_id, bytes));
            }
        };
        for conn in state.conns.values_mut() {
            wrap(&mut out, conn);
            woken.append(&mut conn.woken);
        }
        for (conn, _) in state.draining.values_mut() {
            wrap(&mut out, conn);
            woken.append(&mut conn.woken);
        }
        // Sending under the lock keeps each connection's packets in order;
        // the network never calls back into the endpoint.
        for (to, bytes) in out {
            if let Err(e) = self.net.send(&to, bytes) {
                log::trace!("send to {to} failed: {e}");
            }
        }
        drop(state);
        for waker in woken {
            waker.wake();
        }
        result
    }

    /// Run `f` on connection `cid` (wherever it is), then flush it.
    fn conn<R>(&self, cid: u64, f: impl FnOnce(&mut Conn, Instant) -> R) -> Option<R> {
        self.with(|state| {
            let now = Instant::now();
            let conn = match state.conns.get_mut(&cid) {
                Some(conn) => conn,
                None => &mut state.draining.get_mut(&cid)?.0,
            };
            let result = f(conn, now);
            conn.flush(now);
            Some(result)
        })
    }
}

fn wrap(path: &PathKey, local: &PeerId, remote: &PeerId, bytes: Vec<u8>) -> (String, Vec<u8>) {
    match path {
        PathKey::Direct(node) => (node.clone(), Message::Peer(bytes).encode()),
        PathKey::Relay(node) => (
            node.clone(),
            Message::RelayForward {
                from: *local.as_bytes(),
                to: *remote.as_bytes(),
                payload: bytes,
            }
            .encode(),
        ),
    }
}

fn register(wakers: &mut Vec<Waker>, waker: &Waker) {
    if !wakers.iter().any(|x| x.will_wake(waker)) {
        wakers.push(waker.clone());
    }
}

fn random_bytes() -> [u8; 32] {
    let mut bytes = [0; 32];
    switchy_random::rng().fill(&mut bytes[..]);
    bytes
}

/// The per-stream window for `limits`. The simulator has no connection-wide
/// flow control, so a connection-wide window bounds each stream's instead
/// (one stream may use all of it, as on a real connection).
fn stream_window(limits: &TransportLimits) -> u32 {
    let window = limits
        .stream_receive_window
        .or(limits.receive_window)
        .unwrap_or(DEFAULT_WINDOW);
    limits
        .receive_window
        .map_or(window, |connection| window.min(connection))
        .max(1)
}

#[allow(clippy::cast_possible_truncation)] // saturated below
fn millis(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

impl State {
    fn wake_endpoint(&mut self) {
        self.woken.append(&mut self.wakers);
    }

    fn new_cid(&self) -> u64 {
        loop {
            let cid = switchy_random::rng().next_u64();
            if !self.conns.contains_key(&cid) && !self.draining.contains_key(&cid) {
                return cid;
            }
        }
    }

    fn local_side(&self, limits: &TransportLimits) -> LocalSide {
        LocalSide {
            params: Params {
                idle_ms: millis(limits.max_idle_timeout.unwrap_or(DEFAULT_IDLE_TIMEOUT)),
                window: stream_window(limits),
                max_streams: limits
                    .max_concurrent_bidi_streams
                    .unwrap_or(DEFAULT_MAX_STREAMS),
                datagrams: self.datagrams,
            },
            hints: Hints {
                node: self.node.clone(),
                relays: self.relays.iter().map(|x| x.node.clone()).collect(),
            },
        }
    }

    fn send_raw(&mut self, path: &PathKey, remote: &[u8; 32], bytes: Vec<u8>) {
        let Ok(remote) = PeerId::from_bytes(remote) else {
            return;
        };
        let local = self.id;
        self.raw_out.push(wrap(path, &local, &remote, bytes));
    }

    fn tick(&mut self, now: Instant) {
        if self.closed {
            return;
        }
        let peer = *self.id.as_bytes();
        for relay in &mut self.relays {
            if relay.registered
                && relay
                    .last_ack
                    .is_some_and(|at| now.saturating_duration_since(at) >= REGISTER_EXPIRY)
            {
                log::debug!("{}: relay {} stopped answering", self.node, relay.node);
                relay.registered = false;
            }
            let every = if relay.registered {
                REGISTER_REFRESH
            } else {
                REGISTER_RETRY
            };
            if relay
                .last_sent
                .is_none_or(|at| now.saturating_duration_since(at) >= every)
            {
                relay.last_sent = Some(now);
                self.raw_out
                    .push((relay.node.clone(), Message::RelayRegister { peer }.encode()));
            }
        }
        for conn in self.conns.values_mut() {
            if !conn.is_closed()
                && let Some((node, incarnation)) = &conn.peer_node
                && (!switchy_network::is_up(node)
                    || switchy_network::incarnation(node) != *incarnation)
            {
                let error = (conn.phase != Phase::Established).then(|| {
                    ConnectError::handshake("the peer's node went down", Some(CloseReason::Reset))
                });
                conn.set_closed(CloseReason::Reset, error);
            }
            conn.tick(now);
        }
        let before = self.draining.len();
        self.draining
            .retain(|_, (_, at)| now.saturating_duration_since(*at) < DRAIN_TIME);
        if self.draining.len() != before {
            // Forget the hellos of connections that are gone for good.
            let (conns, draining) = (&self.conns, &self.draining);
            self.by_hello
                .retain(|_, cid| conns.contains_key(cid) || draining.contains_key(cid));
        }
    }

    fn on_datagram(&mut self, from: String, payload: &[u8], now: Instant) {
        let Some(message) = Message::decode(payload) else {
            log::trace!("{}: undecodable datagram from {from}", self.node);
            return;
        };
        let size = payload.len();
        match message {
            Message::RelayRegistered => {
                if let Some(relay) = self.relays.iter_mut().find(|x| x.node == from) {
                    if !relay.registered {
                        log::debug!("{}: registered with relay {from}", self.node);
                    }
                    relay.registered = true;
                    relay.last_ack = Some(now);
                    relay.latency = relay.last_sent.map(|at| now.saturating_duration_since(at));
                    self.wake_endpoint();
                }
            }
            Message::RelayDeliver {
                from: peer,
                payload,
            } => {
                self.on_packet(&payload, &PathKey::Relay(from), peer, size, now);
            }
            Message::Peer(payload) => {
                // The sender's identity is in the packet (a hello) or its
                // connection; a direct path needs none.
                self.on_packet(&payload, &PathKey::Direct(from), [0; 32], size, now);
            }
            Message::RelayRegister { .. } | Message::RelayForward { .. } => {}
        }
    }

    fn on_packet(
        &mut self,
        bytes: &[u8],
        path: &PathKey,
        relayed_from: [u8; 32],
        size: usize,
        now: Instant,
    ) {
        if self.closed {
            return;
        }
        let Some(packet) = Packet::decode(bytes) else {
            return;
        };
        match packet {
            Packet::Hello(hello) => self.on_hello(hello, path, size, now),
            Packet::HelloReply(reply) => self.on_hello_reply(&reply, path, size, now),
            Packet::Confirm {
                server_cid,
                signature,
            } => self.on_confirm(server_cid, signature, path, size, now),
            Packet::Refuse {
                client_cid,
                code,
                reason,
            } => {
                if let Some(conn) = self.conns.get_mut(&client_cid)
                    && !conn.is_server
                {
                    conn.on_refused(code, reason);
                }
            }
            packet => {
                let Some(cid) = packet.cid() else {
                    return;
                };
                if let Some(conn) = self.conns.get_mut(&cid) {
                    conn.on_packet(packet, path, size, now);
                } else if let Some((conn, _)) = self.draining.get_mut(&cid) {
                    conn.on_packet(packet, path, size, now);
                } else {
                    log::trace!(
                        "{}: packet for unknown connection {cid} (via {path:?}, from {})",
                        self.node,
                        hex::encode(&relayed_from[..4])
                    );
                }
            }
        }
    }

    fn on_hello(&mut self, hello: Hello, path: &PathKey, size: usize, now: Instant) {
        let key = (hello.client, hello.client_cid);
        if self.ignored.contains(&key) {
            return;
        }
        let refuse = |state: &mut Self, code: u64, reason: &[u8]| {
            let bytes = Packet::Refuse {
                client_cid: hello.client_cid,
                code,
                reason: reason.to_vec(),
            }
            .encode();
            state.send_raw(path, &hello.client, bytes);
        };
        if self.refused.contains(&key) {
            refuse(self, conn::CONNECTION_REFUSED, b"refused");
            return;
        }
        if let Some(cid) = self.by_hello.get(&key) {
            if let Some(conn) = self.conns.get_mut(cid) {
                conn.on_repeated_hello(path, size, now);
            }
            return;
        }
        if hello.target != *self.id.as_bytes() {
            refuse(self, conn::BAD_IDENTITY, b"not the peer dialed");
            return;
        }
        if !self.protocols.contains(&hello.protocol) {
            refuse(self, NO_APPLICATION_PROTOCOL, b"no application protocol");
            return;
        }
        if self.incoming.len() >= MAX_PENDING_INCOMING {
            refuse(
                self,
                conn::CONNECTION_REFUSED,
                b"too many pending connections",
            );
            return;
        }
        let Ok(remote) = PeerId::from_bytes(&hello.client) else {
            return;
        };
        let cid = self.new_cid();
        let local = self.local_side(&self.limits);
        let mut conn = Conn::incoming(
            cid,
            local,
            remote,
            hello.protocol,
            random_bytes(),
            hello.nonce,
            hello.params,
            &hello.hints,
            path,
            now,
        );
        conn.set_peer_cid(hello.client_cid);
        log::debug!(
            "{}: incoming connection {cid} from {} via {path:?}",
            self.node,
            remote.fmt_short()
        );
        self.conns.insert(cid, conn);
        self.by_hello.insert(key, cid);
        self.incoming.push_back(cid);
        self.wake_endpoint();
    }

    fn on_hello_reply(&mut self, reply: &HelloReply, path: &PathKey, size: usize, now: Instant) {
        let local = *self.id.as_bytes();
        let Some(conn) = self.conns.get_mut(&reply.client_cid) else {
            return;
        };
        if conn.is_server {
            return;
        }
        if conn.phase != Phase::Dialing {
            conn.on_hello_reply(
                reply.server_cid,
                reply.nonce,
                reply.params,
                &reply.hints,
                vec![],
                path,
                size,
                now,
            );
            return;
        }
        let transcript = |role: &[u8], nonce: &[u8; 32], protocol: &[u8]| {
            wire::transcript(role, &local, &reply.server, nonce, &reply.nonce, protocol)
        };
        let server = transcript(b"server", &conn.nonce, &conn.protocol);
        let proven = reply.server == *conn.remote_id.as_bytes()
            && conn.remote_id.verify(&server, &Signature(reply.signature));
        if !proven {
            conn.set_peer_cid(reply.server_cid);
            conn.note_heard(path, size, now);
            let message = format!(
                "the peer did not prove it is {}",
                conn.remote_id.fmt_short()
            );
            conn.fail_handshake(&message, now);
            return;
        }
        let signature = self
            .secret
            .sign(&transcript(b"client", &conn.nonce, &conn.protocol));
        let confirm = Packet::Confirm {
            server_cid: reply.server_cid,
            signature: signature.0,
        }
        .encode();
        conn.on_hello_reply(
            reply.server_cid,
            reply.nonce,
            reply.params,
            &reply.hints,
            confirm,
            path,
            size,
            now,
        );
        conn.flush(now);
    }

    fn on_confirm(
        &mut self,
        server_cid: u64,
        signature: [u8; 64],
        path: &PathKey,
        size: usize,
        now: Instant,
    ) {
        let local = *self.id.as_bytes();
        let Some(conn) = self.conns.get_mut(&server_cid) else {
            return;
        };
        if !conn.is_server {
            return;
        }
        if conn.phase == Phase::Accepting {
            let transcript = wire::transcript(
                b"client",
                conn.remote_id.as_bytes(),
                &local,
                &conn.peer_nonce,
                &conn.nonce,
                &conn.protocol,
            );
            if !conn.remote_id.verify(&transcript, &Signature(signature)) {
                conn.fail_handshake("the dialer did not prove its identity", now);
                return;
            }
        }
        conn.on_confirmed(path, size, now);
        conn.flush(now);
    }

    /// Close the endpoint and its connections, telling peers.
    fn shut_down(&mut self, now: Instant) {
        if self.closed {
            return;
        }
        self.closed = true;
        for conn in self.conns.values_mut() {
            let dialing = conn.phase == Phase::Dialing;
            conn.close(true, 0, b"endpoint closed", now);
            if dialing {
                conn.set_connect_error(ConnectError::dial("endpoint closed"));
            }
        }
        self.incoming.clear();
        self.wake_endpoint();
    }

    /// The node went down: everything ends, silently.
    fn crash(&mut self, error: &switchy_network::Error) {
        if self.closed {
            return;
        }
        log::debug!("{}: endpoint lost its node: {error}", self.node);
        self.closed = true;
        for conn in self.conns.values_mut() {
            conn.set_closed(
                CloseReason::TransportError {
                    code: conn::INTERNAL_ERROR,
                    reason: error.to_string(),
                },
                Some(ConnectError::dial(error)),
            );
        }
        self.incoming.clear();
        self.wake_endpoint();
    }
}

/// A peer-to-peer endpoint on a simulated network node. Clones share it;
/// dropping every clone closes it.
#[derive(Clone)]
pub struct SimEndpoint {
    handle: Arc<EndpointHandle>,
}

struct EndpointHandle {
    shared: Arc<Shared>,
    id: PeerId,
    node: String,
    relays: Vec<String>,
}

impl Drop for EndpointHandle {
    fn drop(&mut self) {
        self.shared.with(|state| state.shut_down(Instant::now()));
    }
}

impl std::fmt::Debug for SimEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimEndpoint")
            .field("node", &self.handle.node)
            .field("id", &self.handle.id)
            .finish_non_exhaustive()
    }
}

impl SimEndpoint {
    /// Bind an endpoint to `config.node`, replacing any socket bound there,
    /// and start it (a task on the current runtime).
    ///
    /// # Errors
    ///
    /// * [`BindError::Network`] if the node is down
    ///
    /// # Panics
    ///
    /// * Outside an async runtime (it spawns the endpoint's task)
    pub fn bind(config: SimEndpointConfig) -> Result<Self, BindError> {
        let net = switchy_network::Endpoint::bind(config.node.clone())?;
        let id = config.endpoint.secret.public();
        let state = State {
            node: config.node.clone(),
            secret: config.endpoint.secret,
            id,
            protocols: config.endpoint.protocols,
            limits: config.endpoint.limits,
            datagrams: config.datagrams,
            relays: config
                .relays
                .iter()
                .map(|node| RelayLink {
                    node: node.clone(),
                    registered: false,
                    last_sent: None,
                    last_ack: None,
                    latency: None,
                })
                .collect(),
            closed: false,
            conns: BTreeMap::new(),
            draining: BTreeMap::new(),
            by_hello: BTreeMap::new(),
            ignored: BTreeSet::new(),
            refused: BTreeSet::new(),
            incoming: VecDeque::new(),
            wakers: vec![],
            woken: vec![],
            raw_out: vec![],
        };
        let shared = Arc::new(Shared {
            net,
            state: Mutex::new(state),
        });
        switchy_async::task::spawn(drive(Arc::clone(&shared)));
        log::debug!("bound endpoint {} on node {}", id.fmt_short(), config.node);
        Ok(Self {
            handle: Arc::new(EndpointHandle {
                shared,
                id,
                node: config.node,
                relays: config.relays,
            }),
        })
    }

    /// The node it is bound to.
    #[must_use]
    pub fn node(&self) -> &str {
        &self.handle.node
    }

    fn shared(&self) -> &Arc<Shared> {
        &self.handle.shared
    }
}

/// The endpoint's task: receive datagrams and run timers until it closes.
async fn drive(shared: Arc<Shared>) {
    let mut next_tick = Instant::now();
    loop {
        if shared.with(|state| state.closed) {
            break;
        }
        let now = Instant::now();
        if now >= next_tick {
            shared.with(|state| state.tick(now));
            next_tick = now + TICK;
        }
        let wait = next_tick.saturating_duration_since(now).max(TICK);
        match shared.net.recv_timeout(wait).await {
            Ok(datagram) => {
                shared.with(|state| {
                    state.on_datagram(datagram.from, &datagram.payload, Instant::now());
                });
            }
            Err(switchy_network::Error::Timeout) => {}
            Err(e) => {
                shared.with(|state| state.crash(&e));
                break;
            }
        }
    }
}

fn hint_paths(addr: &PeerAddr) -> Vec<PathKey> {
    let mut paths = vec![];
    for hint in &addr.hints {
        match hint {
            AddrHint::Other { scheme, value } if scheme == SCHEME => {
                paths.push(PathKey::Direct(value.clone()));
            }
            AddrHint::Relay(url) => {
                if let Some(node) = relay_node(url) {
                    paths.push(PathKey::Relay(node.to_owned()));
                }
            }
            _ => {}
        }
    }
    paths
}

/// Closes its connection when the last handle (connection or stream) drops.
struct ConnGuard {
    shared: Arc<Shared>,
    cid: u64,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let cid = self.cid;
        self.shared.with(|state| {
            let now = Instant::now();
            if let Some(mut conn) = state.conns.remove(&cid) {
                conn.close(true, 0, b"", now);
                state.draining.insert(cid, (conn, now));
            }
        });
    }
}

fn wait_established(
    shared: &Arc<Shared>,
    cid: u64,
    cx: &Context<'_>,
) -> Poll<Result<(), ConnectError>> {
    shared
        .conn(cid, |conn, _| match conn.phase {
            Phase::Established => Poll::Ready(Ok(())),
            Phase::Closed => Poll::Ready(Err(conn
                .connect_error()
                .unwrap_or_else(|| ConnectError::handshake("connection closed", None)))),
            Phase::Dialing | Phase::Incoming | Phase::Accepting => {
                conn.register(cx.waker());
                Poll::Pending
            }
        })
        .unwrap_or_else(|| Poll::Ready(Err(ConnectError::dial("endpoint closed"))))
}

const fn connection(guard: Arc<ConnGuard>, remote: PeerId, protocol: Vec<u8>) -> SimConnection {
    SimConnection {
        guard,
        remote,
        protocol,
    }
}

#[async_trait]
impl Endpoint for SimEndpoint {
    type Connection = SimConnection;
    type Incoming = SimIncoming;

    fn id(&self) -> PeerId {
        self.handle.id
    }

    fn addr(&self) -> PeerAddr {
        let mut addr = PeerAddr::new(self.handle.id).with_hint(node_hint(&self.handle.node));
        for relay in &self.handle.relays {
            addr = addr.with_hint(AddrHint::Relay(relay_url(relay)));
        }
        addr
    }

    fn status(&self) -> EndpointStatus {
        let relays = self.shared().with(|state| {
            state
                .relays
                .iter()
                .enumerate()
                .map(|(index, relay)| RelayStatus {
                    url: relay_url(&relay.node),
                    home: index == 0,
                    connected: relay.registered,
                    latency: relay.latency,
                    preferred: index == 0,
                    refused: None,
                })
                .collect()
        });
        EndpointStatus {
            addr: self.addr(),
            bound: vec![],
            relays,
        }
    }

    fn set_protocols(&self, protocols: Vec<Vec<u8>>) -> io::Result<()> {
        self.shared().with(|state| {
            if state.closed {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "endpoint closed",
                ));
            }
            state.protocols = protocols;
            Ok(())
        })
    }

    async fn online(&self) {
        poll_fn(|cx| {
            self.shared().with(|state| {
                if state.closed
                    || state.relays.is_empty()
                    || state.relays.iter().any(|x| x.registered)
                {
                    Poll::Ready(())
                } else {
                    register(&mut state.wakers, cx.waker());
                    Poll::Pending
                }
            })
        })
        .await;
    }

    async fn connect(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
    ) -> Result<Self::Connection, ConnectError> {
        let paths = hint_paths(addr);
        let shared = self.shared();
        let cid = shared.with(|state| {
            if state.closed {
                return Err(ConnectError::dial("endpoint closed"));
            }
            if paths.is_empty() {
                return Err(ConnectError::dial(format!(
                    "no route to {}: its address has no simulated node or relay",
                    addr.id.fmt_short()
                )));
            }
            let cid = state.new_cid();
            let local = state.local_side(limits);
            let nonce = random_bytes();
            let hello = Packet::Hello(Hello {
                client_cid: cid,
                client: *state.id.as_bytes(),
                target: *addr.id.as_bytes(),
                protocol: protocol.to_vec(),
                nonce,
                params: local.params,
                hints: local.hints.clone(),
            })
            .encode();
            log::debug!(
                "{}: dialing {} over {paths:?}",
                state.node,
                addr.id.fmt_short()
            );
            let conn = Conn::dialing(
                cid,
                local,
                addr.id,
                protocol.to_vec(),
                nonce,
                paths.clone(),
                hello,
                Instant::now(),
            );
            state.conns.insert(cid, conn);
            Ok(cid)
        })?;
        let guard = Arc::new(ConnGuard {
            shared: Arc::clone(shared),
            cid,
        });
        poll_fn(|cx| wait_established(shared, cid, cx)).await?;
        Ok(connection(guard, addr.id, protocol.to_vec()))
    }

    async fn accept(&self) -> Option<Self::Incoming> {
        let shared = self.shared();
        let cid = poll_fn(|cx| {
            shared.with(|state| {
                if state.closed {
                    return Poll::Ready(None);
                }
                if let Some(cid) = state.incoming.pop_front() {
                    return Poll::Ready(Some(cid));
                }
                register(&mut state.wakers, cx.waker());
                Poll::Pending
            })
        })
        .await?;
        Some(SimIncoming {
            shared: Arc::clone(shared),
            cid,
            done: false,
        })
    }

    async fn close(&self) {
        self.shared().with(|state| state.shut_down(Instant::now()));
    }

    fn is_closed(&self) -> bool {
        self.shared().with(|state| state.closed)
    }
}

/// A connection a peer dialed, not yet accepted.
pub struct SimIncoming {
    shared: Arc<Shared>,
    cid: u64,
    done: bool,
}

impl SimIncoming {
    /// The dialer's identity, as it claims (proven once accepted).
    #[must_use]
    pub fn claimed_peer(&self) -> Option<PeerId> {
        self.shared.conn(self.cid, |conn, _| conn.remote_id)
    }

    fn forget(&mut self, refuse: bool) {
        self.done = true;
        let cid = self.cid;
        self.shared.with(|state| {
            let Some(conn) = state.conns.remove(&cid) else {
                return;
            };
            let key = (*conn.remote_id.as_bytes(), conn.peer_cid.unwrap_or(0));
            state.by_hello.remove(&key);
            if refuse {
                if let Some((path, bytes)) = conn.refusal(conn::CONNECTION_REFUSED, b"refused") {
                    let remote = *conn.remote_id.as_bytes();
                    state.send_raw(&path, &remote, bytes);
                }
                state.refused.insert(key);
            } else {
                state.ignored.insert(key);
            }
        });
    }
}

impl Drop for SimIncoming {
    fn drop(&mut self) {
        if !self.done {
            self.forget(false);
        }
    }
}

#[async_trait]
impl Incoming for SimIncoming {
    type Connection = SimConnection;

    fn remote(&self) -> IncomingAddr {
        let arrival = self
            .shared
            .conn(self.cid, |conn, _| (conn.arrival(), conn.remote_id));
        match arrival {
            Some((Some(PathKey::Relay(_)), peer)) => IncomingAddr::Relayed { peer },
            Some((Some(PathKey::Direct(node)), _)) => IncomingAddr::Other {
                description: format!("{SCHEME}:{node}"),
            },
            _ => IncomingAddr::Other {
                description: String::from("unknown"),
            },
        }
    }

    async fn accept(mut self) -> Result<Self::Connection, ConnectError> {
        self.done = true;
        let shared = Arc::clone(&self.shared);
        let cid = self.cid;
        let guard = Arc::new(ConnGuard {
            shared: Arc::clone(&shared),
            cid,
        });
        let (remote, protocol) = shared
            .with(|state| {
                let id = state.id;
                let secret = state.secret.clone();
                let conn = state.conns.get_mut(&cid)?;
                let identity = (conn.remote_id, conn.protocol.clone());
                if conn.phase != Phase::Incoming {
                    return Some(identity);
                }
                let transcript = wire::transcript(
                    b"server",
                    conn.remote_id.as_bytes(),
                    id.as_bytes(),
                    &conn.peer_nonce,
                    &conn.nonce,
                    &conn.protocol,
                );
                let reply = Packet::HelloReply(HelloReply {
                    client_cid: conn.peer_cid?,
                    server_cid: cid,
                    server: *id.as_bytes(),
                    nonce: conn.nonce,
                    params: conn.local.params,
                    hints: conn.local.hints.clone(),
                    signature: secret.sign(&transcript).0,
                })
                .encode();
                conn.start_accepting(reply, Instant::now());
                Some(identity)
            })
            .ok_or_else(|| ConnectError::handshake("the connection is gone", None))?;
        poll_fn(|cx| wait_established(&shared, cid, cx)).await?;
        Ok(connection(guard, remote, protocol))
    }

    fn refuse(mut self) {
        self.forget(true);
    }

    fn ignore(mut self) {
        self.forget(false);
    }
}

/// A connection between two simulated endpoints. Clones share it; dropping
/// every clone and stream closes it (code 0).
#[derive(Clone)]
pub struct SimConnection {
    guard: Arc<ConnGuard>,
    remote: PeerId,
    protocol: Vec<u8>,
}

impl std::fmt::Debug for SimConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimConnection")
            .field("cid", &self.guard.cid)
            .field("remote", &self.remote)
            .finish_non_exhaustive()
    }
}

impl SimConnection {
    fn op<R>(&self, f: impl FnOnce(&mut Conn, Instant) -> R) -> Option<R> {
        self.guard.shared.conn(self.guard.cid, f)
    }

    fn streams(&self, id: u64) -> (SimSendStream, SimRecvStream) {
        (
            SimSendStream {
                guard: Arc::clone(&self.guard),
                id,
                done: false,
            },
            SimRecvStream {
                guard: Arc::clone(&self.guard),
                id,
            },
        )
    }
}

const fn gone() -> CloseReason {
    CloseReason::LocallyClosed
}

#[async_trait]
impl Connection for SimConnection {
    type SendStream = SimSendStream;
    type RecvStream = SimRecvStream;

    fn remote_id(&self) -> PeerId {
        self.remote
    }

    fn protocol(&self) -> Vec<u8> {
        self.protocol.clone()
    }

    fn stable_id(&self) -> u64 {
        self.guard.cid
    }

    fn routes(&self) -> Vec<RouteInfo> {
        self.op(|conn, _| conn.routes()).unwrap_or_default()
    }

    async fn open_bi(&self) -> Result<(Self::SendStream, Self::RecvStream), CloseReason> {
        let id = poll_fn(|cx| {
            self.op(|conn, _| match conn.try_open() {
                Ok(Some(id)) => Poll::Ready(Ok(id)),
                Ok(None) => {
                    conn.register(cx.waker());
                    Poll::Pending
                }
                Err(reason) => Poll::Ready(Err(reason)),
            })
            .unwrap_or(Poll::Ready(Err(gone())))
        })
        .await?;
        Ok(self.streams(id))
    }

    async fn accept_bi(&self) -> Result<(Self::SendStream, Self::RecvStream), CloseReason> {
        let id = poll_fn(|cx| {
            self.op(|conn, _| match conn.try_accept() {
                Ok(Some(id)) => Poll::Ready(Ok(id)),
                Ok(None) => {
                    conn.register(cx.waker());
                    Poll::Pending
                }
                Err(reason) => Poll::Ready(Err(reason)),
            })
            .unwrap_or(Poll::Ready(Err(gone())))
        })
        .await?;
        Ok(self.streams(id))
    }

    fn max_datagram_size(&self) -> Option<usize> {
        self.op(|conn, _| conn.max_datagram_size()).flatten()
    }

    fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError> {
        self.op(|conn, now| conn.send_datagram(data, now))
            .unwrap_or(Err(DatagramError::Closed(gone())))
    }

    async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError> {
        poll_fn(|cx| {
            self.op(|conn, _| match conn.read_datagram() {
                Ok(Some(data)) => Poll::Ready(Ok(data)),
                Ok(None) => {
                    conn.register(cx.waker());
                    Poll::Pending
                }
                Err(e) => Poll::Ready(Err(e)),
            })
            .unwrap_or(Poll::Ready(Err(DatagramError::Closed(gone()))))
        })
        .await
    }

    fn close(&self, code: u64, reason: &[u8]) {
        self.op(|conn, now| conn.close(true, code, reason, now));
    }

    fn close_reason(&self) -> Option<CloseReason> {
        self.op(|conn, _| conn.close_reason())
            .unwrap_or(Some(gone()))
    }

    async fn closed(&self) -> CloseReason {
        poll_fn(|cx| {
            self.op(|conn, _| {
                conn.close_reason().map_or_else(
                    || {
                        conn.register(cx.waker());
                        Poll::Pending
                    },
                    Poll::Ready,
                )
            })
            .unwrap_or(Poll::Ready(gone()))
        })
        .await
    }
}

/// The sending half of a simulated stream. Dropping it finishes the stream.
pub struct SimSendStream {
    guard: Arc<ConnGuard>,
    id: u64,
    done: bool,
}

impl SimSendStream {
    fn op<R>(&self, f: impl FnOnce(&mut Conn, Instant) -> R) -> Option<R> {
        self.guard.shared.conn(self.guard.cid, f)
    }
}

impl Drop for SimSendStream {
    fn drop(&mut self) {
        let id = self.id;
        self.op(|conn, _| conn.drop_send(id));
    }
}

impl AsyncWrite for SimSendStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let id = self.id;
        self.op(|conn, _| match conn.write(id, buf) {
            Ok(Some(count)) => Poll::Ready(Ok(count)),
            Ok(None) => {
                conn.register(cx.waker());
                Poll::Pending
            }
            Err(e) => Poll::Ready(Err(e.into())),
        })
        .unwrap_or_else(|| Poll::Ready(Err(StreamError::ConnectionLost(gone()).into())))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.done {
            return Poll::Ready(Ok(()));
        }
        Poll::Ready(self.finish())
    }
}

impl SendStream for SimSendStream {
    fn finish(&mut self) -> io::Result<()> {
        let id = self.id;
        let result = self
            .op(|conn, _| conn.finish(id))
            .unwrap_or_else(|| Err(StreamError::ConnectionLost(gone())));
        if result.is_ok() {
            self.done = true;
        }
        result.map_err(Into::into)
    }

    fn reset(&mut self, code: u64) -> io::Result<()> {
        let id = self.id;
        let result = self
            .op(|conn, _| conn.reset(id, code))
            .unwrap_or_else(|| Err(StreamError::ConnectionLost(gone())));
        if result.is_ok() {
            self.done = true;
        }
        result.map_err(Into::into)
    }

    fn stopped(&self) -> Stopped {
        let (guard, id) = (self.guard.clone(), self.id);
        Box::pin(async move {
            poll_fn(|cx| {
                guard
                    .shared
                    .conn(guard.cid, |conn, _| {
                        let poll = conn.stopped(id);
                        if poll.is_pending() {
                            conn.register(cx.waker());
                        }
                        poll
                    })
                    .unwrap_or(Poll::Ready(Err(gone())))
            })
            .await
        })
    }
}

/// The receiving half of a simulated stream. Dropping it before the end
/// stops the stream (code 0).
pub struct SimRecvStream {
    guard: Arc<ConnGuard>,
    id: u64,
}

impl SimRecvStream {
    fn op<R>(&self, f: impl FnOnce(&mut Conn, Instant) -> R) -> Option<R> {
        self.guard.shared.conn(self.guard.cid, f)
    }
}

impl Drop for SimRecvStream {
    fn drop(&mut self) {
        let id = self.id;
        self.op(|conn, _| conn.drop_recv(id));
    }
}

impl AsyncRead for SimRecvStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let id = self.id;
        self.op(|conn, _| {
            let unfilled = buf.initialize_unfilled();
            match conn.read(id, unfilled) {
                Ok(Some(count)) => {
                    buf.advance(count);
                    Poll::Ready(Ok(()))
                }
                Ok(None) => {
                    conn.register(cx.waker());
                    Poll::Pending
                }
                Err(e) => Poll::Ready(Err(e.into())),
            }
        })
        .unwrap_or_else(|| Poll::Ready(Err(StreamError::ConnectionLost(gone()).into())))
    }
}

impl RecvStream for SimRecvStream {
    fn stop(&mut self, code: u64) -> io::Result<()> {
        let id = self.id;
        self.op(|conn, _| conn.stop(id, code))
            .unwrap_or_else(|| Err(StreamError::ConnectionLost(gone())))
            .map_err(Into::into)
    }
}

/// Advances the simulated clock one step each time it is polled.
struct Clock;

impl Future for Clock {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let _ = switchy_time::simulator::next_step();
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// Run `f`'s future to completion in a fresh simulation run seeded with `seed`.
///
/// The run gets a new [`switchy_simulation::Context`] (so a fresh network,
/// clock and random streams), a new simulator runtime, and a clock that moves
/// one millisecond each time the runtime polls it.
///
/// For tests of code built on simulated endpoints outside a simvar
/// simulation (which drives its own clock).
pub fn simulate<F, Fut>(seed: u64, f: F) -> Fut::Output
where
    F: FnOnce() -> Fut,
    Fut: Future + 'static,
    Fut::Output: 'static,
{
    switchy_simulation::with_context(switchy_simulation::Context::new(seed), || {
        switchy_simulation::begin_run();
        switchy_time::simulator::set_step_multiplier(1);
        let _ = switchy_time::simulator::set_step(0);
        switchy_network::reset();
        let runtime = switchy_async::runtime::Runtime::new();
        let output = runtime.block_on(async move {
            let clock = switchy_async::task::spawn(Clock);
            let output = f().await;
            clock.abort();
            output
        });
        drop(runtime);
        output
    })
}

/// A peer address for `id` on simulated `node`, with no relays.
#[must_use]
pub fn sim_addr(id: PeerId, node: &str) -> PeerAddr {
    PeerAddr::new(id).with_hint(node_hint(node))
}
