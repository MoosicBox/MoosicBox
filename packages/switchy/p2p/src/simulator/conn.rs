//! One simulated connection: its handshake, its reliable ordered packet
//! sequence, its streams and datagrams, and its paths (direct and relayed).
//!
//! The connection carries a single reliable sequence of packets: each
//! reliable packet has a sequence number, the receiver acknowledges
//! cumulatively (plus the ranges it holds beyond, so the sender skips them),
//! buffers what arrives early and processes frames strictly in order. Each
//! transmission of a packet also has a transmission number, growing with
//! every packet sent (retransmissions included, as QUIC's packet numbers
//! do), and the receiver echoes the largest it has received: the sender
//! times its round trip exactly from that (queueing included, retransmitted
//! or not), and deems a packet lost once three transmissions sent after its
//! latest one were acknowledged and an RTT went by, or when its
//! retransmission timer expired. It keeps no more packets in flight than its
//! congestion window. Streams ride on that
//! sequence as frames with per-stream offsets; each stream's receive window
//! (the peer's `MaxStreamData`) keeps a slow reader from blocking the others,
//! since the receiver always has room for what the sender may send.
//!
//! Nothing here touches the network or the clock: methods take `now` and
//! queue packets in [`Conn::out`] for the endpoint to send.
//!
//! A connection records what happens to it (paths opening, closing and being
//! selected; its close) in its own [`Recorder`], and how its dial or
//! incoming connection ends in its endpoint's, so every transition is
//! observed where it happens, whoever is waiting on it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::task::{Poll, Waker};
use std::time::Duration;

use switchy_network::Instant;

use super::wire::{
    AckInfo, CONTROL_FRAME_MAX, Frame, Hints, Packet, Params, STREAM_FRAME_OVERHEAD,
};
use crate::error::{CloseReason, ConnectError, DatagramError, StreamError};
use crate::identity::PeerId;
use crate::observe::{ConnectionEvent, Detail, Details, EndpointEvent, Recorder};
use crate::route::{RouteInfo, RouteKind, RouteStats};

/// The most frame bytes in one reliable packet.
pub const MAX_PACKET: usize = 16 * 1024;
/// The largest datagram a connection carries.
pub const MAX_DATAGRAM: usize = 1200;
/// The idle timeout when neither side sets one.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// The per-stream receive window when none is set.
pub const DEFAULT_WINDOW: u32 = 1024 * 1024;
/// The concurrent streams a peer may open when no limit is set.
pub const DEFAULT_MAX_STREAMS: u32 = 100;
/// The longest a handshake waits.
pub const MAX_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Bytes a stream buffers before writes wait.
const SEND_BUFFER: usize = 256 * 1024;
const INITIAL_RTT: Duration = Duration::from_millis(100);
const MIN_RTO: Duration = Duration::from_millis(20);
const MAX_RTO: Duration = Duration::from_secs(2);
const INITIAL_HANDSHAKE_RESEND: Duration = Duration::from_millis(200);
const MAX_HANDSHAKE_RESEND: Duration = Duration::from_secs(1);
const INITIAL_CWND: f64 = 16.0;
const MIN_CWND: f64 = 4.0;
const MAX_CWND: f64 = 512.0;
/// Packets beyond the next expected one a receiver buffers.
const RECV_LIMIT: u64 = 4096;
/// Datagrams queued for the application before the oldest is dropped.
const DATAGRAM_QUEUE: usize = 256;
/// How often a path not heard from is probed.
pub const PROBE_INTERVAL: Duration = Duration::from_millis(500);
/// How long a path stays usable without being heard from.
pub const PATH_ALIVE: Duration = Duration::from_millis(1500);
/// How often a close is repeated to a peer still sending.
const CLOSE_REPEAT: Duration = Duration::from_millis(50);

/// The transport code of a refused connection.
pub const CONNECTION_REFUSED: u64 = 0x2;
/// The transport code of a handshake whose peer is not the one dialed, or
/// whose proof fails (a TLS `bad_certificate` alert, as QUIC numbers it).
pub const BAD_IDENTITY: u64 = 0x100 | 0x2a;
/// The transport code of an endpoint going away.
pub const INTERNAL_ERROR: u64 = 0x1;

/// An idle timeout announced in milliseconds; zero (as in QUIC) disables it.
const fn idle_timeout(millis: u64) -> Duration {
    if millis == 0 {
        Duration::MAX
    } else {
        Duration::from_millis(millis)
    }
}

/// A way to the peer.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PathKey {
    /// Straight to the peer's socket.
    Direct(SocketAddr),
    /// Through the relay on this node.
    Relay(String),
}

impl PathKey {
    const fn is_direct(&self) -> bool {
        matches!(self, Self::Direct(_))
    }

    fn route_kind(&self) -> RouteKind {
        match self {
            Self::Direct(_) => RouteKind::Direct,
            Self::Relay(node) => RouteKind::Relayed {
                relay: super::relay_url(node),
            },
        }
    }

    fn remote(&self) -> String {
        match self {
            Self::Direct(addr) => addr.to_string(),
            Self::Relay(node) => super::relay_url(node),
        }
    }

    /// The node it leads to first, if there is one.
    fn node(&self) -> Option<String> {
        match self {
            Self::Direct(addr) => match addr.ip() {
                IpAddr::V4(ip) => switchy_network::host_at(ip),
                IpAddr::V6(_) => None,
            },
            Self::Relay(node) => Some(node.clone()),
        }
    }
}

#[derive(Debug, Default)]
struct PathState {
    /// Heard from within [`PATH_ALIVE`] (as last checked): a
    /// [`ConnectionEvent::PathOpened`] was recorded and no `PathClosed` since.
    open: bool,
    heard: Option<Instant>,
    probe: Option<(u64, Instant)>,
    last_probe: Option<Instant>,
    rtt: Option<Duration>,
    bytes_sent: u64,
    bytes_received: u64,
    lost: u64,
}

/// Where a connection is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Dialer, waiting for the acceptor's reply.
    Dialing,
    /// Acceptor, before the application accepts.
    Incoming,
    /// Acceptor, waiting for the dialer's proof.
    Accepting,
    /// Both sides proved; streams flow.
    Established,
    /// Over.
    Closed,
}

struct Sent {
    frames: Vec<u8>,
    /// What its loss and retransmission timers count from: its latest
    /// transmission, or later when a retransmission was put off.
    timer: Instant,
    /// Its latest transmission's place in the order the connection sent
    /// packets (a retransmission comes after everything sent before it, as
    /// a QUIC retransmission gets a new packet number).
    tx: u64,
    path: PathKey,
    sacked: bool,
    fins: Vec<u64>,
}

/// How far a stream's sending side got towards its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fin {
    /// Still writable.
    Open,
    /// Finished by the application; the end is not sent yet.
    Requested,
    /// The end is sent.
    Sent,
    /// The peer has everything, end included.
    Acked,
}

/// Who opened a stream, and (for the peer's) whether its slot was given back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Local,
    Peer,
    PeerCredited,
}

#[derive(Debug)]
struct Stream {
    send_buf: VecDeque<u8>,
    send_offset: u64,
    send_max: u64,
    fin: Fin,
    reset_sent: Option<u64>,
    peer_stopped: Option<u64>,
    recv_buf: VecDeque<u8>,
    recv_received: u64,
    recv_consumed: u64,
    recv_max: u64,
    recv_fin: bool,
    recv_reset: Option<u64>,
    recv_stopped: bool,
    origin: Origin,
    handles: u8,
}

impl Stream {
    const fn new(send_max: u64, recv_max: u64, origin: Origin) -> Self {
        Self {
            send_buf: VecDeque::new(),
            send_offset: 0,
            send_max,
            fin: Fin::Open,
            reset_sent: None,
            peer_stopped: None,
            recv_buf: VecDeque::new(),
            recv_received: 0,
            recv_consumed: 0,
            recv_max,
            recv_fin: false,
            recv_reset: None,
            recv_stopped: false,
            origin,
            handles: 2,
        }
    }

    fn sendable(&self) -> bool {
        self.reset_sent.is_none()
            && self.peer_stopped.is_none()
            && ((!self.send_buf.is_empty() && self.send_max > self.send_offset)
                || (matches!(self.fin, Fin::Requested) && self.send_buf.is_empty()))
    }

    const fn send_done(&self) -> bool {
        self.peer_stopped.is_some() || self.reset_sent.is_some() || matches!(self.fin, Fin::Acked)
    }

    fn recv_done(&self) -> bool {
        self.recv_reset.is_some()
            || self.recv_stopped
            || (self.recv_fin && self.recv_buf.is_empty())
    }
}

/// What one side of a handshake knows about itself.
#[derive(Clone, Debug)]
pub struct LocalSide {
    /// Its parameters.
    pub params: Params,
    /// Where it may be reached.
    pub hints: Hints,
}

/// Where a connection reports how its dial or incoming connection went.
#[derive(Clone, Debug)]
pub struct Attempt {
    /// The endpoint's recorder.
    pub events: Recorder<EndpointEvent>,
    /// The dial's or incoming connection's number.
    pub number: u64,
    /// The dial's tag ([`crate::DialOptions::tag`]); `None` for an incoming
    /// connection.
    pub tag: Option<u64>,
}

/// One connection's state.
pub struct Conn {
    /// This side's connection id.
    pub cid: u64,
    /// The peer's connection id, once known.
    pub peer_cid: Option<u64>,
    /// Whether this side accepted (rather than dialed).
    pub is_server: bool,
    /// This side.
    pub local: LocalSide,
    /// The peer (for a dialer: the identity dialed, proven once established).
    pub remote_id: PeerId,
    /// The application protocol.
    pub protocol: Vec<u8>,
    /// Where it is in its life.
    pub phase: Phase,
    close_reason: Option<CloseReason>,
    connect_error: Option<ConnectError>,
    close_packet: Option<(PathKey, Vec<u8>)>,
    last_close_sent: Option<Instant>,
    /// This side's handshake nonce.
    pub nonce: [u8; 32],
    /// The peer's handshake nonce.
    pub peer_nonce: [u8; 32],
    handshake_packet: Option<Vec<u8>>,
    handshake_deadline: Instant,
    handshake_next: Instant,
    handshake_interval: Duration,
    confirmed: bool,
    /// The peer's parameters, once known.
    pub peer_params: Option<Params>,
    idle_timeout: Duration,
    /// The peer's node and its incarnation when the connection was made.
    pub peer_node: Option<(String, u64)>,
    paths: BTreeMap<PathKey, PathState>,
    selected: Option<PathKey>,
    next_nonce: u64,
    // Sending.
    next_seq: u64,
    unacked: BTreeMap<u64, Sent>,
    in_flight: usize,
    acked_next: u64,
    /// The largest transmission (see [`Sent::tx`]) the peer acknowledged:
    /// what was sent before it and is still unacknowledged may be lost.
    largest_acked_tx: Option<u64>,
    next_tx: u64,
    /// When each transmission above [`Self::largest_acked_tx`] went out, to
    /// time its round trip once it is the largest acknowledged.
    tx_sent: BTreeMap<u64, Instant>,
    srtt: Option<Duration>,
    rttvar: Duration,
    rto_backoff: u32,
    cwnd: f64,
    ssthresh: f64,
    recovery_seq: u64,
    congestion_events: u64,
    lost: u64,
    // Receiving.
    recv_next: u64,
    /// The largest transmission number received, echoed in acknowledgements.
    recv_largest_tx: Option<u64>,
    recv_buffer: BTreeMap<u64, Vec<u8>>,
    ack_pending: bool,
    last_heard: Instant,
    // Streams.
    streams: BTreeMap<u64, Stream>,
    peer_seen: BTreeSet<u64>,
    next_local_stream: u64,
    peer_max_streams: u64,
    local_max_streams: u64,
    accept_queue: VecDeque<u64>,
    control: VecDeque<Frame>,
    rr_cursor: u64,
    // Datagrams.
    datagrams: VecDeque<Vec<u8>>,
    // Wakeups and output.
    wakers: Vec<Waker>,
    /// Wakers to wake once the endpoint's lock is released.
    pub woken: Vec<Waker>,
    /// Packets to send.
    pub out: Vec<(PathKey, Vec<u8>)>,
    // Observing.
    /// What happens to the connection.
    pub events: Recorder<ConnectionEvent>,
    attempt: Attempt,
    started: Instant,
    established_at: Option<Instant>,
}

impl Conn {
    /// A connection this side dials.
    #[allow(clippy::too_many_arguments)] // a constructor of every handshake input
    #[must_use]
    pub fn dialing(
        cid: u64,
        local: LocalSide,
        remote_id: PeerId,
        protocol: Vec<u8>,
        nonce: [u8; 32],
        paths: Vec<PathKey>,
        hello: Vec<u8>,
        attempt: Attempt,
        now: Instant,
    ) -> Self {
        let mut conn = Self::new(cid, false, local, remote_id, protocol, nonce, attempt, now);
        conn.phase = Phase::Dialing;
        for path in paths {
            conn.paths.entry(path).or_default();
        }
        conn.handshake_packet = Some(hello);
        conn.send_handshake(false, now);
        conn
    }

    /// A connection the peer dialed, before the application accepts it.
    #[allow(clippy::too_many_arguments)] // a constructor of every handshake input
    #[must_use]
    pub fn incoming(
        cid: u64,
        local: LocalSide,
        remote_id: PeerId,
        protocol: Vec<u8>,
        nonce: [u8; 32],
        hello_nonce: [u8; 32],
        hello_params: Params,
        hello_hints: &Hints,
        arrived_on: &PathKey,
        attempt: Attempt,
        now: Instant,
    ) -> Self {
        let mut conn = Self::new(cid, true, local, remote_id, protocol, nonce, attempt, now);
        conn.phase = Phase::Incoming;
        conn.peer_nonce = hello_nonce;
        conn.peer_params = Some(hello_params);
        conn.peer_node = Some((
            hello_hints.node.clone(),
            switchy_network::incarnation(&hello_hints.node),
        ));
        conn.add_hint_paths(hello_hints);
        conn.heard(arrived_on, 0, now);
        conn
    }

    #[allow(clippy::too_many_arguments)] // every input of both constructors
    fn new(
        cid: u64,
        is_server: bool,
        local: LocalSide,
        remote_id: PeerId,
        protocol: Vec<u8>,
        nonce: [u8; 32],
        attempt: Attempt,
        now: Instant,
    ) -> Self {
        let local_max_streams = u64::from(local.params.max_streams);
        let idle = idle_timeout(local.params.idle_ms);
        Self {
            cid,
            peer_cid: None,
            is_server,
            local,
            remote_id,
            protocol,
            phase: Phase::Dialing,
            close_reason: None,
            connect_error: None,
            close_packet: None,
            last_close_sent: None,
            nonce,
            peer_nonce: [0; 32],
            handshake_packet: None,
            handshake_deadline: now + idle.min(MAX_HANDSHAKE_TIMEOUT),
            handshake_next: now,
            handshake_interval: INITIAL_HANDSHAKE_RESEND,
            confirmed: is_server,
            peer_params: None,
            idle_timeout: idle,
            peer_node: None,
            paths: BTreeMap::new(),
            selected: None,
            next_nonce: 0,
            next_seq: 0,
            unacked: BTreeMap::new(),
            in_flight: 0,
            acked_next: 0,
            largest_acked_tx: None,
            next_tx: 0,
            tx_sent: BTreeMap::new(),
            srtt: None,
            rttvar: INITIAL_RTT / 2,
            rto_backoff: 1,
            cwnd: INITIAL_CWND,
            ssthresh: MAX_CWND,
            recovery_seq: 0,
            congestion_events: 0,
            lost: 0,
            recv_next: 0,
            recv_largest_tx: None,
            recv_buffer: BTreeMap::new(),
            ack_pending: false,
            last_heard: now,
            streams: BTreeMap::new(),
            peer_seen: BTreeSet::new(),
            next_local_stream: 0,
            peer_max_streams: 0,
            local_max_streams,
            accept_queue: VecDeque::new(),
            control: VecDeque::new(),
            rr_cursor: 0,
            datagrams: VecDeque::new(),
            wakers: vec![],
            woken: vec![],
            out: vec![],
            events: Recorder::default(),
            attempt,
            started: now,
            established_at: None,
        }
    }

    fn add_hint_paths(&mut self, hints: &Hints) {
        for addr in &hints.addrs {
            self.paths.entry(PathKey::Direct(*addr)).or_default();
        }
        for relay in &hints.relays {
            self.paths.entry(PathKey::Relay(relay.clone())).or_default();
        }
    }

    // --- Waking -----------------------------------------------------------

    /// Wake everything waiting on this connection (once the lock is released).
    pub fn wake(&mut self) {
        self.woken.append(&mut self.wakers);
    }

    /// Wake `waker` on the connection's next change.
    pub fn register(&mut self, waker: &Waker) {
        if !self.wakers.iter().any(|x| x.will_wake(waker)) {
            self.wakers.push(waker.clone());
        }
    }

    // --- Lifecycle --------------------------------------------------------

    /// Why it closed, once it has.
    #[must_use]
    pub fn close_reason(&self) -> Option<CloseReason> {
        self.close_reason.clone()
    }

    /// Why its handshake failed, if it did.
    #[must_use]
    pub fn connect_error(&self) -> Option<ConnectError> {
        self.connect_error.clone().or_else(|| {
            self.close_reason
                .clone()
                .map(|reason| ConnectError::handshake(reason.to_string(), Some(reason)))
        })
    }

    /// Mark it closed for `reason`, sending nothing. `error` is what its
    /// dial or accept reports when the handshake had not completed.
    pub fn set_closed(&mut self, reason: CloseReason, error: Option<ConnectError>, now: Instant) {
        if self.phase == Phase::Closed {
            return;
        }
        log::debug!("connection {} closed: {reason}", self.cid);
        let was = self.phase;
        self.phase = Phase::Closed;
        self.close_reason = Some(reason);
        self.connect_error = error;
        self.datagrams.clear();
        self.wake();
        if matches!(was, Phase::Dialing | Phase::Incoming | Phase::Accepting) {
            let error = self
                .connect_error()
                .unwrap_or_else(|| ConnectError::handshake("connection closed", None));
            let attempt = self.attempt.number;
            let elapsed = now.saturating_duration_since(self.started);
            self.attempt.events.record(if was == Phase::Dialing {
                EndpointEvent::DialFailed {
                    attempt,
                    tag: self.attempt.tag,
                    error,
                    elapsed,
                }
            } else {
                EndpointEvent::IncomingFailed {
                    attempt,
                    error,
                    elapsed,
                }
            });
        }
        self.record_closed(now);
    }

    /// The application refused or ignored the incoming connection: it ends
    /// here, unestablished, recorded as refused for `reason`.
    pub fn abandon(&mut self, reason: &str, now: Instant) {
        if self.phase == Phase::Closed {
            return;
        }
        self.attempt.events.record(EndpointEvent::IncomingRefused {
            attempt: self.attempt.number,
            reason: reason.to_owned(),
        });
        self.phase = Phase::Closed;
        self.close_reason = Some(CloseReason::LocallyClosed);
        self.wake();
        self.record_closed(now);
    }

    /// Record the end of every open path and of the connection.
    fn record_closed(&mut self, now: Instant) {
        let open: Vec<PathKey> = self
            .paths
            .iter()
            .filter(|(_, state)| state.open)
            .map(|(key, _)| key.clone())
            .collect();
        for key in open {
            if let Some(state) = self.paths.get_mut(&key) {
                state.open = false;
            }
            let path = self.route(&key, now);
            self.events.record(ConnectionEvent::PathClosed {
                path,
                reason: Some(String::from("the connection closed")),
            });
        }
        if let Some(reason) = self.close_reason.clone() {
            self.events.record(ConnectionEvent::Closed { reason });
        }
        self.events.close();
    }

    /// Close it, telling the peer. `error` is what its dial or accept
    /// reports when the handshake had not completed (by default, that the
    /// dial was abandoned or the connection closed before its handshake).
    pub fn close(
        &mut self,
        application: bool,
        code: u64,
        reason: &[u8],
        error: Option<ConnectError>,
        now: Instant,
    ) {
        if self.phase == Phase::Closed {
            return;
        }
        self.send_close(application, code, reason, now);
        let error = error.or_else(|| match self.phase {
            Phase::Dialing => Some(ConnectError::dial("the dial was abandoned")),
            Phase::Incoming | Phase::Accepting => Some(ConnectError::handshake(
                "closed before the handshake completed",
                Some(CloseReason::LocallyClosed),
            )),
            Phase::Established | Phase::Closed => None,
        });
        self.set_closed(CloseReason::LocallyClosed, error, now);
    }

    fn send_close(&mut self, application: bool, code: u64, reason: &[u8], now: Instant) {
        // A dialer that never heard back cannot address the acceptor.
        if let Some(cid) = self.peer_cid {
            let path = self
                .selected
                .clone()
                .or_else(|| self.heard_paths().into_iter().next());
            if let Some(path) = path {
                let bytes = Packet::Close {
                    cid,
                    from: self.cid,
                    application,
                    code,
                    reason: reason.to_vec(),
                }
                .encode();
                self.emit(&path, bytes.clone(), now);
                self.emit(&path, bytes.clone(), now);
                self.close_packet = Some((path, bytes));
                self.last_close_sent = Some(now);
            }
        }
    }

    /// The packet to repeat to a peer still sending after the close, if due.
    pub fn repeat_close(&mut self, now: Instant) -> Option<(PathKey, Vec<u8>)> {
        let due = self
            .last_close_sent
            .is_none_or(|at| now.saturating_duration_since(at) >= CLOSE_REPEAT);
        if !due {
            return None;
        }
        self.last_close_sent = Some(now);
        self.close_packet.clone()
    }

    /// Refuse an incoming connection: the packet to send the dialer.
    #[must_use]
    pub fn refusal(&self, code: u64, reason: &[u8]) -> Option<(PathKey, Vec<u8>)> {
        let path = self.heard_paths().into_iter().next()?;
        Some((
            path,
            Packet::Refuse {
                client_cid: self.peer_cid?,
                code,
                reason: reason.to_vec(),
            }
            .encode(),
        ))
    }

    // --- Handshake --------------------------------------------------------

    /// Record the dialer's connection id (acceptor side).
    pub const fn set_peer_cid(&mut self, cid: u64) {
        self.peer_cid = Some(cid);
    }

    /// Start answering the dialer with `reply` (acceptor side).
    pub fn start_accepting(&mut self, reply: Vec<u8>, now: Instant) {
        self.phase = Phase::Accepting;
        self.handshake_packet = Some(reply);
        self.handshake_deadline = now + self.effective_idle().min(MAX_HANDSHAKE_TIMEOUT);
        self.handshake_interval = INITIAL_HANDSHAKE_RESEND;
        self.send_handshake(true, now);
    }

    /// Answer a repeated hello on `path` (acceptor side).
    pub fn on_repeated_hello(&mut self, path: &PathKey, size: usize, now: Instant) {
        self.heard(path, size, now);
        if matches!(self.phase, Phase::Accepting | Phase::Established)
            && let Some(reply) = self.handshake_packet.clone()
        {
            self.emit(path, reply, now);
        }
    }

    fn send_handshake(&mut self, heard_only: bool, now: Instant) {
        let Some(packet) = self.handshake_packet.clone() else {
            return;
        };
        let paths = if heard_only {
            self.heard_paths()
        } else {
            self.paths.keys().cloned().collect()
        };
        for path in paths {
            self.emit(&path, packet.clone(), now);
        }
        self.handshake_next = now + self.handshake_interval;
        self.handshake_interval = (self.handshake_interval * 2).min(MAX_HANDSHAKE_RESEND);
    }

    /// The acceptor's reply arrived and proved its identity (dialer side).
    #[allow(clippy::too_many_arguments)] // every field of the reply the connection keeps
    pub fn on_hello_reply(
        &mut self,
        server_cid: u64,
        peer_nonce: [u8; 32],
        params: Params,
        hints: &Hints,
        confirm: Vec<u8>,
        path: &PathKey,
        size: usize,
        now: Instant,
    ) {
        if self.peer_cid.is_some_and(|peer| peer != server_cid) {
            // Another endpoint of the peer heard the dial too; it is not on
            // this connection, nor is the path to it.
            return;
        }
        self.heard(path, size, now);
        if self.phase != Phase::Dialing {
            // A repeated reply: our proof was lost.
            if self.phase == Phase::Established
                && let Some(confirm) = self.handshake_packet.clone()
            {
                self.emit(path, confirm, now);
            }
            return;
        }
        self.peer_cid = Some(server_cid);
        self.peer_nonce = peer_nonce;
        self.establish(params, hints, path, now);
        self.handshake_packet = Some(confirm.clone());
        self.emit(path, confirm, now);
        self.handshake_next = now + self.rto();
    }

    /// The dialer proved its identity (acceptor side).
    pub fn on_confirmed(&mut self, path: &PathKey, size: usize, now: Instant) {
        self.heard(path, size, now);
        if self.phase != Phase::Accepting {
            if self.phase == Phase::Established {
                self.ack_pending = true;
            }
            return;
        }
        let params = self.peer_params.unwrap_or(self.local.params);
        let hints = Hints {
            node: String::new(),
            addrs: vec![],
            relays: vec![],
        };
        self.establish(params, &hints, path, now);
        // Tell the dialer its proof arrived.
        self.ack_pending = true;
    }

    fn establish(&mut self, params: Params, hints: &Hints, path: &PathKey, now: Instant) {
        self.phase = Phase::Established;
        self.peer_params = Some(params);
        if !hints.node.is_empty() {
            self.peer_node = Some((
                hints.node.clone(),
                switchy_network::incarnation(&hints.node),
            ));
            self.add_hint_paths(hints);
        }
        self.idle_timeout = self.effective_idle();
        self.peer_max_streams = u64::from(params.max_streams);
        self.selected = Some(path.clone());
        self.last_heard = now;
        self.established_at = Some(now);
        self.wake();
        let route = self.route(path, now);
        log::debug!(
            "connection {} established with {} via {path:?}",
            self.cid,
            self.remote_id.fmt_short()
        );
        self.events.record(ConnectionEvent::PathSelected {
            from: None,
            to: route.clone(),
            after: Duration::ZERO,
        });
        let attempt = self.attempt.number;
        let elapsed = now.saturating_duration_since(self.started);
        self.attempt.events.record(if self.is_server {
            EndpointEvent::IncomingAccepted {
                attempt,
                connection: self.cid,
                peer: self.remote_id,
                protocol: self.protocol.clone(),
                elapsed,
            }
        } else {
            EndpointEvent::DialSucceeded {
                attempt,
                tag: self.attempt.tag,
                connection: self.cid,
                route: Some(route),
                elapsed,
            }
        });
    }

    fn effective_idle(&self) -> Duration {
        let local = idle_timeout(self.local.params.idle_ms);
        self.peer_params
            .map_or(local, |peer| local.min(idle_timeout(peer.idle_ms)))
    }

    /// The hello was refused (dialer side).
    pub fn on_refused(&mut self, code: u64, reason: Vec<u8>, now: Instant) {
        if self.phase != Phase::Dialing {
            return;
        }
        let closed = CloseReason::ConnectionClosed { code, reason };
        let error = ConnectError::handshake(
            format!("peer refused the connection: {closed}"),
            Some(closed.clone()),
        );
        self.set_closed(closed, Some(error), now);
    }

    /// The handshake failed here (a bad proof): close, telling the peer.
    pub fn fail_handshake(&mut self, message: &str, now: Instant) {
        let reason = CloseReason::TransportError {
            code: BAD_IDENTITY,
            reason: message.to_owned(),
        };
        if self.phase == Phase::Closed {
            return;
        }
        self.send_close(false, BAD_IDENTITY, message.as_bytes(), now);
        let error = ConnectError::handshake(message, Some(reason.clone()));
        self.set_closed(reason, Some(error), now);
    }

    // --- Paths ------------------------------------------------------------

    fn heard(&mut self, path: &PathKey, size: usize, now: Instant) {
        let state = self.paths.entry(path.clone()).or_default();
        state.heard = Some(now);
        state.bytes_received += size as u64;
        let opened = !state.open;
        state.open = true;
        self.last_heard = now;
        if opened && self.phase != Phase::Closed {
            log::debug!("connection {}: path {path:?} opened", self.cid);
            let path = self.route(path, now);
            self.events.record(ConnectionEvent::PathOpened { path });
        }
    }

    /// Record paths not heard from within [`PATH_ALIVE`] as closed.
    fn expire_paths(&mut self, now: Instant) {
        let dead: Vec<PathKey> = self
            .paths
            .iter()
            .filter(|(_, state)| {
                state.open
                    && state
                        .heard
                        .is_none_or(|heard| now.saturating_duration_since(heard) >= PATH_ALIVE)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in dead {
            if let Some(state) = self.paths.get_mut(&key) {
                state.open = false;
            }
            log::debug!("connection {}: path {key:?} went silent", self.cid);
            let path = self.route(&key, now);
            self.events.record(ConnectionEvent::PathClosed {
                path,
                reason: Some(format!("not heard from for {PATH_ALIVE:?}")),
            });
        }
    }

    /// Record that the peer was heard on `path`.
    pub fn note_heard(&mut self, path: &PathKey, size: usize, now: Instant) {
        self.heard(path, size, now);
    }

    /// The path the peer was last heard on.
    #[must_use]
    pub fn arrival(&self) -> Option<PathKey> {
        self.heard_paths().into_iter().next()
    }

    fn heard_paths(&self) -> Vec<PathKey> {
        let mut paths: Vec<_> = self
            .paths
            .iter()
            .filter(|(_, state)| state.heard.is_some())
            .map(|(key, state)| (state.heard, key.clone()))
            .collect();
        // Most recently heard first.
        paths.sort_by_key(|x| std::cmp::Reverse(x.0));
        paths.into_iter().map(|(_, key)| key).collect()
    }

    fn emit(&mut self, path: &PathKey, bytes: Vec<u8>, _now: Instant) {
        self.paths.entry(path.clone()).or_default().bytes_sent += bytes.len() as u64;
        self.out.push((path.clone(), bytes));
    }

    fn select_path(&mut self, now: Instant) {
        let alive = |state: &PathState| {
            state
                .heard
                .is_some_and(|heard| now.saturating_duration_since(heard) < PATH_ALIVE)
        };
        let direct = self
            .paths
            .iter()
            .find(|(key, state)| key.is_direct() && alive(state))
            .map(|(key, _)| key.clone());
        let current = self
            .selected
            .clone()
            .filter(|key| self.paths.get(key).is_some_and(alive));
        let any = self
            .paths
            .iter()
            .filter(|(_, state)| alive(state))
            .max_by_key(|(_, state)| state.heard)
            .map(|(key, _)| key.clone());
        let Some(next) = direct.or(current).or(any) else {
            return;
        };
        if self.selected.as_ref() != Some(&next) {
            log::debug!(
                "connection {} switches from {:?} to {next:?}",
                self.cid,
                self.selected
            );
            let from = self.selected.replace(next.clone());
            let from = from.map(|key| self.route(&key, now));
            let to = self.route(&next, now);
            let after = self
                .established_at
                .map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
            self.events
                .record(ConnectionEvent::PathSelected { from, to, after });
            // What was in flight on the old path is likely gone: resend it
            // on the new one at once.
            self.rto_backoff = 1;
            let rto = self.rto();
            for sent in self.unacked.values_mut() {
                if !sent.sacked {
                    sent.timer = now.checked_sub(rto).unwrap_or(sent.timer);
                }
            }
            self.wake();
        }
    }

    /// Its routes, the selected one marked.
    #[must_use]
    pub fn routes(&self, now: Instant) -> Vec<RouteInfo> {
        self.paths
            .iter()
            .filter(|(key, state)| state.heard.is_some() || self.selected.as_ref() == Some(key))
            .map(|(key, _)| self.route(key, now))
            .collect()
    }

    /// The route of `key`, as measured now: the selected one's round trip
    /// is the connection's smoothed RTT (from its acknowledgements), another
    /// path's its latest probe's. Its details:
    ///
    /// * `node` (the peer's node, or the relay's), `alive` (heard from
    ///   within [`PATH_ALIVE`])
    /// * `last_heard_ago` (when heard from at all)
    /// * `probe_rtt` (the latest probe's round trip, when one came back),
    ///   `probing` (a probe is unanswered)
    /// * `lost` (packets sent on it and declared lost)
    fn route(&self, key: &PathKey, now: Instant) -> RouteInfo {
        let default = PathState::default();
        let state = self.paths.get(key).unwrap_or(&default);
        let selected = self.selected.as_ref() == Some(key);
        let mut details = Details::new();
        if let Some(node) = key.node() {
            details.insert("node".into(), node.into());
        }
        details.insert("alive".into(), state.open.into());
        if let Some(heard) = state.heard {
            details.insert(
                "last_heard_ago".into(),
                now.saturating_duration_since(heard).into(),
            );
        }
        if let Some(rtt) = state.rtt {
            details.insert("probe_rtt".into(), rtt.into());
        }
        details.insert("probing".into(), state.probe.is_some().into());
        details.insert("lost".into(), state.lost.into());
        RouteInfo {
            kind: key.route_kind(),
            remote: key.remote(),
            // The selected path carries the connection's packets, so its
            // smoothed round trip is current (queueing included, as a
            // QUIC path's is); another path has only its latest probe's.
            rtt: if selected {
                self.srtt.or(state.rtt)
            } else {
                state.rtt
            },
            selected,
            stats: Some(RouteStats {
                bytes_sent: state.bytes_sent,
                bytes_received: state.bytes_received,
                lost: Some(state.lost),
                congestion_events: Some(self.congestion_events),
                congestion_window: Some((self.window() * MAX_PACKET) as u64),
                bandwidth_estimate: None,
            }),
            details,
        }
    }

    /// What the transport knows about the connection now. See
    /// [`SimConnection`](super::SimConnection) for the names.
    #[must_use]
    pub fn details(&self, now: Instant) -> Details {
        let mut details = Details::new();
        let count = |value: usize| Detail::Count(value as u64);
        details.insert(
            "role".into(),
            if self.is_server { "acceptor" } else { "dialer" }.into(),
        );
        details.insert(
            "phase".into(),
            format!("{:?}", self.phase).to_lowercase().into(),
        );
        details.insert("attempt".into(), self.attempt.number.into());
        if let Some(cid) = self.peer_cid {
            details.insert("peer_connection".into(), cid.into());
        }
        if let Some((node, incarnation)) = &self.peer_node {
            details.insert("peer_node".into(), node.as_str().into());
            details.insert("peer_incarnation".into(), (*incarnation).into());
        }
        if let Some(path) = &self.selected {
            details.insert("selected_path".into(), path.remote().into());
        }
        if let Some(at) = self.established_at {
            details.insert(
                "handshake".into(),
                at.saturating_duration_since(self.started).into(),
            );
        }
        if let Some(srtt) = self.srtt {
            details.insert("srtt".into(), srtt.into());
        }
        details.insert("rttvar".into(), self.rttvar.into());
        details.insert("rto".into(), self.rto().into());
        details.insert("cwnd".into(), count(self.window()));
        details.insert(
            "cwnd_bytes".into(),
            Detail::Bytes((self.window() * MAX_PACKET) as u64),
        );
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        // the threshold is between MIN_CWND and MAX_CWND packets
        let ssthresh = self.ssthresh as u64;
        details.insert("ssthresh".into(), ssthresh.into());
        details.insert("in_flight".into(), count(self.in_flight));
        details.insert("unacked".into(), count(self.unacked.len()));
        details.insert("packets_sent".into(), self.next_seq.into());
        details.insert("packets_received".into(), self.recv_next.into());
        details.insert("out_of_order".into(), count(self.recv_buffer.len()));
        details.insert("retransmissions".into(), self.lost.into());
        details.insert("congestion_events".into(), self.congestion_events.into());
        details.insert("streams".into(), count(self.streams.len()));
        details.insert("streams_opened".into(), self.next_local_stream.into());
        details.insert("streams_accepted".into(), count(self.peer_seen.len()));
        details.insert(
            "streams_pending_accept".into(),
            count(self.accept_queue.len()),
        );
        details.insert("stream_limit_local".into(), self.local_max_streams.into());
        details.insert("stream_limit_peer".into(), self.peer_max_streams.into());
        details.insert(
            "datagrams".into(),
            self.max_datagram_size().is_some().into(),
        );
        details.insert("datagrams_queued".into(), count(self.datagrams.len()));
        if self.idle_timeout != Duration::MAX {
            details.insert("idle_timeout".into(), self.idle_timeout.into());
        }
        details.insert(
            "last_heard_ago".into(),
            now.saturating_duration_since(self.last_heard).into(),
        );
        details
    }

    // --- Timers -----------------------------------------------------------

    /// Run its timers.
    pub fn tick(&mut self, now: Instant) {
        match self.phase {
            Phase::Dialing | Phase::Accepting => {
                if now >= self.handshake_deadline {
                    let error = if self.phase == Phase::Dialing {
                        ConnectError::dial(format!(
                            "no answer from {} within the handshake timeout",
                            self.remote_id.fmt_short()
                        ))
                    } else {
                        ConnectError::handshake(
                            "the dialer did not complete the handshake",
                            Some(CloseReason::TimedOut),
                        )
                    };
                    self.set_closed(CloseReason::TimedOut, Some(error), now);
                } else if now >= self.handshake_next {
                    self.send_handshake(self.phase == Phase::Accepting, now);
                }
            }
            Phase::Established => self.tick_established(now),
            Phase::Incoming | Phase::Closed => {}
        }
    }

    /// When [`Self::tick`] next has something to do, if nothing happens before: `None` if never,
    /// and maybe earlier than need be.
    pub fn next_due(&self) -> Option<Instant> {
        match self.phase {
            Phase::Dialing | Phase::Accepting => {
                Some(self.handshake_deadline.min(self.handshake_next))
            }
            Phase::Established => {
                let idle = self.last_heard.checked_add(self.idle_timeout);
                let confirm = (!self.confirmed).then_some(self.handshake_next);
                // A path is probed once neither heard nor probed for a while, and one that was
                // heard is given up later.
                let paths = self.paths.values().flat_map(|path| {
                    let quiet = path.heard.max(path.last_probe).unwrap_or(self.started);
                    let silent = path.heard.filter(|_| path.open);
                    [
                        Some(quiet + PROBE_INTERVAL),
                        silent.map(|heard| heard + PATH_ALIVE),
                    ]
                });
                let (rto, overtaken) = (self.rto(), self.loss_threshold());
                let unacked = self.unacked.values().filter(|sent| !sent.sacked);
                let resends = unacked.map(|sent| {
                    let wait = if self.is_overtaken(sent) {
                        rto.min(overtaken)
                    } else {
                        rto
                    };
                    Some(sent.timer + wait)
                });
                [idle, confirm]
                    .into_iter()
                    .chain(paths)
                    .chain(resends)
                    .flatten()
                    .min()
            }
            Phase::Incoming | Phase::Closed => None,
        }
    }

    fn tick_established(&mut self, now: Instant) {
        if now.saturating_duration_since(self.last_heard) >= self.idle_timeout {
            self.set_closed(CloseReason::TimedOut, None, now);
            return;
        }
        if !self.confirmed && now >= self.handshake_next {
            let rto = self.rto();
            if let (Some(confirm), Some(path)) =
                (self.handshake_packet.clone(), self.selected.clone())
            {
                self.emit(&path, confirm, now);
            }
            self.handshake_next = now + rto;
        }
        self.probe(now);
        self.expire_paths(now);
        self.select_path(now);
        self.detect_losses(now);
        self.retransmit_expired(now);
        self.flush(now);
    }

    fn probe(&mut self, now: Instant) {
        let Some(cid) = self.peer_cid else {
            return;
        };
        let mut pings = vec![];
        for (key, state) in &mut self.paths {
            let stale = state
                .heard
                .is_none_or(|heard| now.saturating_duration_since(heard) >= PROBE_INTERVAL);
            let due = state
                .last_probe
                .is_none_or(|at| now.saturating_duration_since(at) >= PROBE_INTERVAL);
            if stale && due {
                let nonce = self.next_nonce;
                self.next_nonce += 1;
                state.probe = Some((nonce, now));
                state.last_probe = Some(now);
                pings.push((key.clone(), Packet::Ping { cid, nonce }.encode()));
            }
        }
        for (key, bytes) in pings {
            self.emit(&key, bytes, now);
        }
    }

    // --- Reliability ------------------------------------------------------

    fn rtt(&self) -> Duration {
        self.srtt.unwrap_or(INITIAL_RTT)
    }

    fn rto(&self) -> Duration {
        let base =
            (self.rtt() + (self.rttvar * 4).max(Duration::from_millis(1))).clamp(MIN_RTO, MAX_RTO);
        (base * self.rto_backoff).min(MAX_RTO)
    }

    fn ack_info(&self) -> AckInfo {
        let mut ranges: Vec<(u64, u64)> = vec![];
        for &seq in self.recv_buffer.keys() {
            match ranges.last_mut() {
                Some((_, end)) if *end == seq => *end = seq + 1,
                _ => {
                    if ranges.len() == 32 {
                        break;
                    }
                    ranges.push((seq, seq + 1));
                }
            }
        }
        AckInfo {
            next: self.recv_next,
            ranges,
            largest_tx: self.recv_largest_tx,
        }
    }

    fn on_rtt_sample(&mut self, sample: Duration) {
        match self.srtt {
            None => {
                self.srtt = Some(sample);
                self.rttvar = sample / 2;
            }
            Some(srtt) => {
                let delta = srtt.abs_diff(sample);
                self.rttvar = (self.rttvar * 3 + delta) / 4;
                self.srtt = Some((srtt * 7 + sample) / 8);
            }
        }
    }

    /// Grow the congestion window for a packet acknowledged.
    fn on_packet_acked(&mut self) {
        if self.cwnd < self.ssthresh {
            self.cwnd += 1.0;
        } else {
            self.cwnd += 1.0 / self.cwnd;
        }
        self.cwnd = self.cwnd.min(MAX_CWND);
    }

    /// The congestion window, in packets.
    const fn window(&self) -> usize {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        // the window is between MIN_CWND and MAX_CWND packets
        let window = self.cwnd as usize;
        window
    }

    fn loss_event(&mut self, seq: u64) {
        if seq >= self.recovery_seq {
            self.ssthresh = (self.cwnd / 2.0).max(MIN_CWND);
            self.cwnd = self.ssthresh;
            self.recovery_seq = self.next_seq;
            self.congestion_events += 1;
        }
    }

    fn on_ack(&mut self, ack: &AckInfo, now: Instant) {
        if ack.next > self.next_seq || ack.next < self.acked_next {
            return;
        }
        // Any acknowledgement from the acceptor (it sends an empty one at
        // once) means the dialer's proof arrived.
        self.confirmed = true;
        // An acknowledgement whose largest transmission received is newer
        // than any before times that transmission's round trip: exactly,
        // whichever transmission of its packet it was, as a QUIC packet
        // number does.
        let mut rtt_sample = None;
        if let Some(largest) = ack.largest_tx.filter(|x| *x < self.next_tx)
            && self.largest_acked_tx.is_none_or(|x| largest > x)
        {
            self.largest_acked_tx = Some(largest);
            let newer = self.tx_sent.split_off(&(largest + 1));
            let older = std::mem::replace(&mut self.tx_sent, newer);
            if let Some(sent_at) = older.get(&largest) {
                rtt_sample = Some(now.saturating_duration_since(*sent_at));
            }
        }
        if ack.next > self.acked_next {
            let rest = self.unacked.split_off(&ack.next);
            let done = std::mem::replace(&mut self.unacked, rest);
            for (_, sent) in done {
                if !sent.sacked {
                    self.in_flight -= 1;
                    self.on_packet_acked();
                }
                for id in sent.fins {
                    if let Some(stream) = self.streams.get_mut(&id) {
                        stream.fin = Fin::Acked;
                    }
                }
            }
            self.acked_next = ack.next;
            self.rto_backoff = 1;
            self.wake();
        }
        let mut sacked = 0_usize;
        for &(start, end) in &ack.ranges {
            if start >= end || start < self.acked_next || end > self.next_seq {
                continue;
            }
            for (_, sent) in self.unacked.range_mut(start..end) {
                if !sent.sacked {
                    sent.sacked = true;
                    sacked += 1;
                }
            }
        }
        for _ in 0..sacked {
            self.in_flight -= 1;
            self.on_packet_acked();
        }
        if let Some(sample) = rtt_sample {
            self.on_rtt_sample(sample);
        }
        self.detect_losses(now);
    }

    /// Resend packets three packets sent after them have overtaken, once an
    /// RTT passed.
    ///
    /// "After" is in transmission order, as QUIC's packet numbers count: a
    /// retransmission is overtaken only by packets sent after it, so a
    /// packet is declared lost once per transmission, not again every RTT
    /// while the acknowledgements that would overtake it are still queued
    /// (behind a rate-limited relay, say).
    fn detect_losses(&mut self, now: Instant) {
        let threshold = self.loss_threshold();
        let lost: Vec<u64> = self
            .unacked
            .iter()
            .filter(|(_, sent)| {
                !sent.sacked
                    && self.is_overtaken(sent)
                    && now.saturating_duration_since(sent.timer) >= threshold
            })
            .map(|(seq, _)| *seq)
            .collect();
        if let Some(first) = lost.first() {
            self.loss_event(*first);
        }
        for seq in lost {
            self.retransmit(seq, now);
        }
    }

    /// Whether packets sent well after `sent` were acknowledged.
    fn is_overtaken(&self, sent: &Sent) -> bool {
        self.largest_acked_tx
            .is_some_and(|largest| sent.tx.saturating_add(3) <= largest)
    }

    /// How long after it was sent a packet that was overtaken counts as lost.
    fn loss_threshold(&self) -> Duration {
        self.rtt() * 9 / 8
    }

    fn retransmit_expired(&mut self, now: Instant) {
        let rto = self.rto();
        let due: Vec<u64> = self
            .unacked
            .iter()
            .filter(|(_, sent)| !sent.sacked && now.saturating_duration_since(sent.timer) >= rto)
            .map(|(seq, _)| *seq)
            .collect();
        let Some(first) = due.first().copied() else {
            return;
        };
        self.loss_event(first);
        let budget = self.window().max(2);
        for (index, seq) in due.into_iter().enumerate() {
            if index < budget {
                self.retransmit(seq, now);
            } else if let Some(sent) = self.unacked.get_mut(&seq) {
                // Paced: the rest go once these are through.
                sent.timer = now;
            }
        }
        self.rto_backoff = (self.rto_backoff * 2).min(64);
    }

    fn retransmit(&mut self, seq: u64, now: Instant) {
        let (Some(cid), Some(path)) = (self.peer_cid, self.selected.clone()) else {
            return;
        };
        let ack = self.ack_info();
        let Some(sent) = self.unacked.get_mut(&seq) else {
            return;
        };
        let tx = self.next_tx;
        self.next_tx += 1;
        let bytes = Packet::Reliable {
            cid,
            seq,
            tx,
            ack,
            frames: sent.frames.clone(),
        }
        .encode();
        let old_path = std::mem::replace(&mut sent.path, path.clone());
        sent.timer = now;
        sent.tx = tx;
        self.tx_sent.insert(tx, now);
        if let Some(state) = self.paths.get_mut(&old_path) {
            state.lost += 1;
        }
        self.lost += 1;
        self.ack_pending = false;
        self.emit(&path, bytes, now);
    }

    // --- Receiving --------------------------------------------------------

    /// A packet for this connection arrived on `path`.
    pub fn on_packet(&mut self, packet: Packet, path: &PathKey, size: usize, now: Instant) {
        if let Packet::Close { from, .. } = &packet
            && self.peer_cid.is_some_and(|peer| peer != *from)
        {
            return;
        }
        if self.phase == Phase::Closed {
            if !matches!(packet, Packet::Close { .. })
                && let Some((path, bytes)) = self.repeat_close(now)
            {
                self.emit(&path, bytes, now);
            }
            return;
        }
        self.heard(path, size, now);
        if self.phase != Phase::Established {
            if let Packet::Close {
                application,
                code,
                reason,
                ..
            } = packet
            {
                self.on_close(application, code, reason, now);
            }
            return;
        }
        match packet {
            Packet::Reliable {
                seq,
                tx,
                ack,
                frames,
                ..
            } => {
                self.recv_largest_tx = Some(self.recv_largest_tx.map_or(tx, |x| x.max(tx)));
                self.on_ack(&ack, now);
                self.on_reliable(seq, frames);
            }
            Packet::Ack { ack, .. } => self.on_ack(&ack, now),
            Packet::Ping { nonce, .. } => {
                if let Some(cid) = self.peer_cid {
                    self.emit(path, Packet::Pong { cid, nonce }.encode(), now);
                }
            }
            Packet::Pong { nonce, .. } => {
                if let Some(state) = self.paths.get_mut(path)
                    && let Some((expected, sent_at)) = state.probe
                    && expected == nonce
                {
                    state.rtt = Some(now.saturating_duration_since(sent_at));
                    state.probe = None;
                }
            }
            Packet::Datagram { data, .. } => {
                if self.datagrams.len() == DATAGRAM_QUEUE {
                    self.datagrams.pop_front();
                }
                self.datagrams.push_back(data);
                self.wake();
            }
            Packet::Close {
                application,
                code,
                reason,
                ..
            } => self.on_close(application, code, reason, now),
            Packet::Hello(_)
            | Packet::HelloReply(_)
            | Packet::Confirm { .. }
            | Packet::Refuse { .. } => {}
        }
        self.select_path(now);
        self.flush(now);
    }

    fn on_close(&mut self, application: bool, code: u64, reason: Vec<u8>, now: Instant) {
        let closed = if application {
            CloseReason::ApplicationClosed { code, reason }
        } else {
            CloseReason::ConnectionClosed { code, reason }
        };
        let error = match self.phase {
            Phase::Dialing | Phase::Accepting | Phase::Incoming => Some(ConnectError::handshake(
                format!("the peer closed the connection: {closed}"),
                Some(closed.clone()),
            )),
            Phase::Established | Phase::Closed => None,
        };
        self.set_closed(closed, error, now);
    }

    fn on_reliable(&mut self, seq: u64, frames: Vec<u8>) {
        self.ack_pending = true;
        if seq < self.recv_next
            || seq >= self.recv_next + RECV_LIMIT
            || self.recv_buffer.contains_key(&seq)
        {
            return;
        }
        if seq != self.recv_next {
            self.recv_buffer.insert(seq, frames);
            return;
        }
        self.process_frames(&frames);
        self.recv_next += 1;
        while let Some(frames) = self.recv_buffer.remove(&self.recv_next) {
            self.process_frames(&frames);
            self.recv_next += 1;
        }
    }

    const fn local_bit(&self) -> u64 {
        if self.is_server { 1 } else { 0 }
    }

    fn stream_for_frame(&mut self, id: u64) -> Option<&mut Stream> {
        if !self.streams.contains_key(&id) {
            if id & 1 == self.local_bit() || !self.peer_seen.insert(id) {
                return None;
            }
            let send_max = u64::from(self.peer_params.map_or(DEFAULT_WINDOW, |x| x.window));
            let recv_max = u64::from(self.local.params.window);
            self.streams
                .insert(id, Stream::new(send_max, recv_max, Origin::Peer));
            self.accept_queue.push_back(id);
        }
        self.streams.get_mut(&id)
    }

    fn process_frames(&mut self, bytes: &[u8]) {
        let Some(frames) = Frame::decode_all(bytes) else {
            log::warn!("connection {}: undecodable frames dropped", self.cid);
            return;
        };
        for frame in frames {
            match frame {
                Frame::Stream {
                    id,
                    offset,
                    fin,
                    data,
                } => {
                    let Some(stream) = self.stream_for_frame(id) else {
                        continue;
                    };
                    let end = offset + data.len() as u64;
                    if !stream.recv_stopped
                        && stream.recv_reset.is_none()
                        && end > stream.recv_received
                    {
                        #[allow(clippy::cast_possible_truncation)]
                        // bounded by the frame's length
                        let skip = stream.recv_received.saturating_sub(offset) as usize;
                        stream.recv_buf.extend(&data[skip.min(data.len())..]);
                    }
                    stream.recv_received = stream.recv_received.max(end);
                    if fin {
                        stream.recv_fin = true;
                    }
                }
                Frame::ResetStream { id, code } => {
                    if let Some(stream) = self.stream_for_frame(id)
                        && stream.recv_reset.is_none()
                        && !(stream.recv_fin && stream.recv_buf.is_empty())
                    {
                        stream.recv_reset = Some(code);
                        stream.recv_buf.clear();
                    }
                }
                Frame::StopSending { id, code } => {
                    let reset = if let Some(stream) = self.streams.get_mut(&id)
                        && stream.peer_stopped.is_none()
                    {
                        stream.peer_stopped = Some(code);
                        stream.send_buf.clear();
                        stream.reset_sent.is_none() && stream.fin != Fin::Acked
                    } else {
                        false
                    };
                    if reset {
                        self.control.push_back(Frame::ResetStream { id, code });
                    }
                }
                Frame::MaxStreamData { id, max } => {
                    if let Some(stream) = self.streams.get_mut(&id) {
                        stream.send_max = stream.send_max.max(max);
                    }
                }
                Frame::MaxStreams { max } => {
                    self.peer_max_streams = self.peer_max_streams.max(max);
                }
            }
        }
        self.wake();
    }

    // --- Sending ----------------------------------------------------------

    /// Send what can be sent: control frames, stream data within the
    /// congestion window, and a pending acknowledgement.
    pub fn flush(&mut self, now: Instant) {
        self.maintain_streams();
        if self.phase != Phase::Established {
            return;
        }
        let (Some(cid), Some(path)) = (self.peer_cid, self.selected.clone()) else {
            return;
        };
        while self.in_flight < self.window() {
            let (frames, fins) = self.build_frames();
            if frames.is_empty() {
                break;
            }
            let seq = self.next_seq;
            self.next_seq += 1;
            let bytes = Packet::Reliable {
                cid,
                seq,
                tx: self.next_tx,
                ack: self.ack_info(),
                frames: frames.clone(),
            }
            .encode();
            self.ack_pending = false;
            self.emit(&path, bytes, now);
            self.unacked.insert(
                seq,
                Sent {
                    frames,
                    timer: now,
                    tx: self.next_tx,
                    path: path.clone(),
                    sacked: false,
                    fins,
                },
            );
            self.tx_sent.insert(self.next_tx, now);
            self.next_tx += 1;
            self.in_flight += 1;
        }
        if self.ack_pending {
            self.ack_pending = false;
            let bytes = Packet::Ack {
                cid,
                ack: self.ack_info(),
            }
            .encode();
            self.emit(&path, bytes, now);
        }
    }

    fn build_frames(&mut self) -> (Vec<u8>, Vec<u64>) {
        let mut buf = vec![];
        let mut fins = vec![];
        while buf.len() + CONTROL_FRAME_MAX <= MAX_PACKET
            && let Some(frame) = self.control.pop_front()
        {
            frame.encode_into(&mut buf);
        }
        let mut ids: Vec<u64> = self
            .streams
            .iter()
            .filter(|(_, stream)| stream.sendable())
            .map(|(id, _)| *id)
            .collect();
        let split = ids.partition_point(|id| *id <= self.rr_cursor);
        ids.rotate_left(split);
        let mut drained = false;
        for id in ids {
            let room = MAX_PACKET.saturating_sub(buf.len());
            if room <= STREAM_FRAME_OVERHEAD {
                break;
            }
            let Some(stream) = self.streams.get_mut(&id) else {
                continue;
            };
            let credit =
                usize::try_from(stream.send_max - stream.send_offset).unwrap_or(usize::MAX);
            let count = stream
                .send_buf
                .len()
                .min(credit)
                .min(room - STREAM_FRAME_OVERHEAD);
            let fin = stream.fin == Fin::Requested && count == stream.send_buf.len();
            if count == 0 && !fin {
                continue;
            }
            let data: Vec<u8> = stream.send_buf.drain(..count).collect();
            Frame::Stream {
                id,
                offset: stream.send_offset,
                fin,
                data,
            }
            .encode_into(&mut buf);
            stream.send_offset += count as u64;
            if fin {
                stream.fin = Fin::Sent;
                fins.push(id);
            }
            drained = true;
            self.rr_cursor = id;
        }
        if drained {
            self.wake();
        }
        (buf, fins)
    }

    /// Give back stream credit for finished peer streams, and forget streams
    /// that are over on both sides and have no handles.
    fn maintain_streams(&mut self) {
        let mut credit = 0;
        let mut remove = vec![];
        for (id, stream) in &mut self.streams {
            if stream.send_done() && stream.recv_done() {
                if stream.origin == Origin::Peer {
                    stream.origin = Origin::PeerCredited;
                    credit += 1;
                }
                if stream.handles == 0 {
                    remove.push(*id);
                }
            }
        }
        for id in remove {
            self.streams.remove(&id);
        }
        if credit > 0 {
            self.local_max_streams += credit;
            self.control.push_back(Frame::MaxStreams {
                max: self.local_max_streams,
            });
        }
    }

    // --- Application operations -------------------------------------------

    fn lost(&self) -> StreamError {
        StreamError::ConnectionLost(
            self.close_reason
                .clone()
                .unwrap_or(CloseReason::LocallyClosed),
        )
    }

    /// Open a stream, if the peer allows another.
    ///
    /// # Errors
    ///
    /// * The connection closed
    pub fn try_open(&mut self) -> Result<Option<u64>, CloseReason> {
        if let Some(reason) = &self.close_reason {
            return Err(reason.clone());
        }
        if self.next_local_stream >= self.peer_max_streams {
            return Ok(None);
        }
        let id = self.next_local_stream * 2 + self.local_bit();
        self.next_local_stream += 1;
        let send_max = u64::from(self.peer_params.map_or(DEFAULT_WINDOW, |x| x.window));
        let recv_max = u64::from(self.local.params.window);
        self.streams
            .insert(id, Stream::new(send_max, recv_max, Origin::Local));
        Ok(Some(id))
    }

    /// The next stream the peer opened, if any.
    ///
    /// # Errors
    ///
    /// * The connection closed
    pub fn try_accept(&mut self) -> Result<Option<u64>, CloseReason> {
        if let Some(reason) = &self.close_reason {
            return Err(reason.clone());
        }
        Ok(self.accept_queue.pop_front())
    }

    /// Write to a stream: how much was taken, or `None` to wait.
    ///
    /// # Errors
    ///
    /// * The stream or connection is over
    pub fn write(&mut self, id: u64, data: &[u8]) -> Result<Option<usize>, StreamError> {
        if self.close_reason.is_some() {
            return Err(self.lost());
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return Err(StreamError::ClosedStream);
        };
        if let Some(code) = stream.peer_stopped {
            return Err(StreamError::Stopped { code });
        }
        if stream.fin != Fin::Open || stream.reset_sent.is_some() {
            return Err(StreamError::ClosedStream);
        }
        let room = SEND_BUFFER.saturating_sub(stream.send_buf.len());
        if room == 0 {
            return Ok(None);
        }
        let count = room.min(data.len());
        stream.send_buf.extend(&data[..count]);
        Ok(Some(count))
    }

    /// Finish a stream.
    ///
    /// # Errors
    ///
    /// * The stream was already finished or reset, or the connection closed
    pub fn finish(&mut self, id: u64) -> Result<(), StreamError> {
        if self.close_reason.is_some() {
            return Err(self.lost());
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return Err(StreamError::ClosedStream);
        };
        if stream.fin != Fin::Open || stream.reset_sent.is_some() {
            return Err(StreamError::ClosedStream);
        }
        stream.fin = Fin::Requested;
        Ok(())
    }

    /// Reset a stream with `code`.
    ///
    /// # Errors
    ///
    /// * The stream was already finished or reset, or the connection closed
    pub fn reset(&mut self, id: u64, code: u64) -> Result<(), StreamError> {
        if self.close_reason.is_some() {
            return Err(self.lost());
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return Err(StreamError::ClosedStream);
        };
        if stream.fin != Fin::Open || stream.reset_sent.is_some() {
            return Err(StreamError::ClosedStream);
        }
        stream.reset_sent = Some(code);
        stream.send_buf.clear();
        if stream.peer_stopped.is_none() {
            self.control.push_back(Frame::ResetStream { id, code });
        }
        Ok(())
    }

    /// Whether the peer stopped the stream (`Some(code)`) or has
    /// everything (`None`); pending until one of them.
    ///
    /// # Errors
    ///
    /// * The connection closed first
    pub fn stopped(&self, id: u64) -> Poll<Result<Option<u64>, CloseReason>> {
        let stream = self.streams.get(&id);
        if let Some(code) = stream.and_then(|x| x.peer_stopped) {
            return Poll::Ready(Ok(Some(code)));
        }
        if stream.is_none_or(|x| x.fin == Fin::Acked || x.reset_sent.is_some()) {
            return Poll::Ready(Ok(None));
        }
        if let Some(reason) = &self.close_reason {
            return Poll::Ready(Err(reason.clone()));
        }
        Poll::Pending
    }

    /// Read from a stream into `buf`: how much was read (`0` at its end), or
    /// `None` to wait.
    ///
    /// # Errors
    ///
    /// * The peer reset the stream, this side stopped it, or the connection closed
    pub fn read(&mut self, id: u64, buf: &mut [u8]) -> Result<Option<usize>, StreamError> {
        let window = u64::from(self.local.params.window);
        let Some(stream) = self.streams.get_mut(&id) else {
            return Err(StreamError::ClosedStream);
        };
        if buf.is_empty() {
            return Ok(Some(0));
        }
        if !stream.recv_buf.is_empty() {
            let count = buf.len().min(stream.recv_buf.len());
            for (slot, byte) in buf.iter_mut().zip(stream.recv_buf.drain(..count)) {
                *slot = byte;
            }
            stream.recv_consumed += count as u64;
            if !stream.recv_fin && stream.recv_max - stream.recv_consumed < window / 2 {
                stream.recv_max = stream.recv_consumed + window;
                let max = stream.recv_max;
                self.control.push_back(Frame::MaxStreamData { id, max });
            }
            return Ok(Some(count));
        }
        if let Some(code) = stream.recv_reset {
            return Err(StreamError::Reset { code });
        }
        if stream.recv_stopped {
            return Err(StreamError::ClosedStream);
        }
        if stream.recv_fin {
            return Ok(Some(0));
        }
        if self.close_reason.is_some() {
            return Err(self.lost());
        }
        Ok(None)
    }

    /// Stop reading a stream with `code`.
    ///
    /// # Errors
    ///
    /// * The stream was already stopped or finished
    pub fn stop(&mut self, id: u64, code: u64) -> Result<(), StreamError> {
        let Some(stream) = self.streams.get_mut(&id) else {
            return Err(StreamError::ClosedStream);
        };
        if stream.recv_stopped || (stream.recv_fin && stream.recv_buf.is_empty()) {
            return Err(StreamError::ClosedStream);
        }
        stream.recv_stopped = true;
        stream.recv_buf.clear();
        if self.phase == Phase::Established && stream.recv_reset.is_none() {
            self.control.push_back(Frame::StopSending { id, code });
        }
        Ok(())
    }

    /// A stream's send half was dropped: finish it unless it is over.
    pub fn drop_send(&mut self, id: u64) {
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.handles = stream.handles.saturating_sub(1);
            if stream.fin == Fin::Open
                && stream.reset_sent.is_none()
                && stream.peer_stopped.is_none()
            {
                stream.fin = Fin::Requested;
            }
        }
    }

    /// A stream's receive half was dropped: stop it unless it is over.
    pub fn drop_recv(&mut self, id: u64) {
        let stop = self.streams.get_mut(&id).is_some_and(|stream| {
            stream.handles = stream.handles.saturating_sub(1);
            !stream.recv_done()
        });
        if stop {
            let _ = self.stop(id, 0);
        }
    }

    // --- Datagrams --------------------------------------------------------

    /// The largest datagram it carries, if it carries any.
    #[must_use]
    pub fn max_datagram_size(&self) -> Option<usize> {
        let peer = self.peer_params.is_some_and(|x| x.datagrams);
        (self.local.params.datagrams && peer && self.phase != Phase::Closed).then_some(MAX_DATAGRAM)
    }

    /// Send a datagram.
    ///
    /// # Errors
    ///
    /// * See [`crate::Connection::send_datagram`]
    pub fn send_datagram(&mut self, data: Vec<u8>, now: Instant) -> Result<(), DatagramError> {
        if let Some(reason) = &self.close_reason {
            return Err(DatagramError::Closed(reason.clone()));
        }
        let Some(limit) = self.max_datagram_size() else {
            return Err(DatagramError::Unsupported);
        };
        if data.len() > limit {
            return Err(DatagramError::TooLarge {
                size: data.len(),
                limit,
            });
        }
        if let (Some(cid), Some(path)) = (self.peer_cid, self.selected.clone()) {
            self.emit(&path, Packet::Datagram { cid, data }.encode(), now);
        }
        Ok(())
    }

    /// The next datagram, or `None` to wait.
    ///
    /// # Errors
    ///
    /// * See [`crate::Connection::read_datagram`]
    pub fn read_datagram(&mut self) -> Result<Option<Vec<u8>>, DatagramError> {
        if let Some(reason) = &self.close_reason {
            return Err(DatagramError::Closed(reason.clone()));
        }
        if !self.local.params.datagrams || self.peer_params.is_some_and(|x| !x.datagrams) {
            return Err(DatagramError::Unsupported);
        }
        Ok(self.datagrams.pop_front())
    }

    /// Whether the connection has nothing left that needs it to exist
    /// besides its handles.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        matches!(self.phase, Phase::Closed)
    }
}
