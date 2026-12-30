//! One connection: packets in, events out, packets to send out.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::buffer::{Receiving, Sending};
use crate::crypto::{Handshake, Initial, Keys, PacketKey, Pair, Side, TAG};
use crate::error::Code;
use crate::frame::{Frame, RESET_TOKEN};
use crate::packet::{self, ConnectionId, Fields, Header, Kind, SAMPLE, Written};
use crate::params::Parameters;
use crate::ranges::Ranges;
use crate::recovery::{Congestion, Flight, Pacer, Record, Rtt, Sent};
use crate::streams::{StreamEvent, Streams, Windows};
use crate::varint::Reader;

/// The length of the connection IDs made here.
pub const CID: usize = 8;
/// What every path has to carry (RFC 9000 section 14).
pub const MIN_DATAGRAM: usize = 1200;
/// The largest datagram taken.
pub const MAX_DATAGRAM: usize = 1500;
/// Handshake bytes that may wait for ones before them.
const MAX_CRYPTO: u64 = 64 * 1024;
/// Packets kept until there are keys for them.
const MAX_EARLY: usize = 10;
/// Ranges of packets that are acknowledged at once.
const MAX_ACK_RANGES: usize = 32;
/// Ranges of packets that are told from duplicates.
const MAX_SEEN_RANGES: usize = 128;
/// Connection IDs each side has.
const ACTIVE_IDS: usize = 2;
/// Connection IDs that may wait to be given back.
const MAX_RETIRED: usize = 32;
const MAX_ACK_DELAY: Duration = Duration::from_millis(25);
const ACK_DELAY_EXPONENT: u8 = 3;
/// The transport's code for an error of the application before the handshake is done.
const APPLICATION_ERROR: u64 = 0x0c;

/// Fills a buffer with random bytes.
pub type Random = Arc<dyn Fn(&mut [u8]) + Send + Sync>;

/// How connections behave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// End the connection after this long without a packet. Never, if it is zero.
    pub max_idle: Duration,
    /// Send something after this long without a packet, so that the connection stays.
    pub keep_alive: Option<Duration>,
    /// Give up if the handshake takes longer.
    pub handshake_timeout: Duration,
    /// Bytes the peer may send on all streams before they are read.
    pub receive_window: u64,
    /// Bytes the peer may send on one stream before they are read.
    pub stream_receive_window: u64,
    /// Bytes that may be written before the peer has them.
    pub send_window: u64,
    /// Streams in both directions that the peer may have open.
    pub max_streams_both: u64,
    /// Streams in one direction that the peer may have open.
    pub max_streams_one: u64,
    /// What a round trip is thought to take until one is measured.
    pub initial_rtt: Duration,
    /// The largest datagram to try. Those larger than 1200 bytes are only right if the socket
    /// does not have them taken apart on the way.
    pub max_datagram: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_idle: Duration::from_secs(30),
            keep_alive: None,
            handshake_timeout: Duration::from_secs(10),
            receive_window: 8 << 20,
            stream_receive_window: 2 << 20,
            send_window: 4 << 20,
            max_streams_both: 100,
            max_streams_one: 100,
            initial_rtt: Duration::from_millis(333),
            max_datagram: MIN_DATAGRAM,
        }
    }
}

impl Config {
    const fn windows(&self) -> Windows {
        Windows {
            connection: self.receive_window,
            stream: self.stream_receive_window,
            send: self.send_window,
            both: self.max_streams_both,
            one: self.max_streams_one,
        }
    }
}

/// Why a connection ended.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Closed {
    /// It was closed here.
    #[error("closed")]
    Here,
    /// The peer's application closed it.
    #[error("the peer closed the connection with code {code}: {}", String::from_utf8_lossy(.reason))]
    ByPeer {
        /// The application's code.
        code: u64,
        /// What it said.
        reason: Vec<u8>,
    },
    /// The peer's transport ended it.
    #[error("the peer ended the connection with error {code:#x}: {}", String::from_utf8_lossy(.reason))]
    Refused {
        /// The code (RFC 9000 section 20.1). From 0x100 on, it is a TLS alert.
        code: u64,
        /// What it said.
        reason: Vec<u8>,
    },
    /// The peer did what is not allowed, or its handshake was not accepted.
    #[error("{reason} (error {:#x})", .code.number())]
    Failed {
        /// What the peer was told.
        code: Code,
        /// What was wrong.
        reason: String,
    },
    /// Nothing came for too long.
    #[error("the connection timed out")]
    TimedOut,
    /// The peer does not know the connection any more.
    #[error("the peer lost the connection")]
    Reset,
    /// The peer does not speak QUIC version 1.
    #[error("the peer speaks no known version of QUIC")]
    Version,
}

/// What happened to a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The handshake is complete.
    Connected,
    /// Something about a stream.
    Stream(StreamEvent),
    /// It ended. No other event follows.
    Closed(Closed),
}

/// Measurements of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// A round trip.
    pub rtt: Duration,
    /// Bytes that may be under way.
    pub window: u64,
    /// The largest datagram sent.
    pub datagram: usize,
    /// Packets sent.
    pub sent: u64,
    /// Packets taken for lost.
    pub lost: u64,
    /// Packets received.
    pub received: u64,
}

/// A connection ID that this side now has or no longer has.
pub enum IdChange {
    Added(ConnectionId),
    Removed(ConnectionId),
}

#[derive(Default)]
struct Acks {
    /// What to acknowledge.
    received: Ranges,
    /// The largest, and when it came.
    largest: Option<(u64, Instant)>,
    /// When an acknowledgement is due.
    due: Option<Instant>,
    /// Whether it is now.
    now: bool,
    /// How many packets wait for it.
    waiting: u32,
    /// Packets that were seen; all below the first range were, or are too old.
    seen: Ranges,
}

impl Acks {
    fn is_known(&self, number: u64) -> bool {
        self.seen.contains(number)
            || self.seen.len() >= MAX_SEEN_RANGES
                && self.seen.first().is_some_and(|first| number < first.start)
    }

    fn add(&mut self, now: Instant, number: u64, elicits: bool, at_once: bool) {
        for (ranges, most) in [
            (&mut self.received, MAX_ACK_RANGES),
            (&mut self.seen, MAX_SEEN_RANGES),
        ] {
            ranges.insert(number..number + 1);
            if ranges.len() > most {
                ranges.pop_first();
            }
        }
        let next = self.largest.map_or(0, |(largest, _)| largest + 1);
        if number >= next {
            self.largest = Some((number, now));
        }
        if elicits {
            self.waiting += 1;
            self.now |= at_once || self.waiting >= 2 || number != next;
            self.due.get_or_insert(now + MAX_ACK_DELAY);
        }
    }

    const fn sent(&mut self) {
        self.now = false;
        self.due = None;
        self.waiting = 0;
    }
}

#[derive(Default)]
struct Space {
    keys: Option<Keys>,
    /// Whether the keys were thrown away.
    is_over: bool,
    outgoing: Sending,
    incoming: Receiving,
    acks: Acks,
    next: u64,
    flight: Flight,
    /// Packets to send whatever the congestion window says, to get an answer.
    probes: u8,
}

/// Application keys that follow or precede the current ones.
struct Phases {
    bit: bool,
    next: Pair<dyn PacketKey>,
    /// What still opens packets sent before the last update, and until when.
    previous: Option<(Box<dyn PacketKey>, Instant)>,
    /// The first packet received with the current keys (the lowest number).
    first_received: Option<u64>,
    /// The first packet sent with them.
    first_sent: u64,
    /// How many were.
    sealed: u64,
}

struct Mtu {
    current: usize,
    /// The largest that may still work.
    most: usize,
    /// What is being tried, and how often it was lost.
    trying: Option<usize>,
    losses: u8,
    is_in_flight: bool,
}

impl Mtu {
    const fn new(most: usize) -> Self {
        Self {
            current: MIN_DATAGRAM,
            most,
            trying: if most > MIN_DATAGRAM {
                Some(most)
            } else {
                None
            },
            losses: 0,
            is_in_flight: false,
        }
    }

    const fn next(&mut self) {
        self.losses = 0;
        // (Closer than this is close enough.)
        self.trying = if self.most - self.current > 16 {
            Some((self.most + self.current).div_ceil(2))
        } else {
            None
        };
    }

    const fn succeeded(&mut self, size: usize) {
        self.is_in_flight = false;
        if size > self.current && size <= self.most {
            self.current = size;
            self.next();
        }
    }

    const fn failed(&mut self) {
        self.is_in_flight = false;
        self.losses += 1;
        if let Some(size) = self.trying
            && self.losses >= 2
        {
            self.most = size - 1;
            self.next();
        }
    }

    /// Larger datagrams stopped arriving.
    const fn collapse(&mut self) {
        self.current = MIN_DATAGRAM;
        self.most = MIN_DATAGRAM;
        self.trying = None;
    }
}

enum State {
    Alive,
    /// Closed here: the peer is told, again if it keeps sending.
    Closing {
        until: Instant,
        code: u64,
        is_application: bool,
        reason: Vec<u8>,
        /// Whether to tell it now.
        tell: bool,
        /// Packets that came since, and how many of them have it told again.
        heard: u32,
        next: u32,
    },
    /// Closed by the peer: nothing is sent.
    Draining {
        until: Instant,
    },
    Over,
}

/// What a client keeps for a Retry.
struct Fresh {
    initial: Arc<dyn Initial>,
    token: Vec<u8>,
    /// The ID the first packets were sent to.
    first: ConnectionId,
    /// What a Retry packet was from.
    retry: Option<ConnectionId>,
    /// Whether the peer sent a packet, which says what it calls itself.
    is_answered: bool,
}

/// Whom a server's connection is with, as its first packet said.
pub struct Accepted {
    /// The ID that packet was sent to.
    pub first: ConnectionId,
    /// The ID the client's very first packet was sent to, before a Retry.
    pub original: ConnectionId,
    /// Who it was from.
    pub peer: ConnectionId,
    /// Whether a token proved that the client is where it says.
    pub is_validated: bool,
}

/// Makes a server's connection IDs known again after it forgot them.
pub type ResetTokens = Arc<dyn Fn(&ConnectionId) -> [u8; RESET_TOKEN] + Send + Sync>;

/// Whether the peer is where it says. Until that is certain, it is sent three times what it sent
/// at most (RFC 9000 section 8).
#[derive(Default)]
struct Reach {
    is_certain: bool,
    received: u64,
    sent: u64,
}

/// How far the handshake is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Begun,
    /// It is complete here.
    Complete,
    /// It is known to be complete at the peer as well.
    Confirmed,
}

pub struct Connection {
    pub remote: SocketAddr,
    side: Side,
    config: Arc<Config>,
    random: Random,
    reset_tokens: ResetTokens,
    handshake: Option<Box<dyn Handshake>>,
    /// The space the handshake writes to.
    writes_to: usize,
    fresh: Fresh,
    state: State,
    spaces: [Space; 3],
    phases: Option<Phases>,
    stage: Stage,
    pub streams: Streams,
    events: VecDeque<Event>,
    rtt: Rtt,
    congestion: Congestion,
    pacer: Pacer,
    pace_until: Option<Instant>,
    /// Probe timeouts since something arrived.
    timeouts: u32,
    mtu: Mtu,
    started: Instant,
    /// When a packet last arrived, or was sent after one had.
    active: Instant,
    has_sent_since: bool,
    last_sent: Instant,
    peer: Option<Parameters>,
    /// Packets that no key opened.
    unopened: u64,
    early: Vec<(Kind, usize, Vec<u8>)>,
    reach: Reach,
    // Connection IDs of this side.
    ids: BTreeMap<u64, ConnectionId>,
    next_id: u64,
    announce: BTreeSet<u64>,
    pub id_changes: Vec<IdChange>,
    // Those of the peer.
    to: ConnectionId,
    to_sequence: u64,
    to_token: Option<[u8; RESET_TOKEN]>,
    spares: BTreeMap<u64, (ConnectionId, [u8; RESET_TOKEN])>,
    retired_before: u64,
    retire: BTreeSet<u64>,
    /// Challenges to answer.
    responses: VecDeque<[u8; 8]>,
    tell_done: bool,
    ping: bool,
    /// A packet number that was not used, and the next not to use.
    skipped: Option<u64>,
    skip_at: u64,
    counts: (u64, u64, u64),
}

const INITIAL: usize = 0;
const HANDSHAKE: usize = 1;
const DATA: usize = 2;
const KINDS: [Kind; 3] = [Kind::Initial, Kind::Handshake, Kind::OneRtt];

/// A packet that is written and not sealed.
struct Draft {
    space: usize,
    number: u64,
    written: Written,
    records: Vec<Record>,
    elicits: bool,
}

/// What ends the connection from here.
struct Fault(Code, String);

impl Fault {
    fn new(code: Code, what: &str) -> Self {
        Self(code, what.to_owned())
    }
}

impl From<Code> for Fault {
    fn from(code: Code) -> Self {
        let what = match code {
            Code::FrameEncoding => "a malformed frame",
            Code::FlowControl => "more data than was allowed",
            Code::StreamLimit => "more streams than were allowed",
            Code::StreamState => "a frame for a stream that cannot have it",
            Code::FinalSize => "a stream that ends elsewhere than it said",
            Code::TransportParameter => "wrong transport parameters",
            Code::Internal => "too many pieces of a stream",
            _ => "a violation of the protocol",
        };
        Self::new(code, what)
    }
}

/// What every connection is given.
pub struct Setup {
    pub now: Instant,
    pub remote: SocketAddr,
    pub config: Arc<Config>,
    pub random: Random,
    pub reset_tokens: ResetTokens,
    pub initial: Arc<dyn Initial>,
}

impl Setup {
    fn id(&self) -> ConnectionId {
        random_id(&self.random)
    }
}

fn random_id(random: &Random) -> ConnectionId {
    let mut bytes = [0; CID];
    random(&mut bytes);
    ConnectionId::new(&bytes).expect("shorter than the longest")
}

fn encode(parameters: &Parameters) -> Vec<u8> {
    let mut out = Vec::new();
    parameters.put(&mut out);
    out
}

fn parameters(config: &Config, source: ConnectionId) -> Parameters {
    Parameters {
        max_idle_timeout: config.max_idle,
        max_udp_payload: MAX_DATAGRAM as u64,
        max_data: config.receive_window,
        max_stream_data_local: config.stream_receive_window,
        max_stream_data_remote: config.stream_receive_window,
        max_stream_data_one: config.stream_receive_window,
        max_streams_both: config.max_streams_both,
        max_streams_one: config.max_streams_one,
        ack_delay_exponent: ACK_DELAY_EXPONENT,
        max_ack_delay: MAX_ACK_DELAY,
        no_migration: true,
        active_ids: ACTIVE_IDS as u64,
        initial_source: Some(source),
        ..Parameters::default()
    }
}

impl Connection {
    /// Begin a connection to a server. `start` begins its handshake with these parameters.
    pub fn connect(
        setup: Setup,
        start: impl FnOnce(Vec<u8>) -> Result<Box<dyn Handshake>, String>,
    ) -> Result<Self, String> {
        let (id, first) = (setup.id(), setup.id());
        let handshake = start(encode(&parameters(&setup.config, id)))?;
        let mut connection = Self::new(setup, Side::Client, id, first, handshake);
        connection.reach.is_certain = true;
        if let Err(Fault(_, what)) = connection.write_handshake() {
            return Err(what);
        }
        Ok(connection)
    }

    /// Begin a connection with a client.
    pub fn accept(
        setup: Setup,
        accepted: &Accepted,
        start: impl FnOnce(Vec<u8>) -> Result<Box<dyn Handshake>, String>,
    ) -> Result<Self, String> {
        let id = setup.id();
        let is_retried = accepted.first != accepted.original;
        let handshake = start(encode(&Parameters {
            original_destination: Some(accepted.original),
            retry_source: is_retried.then_some(accepted.first),
            reset_token: Some((setup.reset_tokens)(&id)),
            ..parameters(&setup.config, id)
        }))?;
        let mut connection = Self::new(setup, Side::Server, id, accepted.first, handshake);
        connection.reach.is_certain = accepted.is_validated;
        connection.to = accepted.peer;
        connection.fresh.is_answered = true;
        connection.id_changes.push(IdChange::Added(accepted.first));
        Ok(connection)
    }

    fn new(
        setup: Setup,
        side: Side,
        id: ConnectionId,
        first: ConnectionId,
        handshake: Box<dyn Handshake>,
    ) -> Self {
        let Setup {
            now,
            remote,
            config,
            random,
            reset_tokens,
            initial,
        } = setup;
        let mut spaces: [Space; 3] = Default::default();
        spaces[INITIAL].keys = Some(initial.initial_keys(&first, side));
        let mut skip = [0];
        random(&mut skip);
        Self {
            remote,
            side,
            handshake: Some(handshake),
            writes_to: INITIAL,
            fresh: Fresh {
                initial,
                token: Vec::new(),
                first,
                retry: None,
                is_answered: false,
            },
            state: State::Alive,
            spaces,
            phases: None,
            stage: Stage::Begun,
            streams: Streams::new(side, config.windows()),
            events: VecDeque::new(),
            rtt: Rtt::new(config.initial_rtt),
            congestion: Congestion::new(MIN_DATAGRAM as u64),
            pacer: Pacer::new(now),
            pace_until: None,
            timeouts: 0,
            mtu: Mtu::new(config.max_datagram.clamp(MIN_DATAGRAM, MAX_DATAGRAM)),
            started: now,
            active: now,
            has_sent_since: false,
            last_sent: now,
            peer: None,
            unopened: 0,
            early: Vec::new(),
            reach: Reach::default(),
            ids: [(0, id)].into(),
            next_id: 1,
            announce: BTreeSet::new(),
            id_changes: vec![IdChange::Added(id)],
            to: first,
            to_sequence: 0,
            to_token: None,
            spares: BTreeMap::new(),
            retired_before: 0,
            retire: BTreeSet::new(),
            responses: VecDeque::new(),
            tell_done: false,
            ping: false,
            skipped: None,
            skip_at: 4 + u64::from(skip[0]),
            counts: (0, 0, 0),
            config,
            random,
            reset_tokens,
        }
    }

    // What others ask.

    pub fn protocol(&self) -> Option<Vec<u8>> {
        self.handshake.as_ref()?.protocol()
    }

    pub fn server_name(&self) -> Option<String> {
        self.handshake.as_ref()?.server_name()
    }

    pub fn certificates(&self) -> Vec<Vec<u8>> {
        self.handshake
            .as_ref()
            .map_or_else(Vec::new, |handshake| handshake.certificates())
    }

    pub const fn is_connected(&self) -> bool {
        !matches!(self.stage, Stage::Begun)
    }

    const fn is_confirmed(&self) -> bool {
        matches!(self.stage, Stage::Confirmed)
    }

    pub const fn is_alive(&self) -> bool {
        matches!(self.state, State::Alive)
    }

    pub const fn is_over(&self) -> bool {
        matches!(self.state, State::Over)
    }

    pub const fn stats(&self) -> Stats {
        Stats {
            rtt: self.rtt.smoothed,
            window: self.congestion.window,
            datagram: self.mtu.current,
            sent: self.counts.0,
            lost: self.counts.1,
            received: self.counts.2,
        }
    }

    pub fn event(&mut self) -> Option<Event> {
        self.events
            .pop_front()
            .or_else(|| self.streams.events.pop_front().map(Event::Stream))
    }

    /// Close the connection with a code of the application.
    pub fn close(&mut self, now: Instant, code: u64, reason: &[u8]) {
        self.end(now, code, true, reason, Closed::Here);
    }

    fn end(&mut self, now: Instant, code: u64, is_application: bool, reason: &[u8], why: Closed) {
        if !self.is_alive() {
            return;
        }
        // (Room for more is not certain in one packet.)
        let reason = reason[..reason.len().min(256)].to_vec();
        self.state = State::Closing {
            until: now + self.drain_time(),
            code,
            is_application,
            reason,
            tell: true,
            heard: 0,
            next: 1,
        };
        self.over(why);
    }

    fn over(&mut self, why: Closed) {
        self.events.clear();
        self.streams.events.clear();
        self.events.push_back(Event::Closed(why));
        self.early.clear();
    }

    fn drain(&mut self, now: Instant, why: Closed) {
        if self.is_alive() {
            self.over(why);
        }
        self.state = State::Draining {
            until: now + self.drain_time(),
        };
    }

    fn fail(&mut self, now: Instant, fault: Fault) {
        let Fault(code, reason) = fault;
        let told = reason.clone().into_bytes();
        let why = Closed::Failed { code, reason };
        self.end(now, code.number(), false, &told, why);
    }

    fn drain_time(&self) -> Duration {
        (self.rtt.probe_timeout() + MAX_ACK_DELAY) * 3
    }

    // Packets that arrive.

    /// Take in a datagram, from the peer's address.
    pub fn receive(&mut self, now: Instant, datagram: &mut [u8]) {
        self.reach.received += datagram.len() as u64;
        match &mut self.state {
            State::Alive => {}
            State::Closing {
                tell, heard, next, ..
            } => {
                *heard += 1;
                if *heard >= *next {
                    *next = next.saturating_mul(2);
                    *tell = true;
                }
                return self.receive_while_closing(now, datagram);
            }
            State::Draining { .. } | State::Over => return,
        }
        if let Err(fault) = self.receive_all(now, datagram) {
            self.fail(now, fault);
        }
    }

    /// The peer may have closed as well.
    fn receive_while_closing(&mut self, now: Instant, datagram: &mut [u8]) {
        let Ok(Header::Numbered {
            kind,
            number_at,
            end,
            ..
        }) = Header::read(datagram, CID)
        else {
            return;
        };
        let packet = &mut datagram[..end];
        if let Ok(Some((_, payload))) = self.open(now, kind, number_at, packet) {
            let mut reader = Reader::new(&packet[payload..end - TAG]);
            while let Ok((_, frame)) = Frame::read(&mut reader) {
                if matches!(frame, Frame::Close { .. }) {
                    self.drain(now, Closed::Here);
                    return;
                }
                if reader.is_empty() {
                    return;
                }
            }
        }
    }

    fn receive_all(&mut self, now: Instant, datagram: &mut [u8]) -> Result<(), Fault> {
        let mut at = 0;
        let mut token = [0; RESET_TOKEN];
        if let Some(last) = datagram.len().checked_sub(RESET_TOKEN) {
            token.copy_from_slice(&datagram[last..]);
        }
        while at < datagram.len() && self.is_alive() {
            let Ok(header) = Header::read(&datagram[at..], CID) else {
                break;
            };
            let (kind, from, number_at, end) = match header {
                Header::Numbered {
                    kind,
                    to,
                    from,
                    number_at,
                    end,
                    ..
                } => {
                    if !self.is_mine(&to) {
                        break;
                    }
                    (kind, from, number_at, end)
                }
                Header::Retry {
                    from, token, tag, ..
                } => {
                    let packet = &datagram[at..datagram.len() - packet::RETRY_TAG];
                    self.receive_retry(now, from, token, tag, packet);
                    return Ok(());
                }
                Header::Versions { versions, .. } => {
                    let has_ours = versions
                        .as_chunks::<4>()
                        .0
                        .contains(&packet::VERSION_1.to_be_bytes());
                    if self.side == Side::Client && !self.fresh.is_answered && !has_ours {
                        self.over(Closed::Version);
                        self.state = State::Over;
                    }
                    return Ok(());
                }
                Header::Unknown { .. } => return Ok(()),
            };
            // (The first packet says which ID the server chose.)
            if kind != Kind::OneRtt
                && self.fresh.is_answered
                && self.to_sequence == 0
                && from != self.to
            {
                break;
            }
            let packet = &mut datagram[at..at + end];
            let is_known = self.receive_packet(now, kind, Some(from), number_at, packet)?;
            if !is_known && kind == Kind::OneRtt && self.was_forgotten(now, &token) {
                return Ok(());
            }
            self.receive_early(now)?;
            at += end;
        }
        Ok(())
    }

    fn is_mine(&self, id: &ConnectionId) -> bool {
        self.ids.values().any(|mine| mine == id)
            || self.side == Side::Server && *id == self.fresh.first && !self.is_confirmed()
    }

    /// The connection is over if `token`, the end of a packet that no key opens, is one that the
    /// peer gave us for that. Returns whether it is.
    pub fn was_forgotten(&mut self, now: Instant, token: &[u8; RESET_TOKEN]) -> bool {
        let is_reset = self.is_alive() && self.is_reset(token);
        if is_reset {
            self.drain(now, Closed::Reset);
        }
        is_reset
    }

    fn is_reset(&self, token: &[u8; RESET_TOKEN]) -> bool {
        // (Not in the time it takes to find the first difference.)
        let same = |known: &[u8; RESET_TOKEN]| {
            known
                .iter()
                .zip(token)
                .fold(0, |differs, (one, other)| differs | (one ^ other))
                == 0
        };
        self.to_token.as_ref().is_some_and(same) | self.spares.values().any(|(_, it)| same(it))
    }

    fn receive_retry(
        &mut self,
        now: Instant,
        from: ConnectionId,
        token: &[u8],
        tag: [u8; packet::RETRY_TAG],
        packet: &[u8],
    ) {
        if self.side == Side::Server
            || self.fresh.is_answered
            || self.fresh.retry.is_some()
            || token.is_empty()
            || self.fresh.initial.retry_tag(&self.fresh.first, packet) != tag
        {
            return;
        }
        self.fresh.retry = Some(from);
        self.fresh.token = token.to_vec();
        self.to = from;
        let space = &mut self.spaces[INITIAL];
        space.keys = Some(self.fresh.initial.initial_keys(&from, Side::Client));
        space.outgoing.restart();
        for (_, sent) in std::mem::take(&mut space.flight.sent) {
            self.congestion.in_flight -= sent.size;
        }
        space.flight = Flight::default();
        self.timeouts = 0;
        self.active = now;
    }

    /// Try the packets that came before their keys once more.
    fn receive_early(&mut self, now: Instant) -> Result<(), Fault> {
        while let Some(at) = self
            .early
            .iter()
            .position(|(kind, ..)| self.can_open(*kind))
        {
            let (kind, number_at, mut packet) = self.early.remove(at);
            self.receive_packet(now, kind, None, number_at, &mut packet)?;
        }
        Ok(())
    }

    /// Whether packets of `kind` can be opened now.
    const fn can_open(&self, kind: Kind) -> bool {
        match kind {
            Kind::Initial => self.spaces[INITIAL].keys.is_some(),
            Kind::Handshake => self.spaces[HANDSHAKE].keys.is_some(),
            // (A server does not know yet to whom it speaks before.)
            Kind::OneRtt => {
                self.spaces[DATA].keys.is_some()
                    && (self.is_connected() || matches!(self.side, Side::Client))
            }
            Kind::ZeroRtt => false,
        }
    }

    /// Take in one packet. Returns whether it was one that the peer sent (or may be).
    fn receive_packet(
        &mut self,
        now: Instant,
        kind: Kind,
        from: Option<ConnectionId>,
        number_at: usize,
        packet: &mut [u8],
    ) -> Result<bool, Fault> {
        let index = match kind {
            Kind::Initial => INITIAL,
            Kind::Handshake => HANDSHAKE,
            Kind::OneRtt => DATA,
            Kind::ZeroRtt => return Ok(true),
        };
        if !self.can_open(kind) {
            if !self.spaces[index].is_over && self.early.len() < MAX_EARLY {
                self.early.push((kind, number_at, packet.to_vec()));
            }
            return Ok(true);
        }
        let Some((number, payload)) = self.open(now, kind, number_at, packet)? else {
            return Ok(false);
        };
        if self.spaces[index].acks.is_known(number) {
            return Ok(true);
        }
        let reserved = if kind == Kind::OneRtt { 0x18 } else { 0x0c };
        if packet[0] & reserved != 0 {
            let what = "reserved bits of a packet are set";
            return Err(Fault::new(Code::ProtocolViolation, what));
        }
        if self.side == Side::Client
            && !self.fresh.is_answered
            && let Some(from) = from
        {
            self.to = from;
            self.fresh.is_answered = true;
        }
        if self.side == Side::Server && kind == Kind::Handshake {
            self.reach.is_certain = true;
            self.discard(INITIAL);
        }
        self.active = now;
        self.has_sent_since = false;
        self.counts.2 += 1;
        let elicits = self.receive_frames(now, index, &packet[payload..packet.len() - TAG])?;
        if !self.spaces[index].is_over {
            let at_once = index != DATA;
            self.spaces[index].acks.add(now, number, elicits, at_once);
        }
        Ok(true)
    }

    /// Remove the protection of a packet. Returns its number and where its payload starts.
    fn open(
        &mut self,
        now: Instant,
        kind: Kind,
        number_at: usize,
        packet: &mut [u8],
    ) -> Result<Option<(u64, usize)>, Fault> {
        let index = match kind {
            Kind::Initial => INITIAL,
            Kind::Handshake => HANDSHAKE,
            Kind::OneRtt => DATA,
            Kind::ZeroRtt => return Ok(None),
        };
        let space = &self.spaces[index];
        let Some(keys) = &space.keys else {
            return Ok(None);
        };
        let sample: [u8; SAMPLE] = packet[number_at + 4..][..SAMPLE]
            .try_into()
            .expect("the slice has this length");
        let (head, rest) = packet.split_at_mut(number_at);
        keys.header
            .remote
            .show(&sample, &mut head[0], &mut rest[..4]);
        let length = usize::from(head[0] & 3) + 1;
        let truncated = rest[..length]
            .iter()
            .fold(0, |number, byte| number << 8 | u64::from(*byte));
        let expected = space.acks.largest.map_or(0, |(largest, _)| largest + 1);
        let number = packet::full_number(truncated, length, expected);
        let payload = number_at + length;
        let phase = head[0] & 4 != 0;
        let (header, body) = packet.split_at_mut(payload);
        let mut is_next = false;
        let key = match &self.phases {
            Some(phases) if kind == Kind::OneRtt && phase != phases.bit => {
                match (&phases.previous, phases.first_received) {
                    (Some((previous, _)), first) if first.is_none_or(|first| number < first) => {
                        previous
                    }
                    (_, Some(_)) => {
                        is_next = true;
                        &phases.next.remote
                    }
                    // (The answer to our update does not come before the update.)
                    (_, None) => return Ok(None),
                }
            }
            _ => &keys.packet.remote,
        };
        if key.open(number, header, body).is_none() {
            let limit = key.open_limit();
            self.unopened += 1;
            if self.unopened >= limit {
                let what = "too many packets that nobody could have sent";
                return Err(Fault::new(Code::AeadLimit, what));
            }
            return Ok(None);
        }
        if is_next {
            self.update_keys(now);
        }
        if kind == Kind::OneRtt
            && let Some(phases) = &mut self.phases
            && phase == phases.bit
        {
            let first = phases.first_received.unwrap_or(number);
            phases.first_received = Some(first.min(number));
        }
        Ok(Some((number, payload)))
    }

    /// Go on with the next application keys.
    fn update_keys(&mut self, now: Instant) {
        let until = now + self.drain_time();
        let (Some(phases), Some(handshake), Some(keys)) = (
            &mut self.phases,
            &mut self.handshake,
            &mut self.spaces[DATA].keys,
        ) else {
            return;
        };
        let next = std::mem::replace(&mut phases.next, handshake.next_keys());
        let current = std::mem::replace(&mut keys.packet, next);
        phases.previous = Some((current.remote, until));
        phases.bit = !phases.bit;
        phases.first_received = None;
        phases.first_sent = self.spaces[DATA].next;
        phases.sealed = 0;
    }

    fn receive_frames(
        &mut self,
        now: Instant,
        index: usize,
        payload: &[u8],
    ) -> Result<bool, Fault> {
        let mut reader = Reader::new(payload);
        if reader.is_empty() {
            let what = "a packet without frames";
            return Err(Fault::new(Code::ProtocolViolation, what));
        }
        let mut elicits = false;
        while !reader.is_empty() && self.is_alive() {
            let (kind, frame) = Frame::read(&mut reader)?;
            if !frame.may_be_in(KINDS[index]) {
                let what = format!("a frame of type {kind:#x} where it may not be");
                return Err(Fault(Code::ProtocolViolation, what));
            }
            elicits |= frame.elicits_ack();
            if !self.streams.receive(&frame)? {
                self.receive_frame(now, index, frame)?;
            }
        }
        Ok(elicits)
    }

    fn receive_frame(&mut self, now: Instant, index: usize, frame: Frame<'_>) -> Result<(), Fault> {
        let violation = |what| Err(Fault::new(Code::ProtocolViolation, what));
        // (An earlier frame of the packet may have ended the handshake.)
        if self.spaces[index].is_over {
            return Ok(());
        }
        match frame {
            Frame::Ack { ranges, delay, .. } => self.receive_ack(now, index, &ranges, delay)?,
            Frame::Crypto { offset, data } => {
                let space = &mut self.spaces[index];
                let end = offset + data.len() as u64;
                if end > space.incoming.position() + MAX_CRYPTO {
                    let what = "more handshake data than is kept";
                    return Err(Fault::new(Code::CryptoBufferExceeded, what));
                }
                if space.incoming.insert(offset, data).is_err() {
                    return Err(Code::Internal.into());
                }
                self.read_handshake(now, index)?;
            }
            Frame::Close {
                code,
                frame,
                reason,
            } => {
                let reason = reason.to_vec();
                self.drain(
                    now,
                    if frame.is_some() {
                        Closed::Refused { code, reason }
                    } else {
                        Closed::ByPeer { code, reason }
                    },
                );
            }
            Frame::NewConnectionId {
                sequence,
                retire_before,
                id,
                token,
            } => self.receive_id(sequence, retire_before, id, token)?,
            Frame::RetireConnectionId(sequence) => {
                if sequence >= self.next_id {
                    return violation("a connection ID that was never given is given back");
                }
                if let Some(id) = self.ids.remove(&sequence) {
                    self.announce.remove(&sequence);
                    self.id_changes.push(IdChange::Removed(id));
                    self.give_ids();
                }
            }
            Frame::PathChallenge(data) => {
                // (Those that come faster than they are answered are too many.)
                if self.responses.len() < 4 {
                    self.responses.push_back(data);
                }
            }
            Frame::HandshakeDone => {
                if self.side == Side::Server {
                    return violation("a client says that the handshake is done");
                }
                if !self.is_connected() {
                    return violation("the handshake is said to be done before it is");
                }
                self.confirm();
            }
            Frame::NewToken(_) if self.side == Side::Server => {
                return violation("a client gives a token");
            }
            // (No challenges are sent, and tokens are not kept.)
            _ => {}
        }
        Ok(())
    }

    fn receive_id(
        &mut self,
        sequence: u64,
        retire_before: u64,
        id: ConnectionId,
        token: [u8; RESET_TOKEN],
    ) -> Result<(), Fault> {
        if self.to.is_empty() {
            let what = "a connection ID from who has none";
            return Err(Fault::new(Code::ProtocolViolation, what));
        }
        let is_known = sequence == self.to_sequence || self.spares.contains_key(&sequence);
        if sequence < self.retired_before {
            if !is_known {
                self.retire.insert(sequence);
            }
        } else if !is_known {
            self.spares.insert(sequence, (id, token));
        }
        if retire_before > self.retired_before {
            self.retired_before = retire_before;
            let kept = self.spares.split_off(&retire_before);
            let gone = std::mem::replace(&mut self.spares, kept);
            self.retire.extend(gone.into_keys());
            if self.to_sequence < retire_before
                && let Some((sequence, (id, token))) = self.spares.pop_first()
            {
                self.retire.insert(self.to_sequence);
                (self.to_sequence, self.to, self.to_token) = (sequence, id, Some(token));
            }
        }
        if self.spares.len() >= ACTIVE_IDS || self.retire.len() > MAX_RETIRED {
            let what = "more connection IDs than were allowed";
            return Err(Fault::new(Code::ConnectionIdLimit, what));
        }
        Ok(())
    }

    /// See that the peer has as many of our connection IDs as it may.
    fn give_ids(&mut self) {
        let most = self.peer.as_ref().map_or(0, |peer| peer.active_ids);
        let most = usize::try_from(most).map_or(ACTIVE_IDS, |most| most.min(ACTIVE_IDS));
        while self.ids.len() < most {
            let id = random_id(&self.random);
            self.ids.insert(self.next_id, id);
            self.announce.insert(self.next_id);
            self.id_changes.push(IdChange::Added(id));
            self.next_id += 1;
        }
    }

    // The handshake.

    fn read_handshake(&mut self, now: Instant, index: usize) -> Result<(), Fault> {
        let space = &mut self.spaces[index];
        let mut bytes = vec![0; space.incoming.ready()];
        space.incoming.read(&mut bytes);
        let Some(handshake) = self.handshake.as_mut().filter(|_| !bytes.is_empty()) else {
            return Ok(());
        };
        handshake
            .read(&bytes)
            .map_err(|(code, what)| Fault(code, what))?;
        if self.peer.is_none()
            && let Some(parameters) = handshake.parameters()
        {
            self.set_peer(&parameters)?;
        }
        self.write_handshake()?;
        let is_done = self.handshake.as_ref().is_some_and(|it| it.is_done());
        if is_done && !self.is_connected() {
            if self.peer.is_none() {
                return Err(Code::TransportParameter.into());
            }
            self.stage = Stage::Complete;
            self.events.push_back(Event::Connected);
            self.active = now;
            self.give_ids();
            if self.side == Side::Server {
                self.tell_done = true;
                self.confirm();
            }
        }
        Ok(())
    }

    fn write_handshake(&mut self) -> Result<(), Fault> {
        let Some(handshake) = &mut self.handshake else {
            return Ok(());
        };
        loop {
            let mut bytes = Vec::new();
            let keys = handshake.write(&mut bytes);
            self.spaces[self.writes_to].outgoing.write(&bytes);
            let Some(keys) = keys else {
                if bytes.is_empty() {
                    return Ok(());
                }
                continue;
            };
            if self.writes_to == DATA {
                return Err(Fault::new(Code::Internal, "more keys than there are uses"));
            }
            self.writes_to += 1;
            self.spaces[self.writes_to].keys = Some(keys);
            if self.writes_to == DATA {
                self.phases = Some(Phases {
                    bit: false,
                    next: handshake.next_keys(),
                    previous: None,
                    first_received: Some(0),
                    first_sent: 0,
                    sealed: 0,
                });
            }
        }
    }

    fn set_peer(&mut self, bytes: &[u8]) -> Result<(), Fault> {
        let peer = Parameters::read(bytes, self.side == Side::Server)?;
        // What was not encrypted has to be what the peer says it was.
        let is_same = peer.initial_source == Some(self.to)
            && (self.side == Side::Server
                || peer.original_destination == Some(self.fresh.first)
                    && peer.retry_source == self.fresh.retry);
        if !is_same {
            let what = "connection IDs that were changed on the way";
            return Err(Fault::new(Code::TransportParameter, what));
        }
        self.to_token = peer.reset_token;
        self.streams.set_peer(&peer);
        let most = usize::try_from(peer.max_udp_payload).unwrap_or(MAX_DATAGRAM);
        if most < self.mtu.most {
            self.mtu = Mtu::new(most);
        }
        self.peer = Some(peer);
        Ok(())
    }

    /// The peer has completed the handshake as well.
    fn confirm(&mut self) {
        if self.is_confirmed() {
            return;
        }
        self.stage = Stage::Confirmed;
        self.discard(INITIAL);
        self.discard(HANDSHAKE);
        if self.side == Side::Server {
            self.id_changes.push(IdChange::Removed(self.fresh.first));
        }
    }

    /// Throw away the keys of a space, and all that waits for an answer in it.
    fn discard(&mut self, index: usize) {
        let space = &mut self.spaces[index];
        if space.is_over {
            return;
        }
        for sent in space.flight.sent.values() {
            self.congestion.in_flight -= sent.size;
        }
        *space = Space {
            is_over: true,
            ..Space::default()
        };
        self.timeouts = 0;
    }

    // Acknowledgements and losses.

    fn receive_ack(
        &mut self,
        now: Instant,
        index: usize,
        ranges: &Ranges,
        delay: u64,
    ) -> Result<(), Fault> {
        let largest = ranges.max().ok_or(Code::FrameEncoding)?;
        let is_invented = index == DATA && self.skipped.is_some_and(|it| ranges.contains(it));
        if largest >= self.spaces[index].next || is_invented {
            let what = "a packet that was never sent is acknowledged";
            return Err(Fault::new(Code::ProtocolViolation, what));
        }
        if index == DATA && self.congestion.arrived(ranges) {
            self.rtt.was_wrong();
        }
        let flight = &mut self.spaces[index].flight;
        flight.largest_acked = flight.largest_acked.max(Some(largest));
        let acked = flight.take_acked(ranges);
        let Some((newest, last)) = acked.last() else {
            return Ok(());
        };
        if *newest == largest {
            let exponent = self
                .peer
                .as_ref()
                .map_or(ACK_DELAY_EXPONENT, |peer| peer.ack_delay_exponent);
            let delay = if index == DATA {
                let most = self
                    .peer
                    .as_ref()
                    .map_or(MAX_ACK_DELAY, |peer| peer.max_ack_delay);
                Duration::from_micros(delay.saturating_mul(1 << exponent)).min(most)
            } else {
                Duration::ZERO
            };
            let sample = now.saturating_duration_since(last.time);
            self.rtt.update(sample, delay);
        }
        for (_, sent) in acked {
            self.congestion.in_flight -= sent.size;
            if sent.is_probe {
                self.mtu
                    .succeeded(usize::try_from(sent.size).unwrap_or(MAX_DATAGRAM));
                self.congestion.set_mtu(self.mtu.current as u64);
            }
            self.congestion.acked(now, sent.time, sent.size, &self.rtt);
            for record in sent.records {
                match record {
                    Record::Ack(largest) => {
                        self.spaces[index].acks.received.remove(0..largest + 1);
                    }
                    Record::Crypto(range) => {
                        self.spaces[index].outgoing.acked(range);
                    }
                    Record::Stream(record) => self.streams.acked(record),
                    Record::HandshakeDone | Record::NewId(_) | Record::RetireId(_) => {}
                }
            }
        }
        // (A client goes on asking until the server certainly knows where it is.)
        if self.side == Side::Server || index != INITIAL {
            self.timeouts = 0;
        }
        self.find_lost(now, index);
        Ok(())
    }

    fn find_lost(&mut self, now: Instant, index: usize) {
        let lost = self.spaces[index].flight.take_lost(now, &self.rtt);
        // The longest time in which nothing arrived.
        let mut run: Option<(u64, Instant)> = None;
        let mut longest = Duration::ZERO;
        let mut newest = None;
        let mut numbers = Vec::new();
        for (number, sent) in lost {
            self.congestion.in_flight -= sent.size;
            if sent.is_probe {
                self.mtu.failed();
            } else {
                self.counts.1 += 1;
                newest = Some(sent.time);
                numbers.push(number);
                let start = run
                    .filter(|(last, _)| {
                        number == last + 1 || self.skipped == Some(last + 1) && number == last + 2
                    })
                    .map_or(sent.time, |(_, start)| start);
                run = Some((number, start));
                longest = longest.max(sent.time.saturating_duration_since(start));
            }
            for record in sent.records {
                self.say_again(index, record);
            }
        }
        if let Some(newest) = newest {
            // (Those of the handshake have numbers of their own, and are few.)
            let numbers = numbers.into_iter().filter(|_| index == DATA);
            self.congestion.lost(now, newest, numbers);
        }
        if longest > self.drain_time() {
            self.congestion.collapse();
        }
    }

    fn say_again(&mut self, index: usize, record: Record) {
        match record {
            Record::Ack(_) => {}
            Record::Crypto(range) => self.spaces[index].outgoing.lost(range),
            Record::HandshakeDone => self.tell_done = true,
            Record::NewId(sequence) => {
                if self.ids.contains_key(&sequence) {
                    self.announce.insert(sequence);
                }
            }
            Record::RetireId(sequence) => {
                self.retire.insert(sequence);
            }
            Record::Stream(record) => self.streams.lost(record),
        }
    }

    // Timers.

    /// How long the connection may be silent.
    fn idle_time(&self) -> Option<Duration> {
        let theirs = self
            .peer
            .as_ref()
            .map_or(Duration::ZERO, |peer| peer.max_idle_timeout);
        let ours = self.config.max_idle;
        let idle = match (ours.is_zero(), theirs.is_zero()) {
            (true, true) => return None,
            (true, false) => theirs,
            (false, true) => ours,
            (false, false) => ours.min(theirs),
        };
        Some(idle.max(self.drain_time()))
    }

    /// When to ask for an answer, and in which space.
    fn probe_time(&self) -> Option<(Instant, usize)> {
        let wait = |more: Duration| {
            (self.rtt.probe_timeout() + more) * 2_u32.saturating_pow(self.timeouts.min(16))
        };
        let mut next: Option<(Instant, usize)> = None;
        for (index, space) in self.spaces.iter().enumerate() {
            if space.flight.eliciting == 0 || index == DATA && !self.is_confirmed() {
                continue;
            }
            let more = if index == DATA {
                self.peer
                    .as_ref()
                    .map_or(MAX_ACK_DELAY, |peer| peer.max_ack_delay)
            } else {
                Duration::ZERO
            };
            let Some(last) = space.flight.last_eliciting else {
                continue;
            };
            let time = last + wait(more);
            if next.is_none_or(|(earliest, _)| time < earliest) {
                next = Some((time, index));
            }
        }
        // A server that may not send more until it hears from us has to hear from us.
        if next.is_none() && self.side == Side::Client && !self.is_confirmed() {
            let index = if self.spaces[HANDSHAKE].keys.is_some() {
                HANDSHAKE
            } else {
                INITIAL
            };
            next = Some((
                self.last_sent.max(self.active) + wait(Duration::ZERO),
                index,
            ));
        }
        next
    }

    /// The time of the next call of [`Self::on_timeout`].
    pub fn timeout(&self) -> Option<Instant> {
        match self.state {
            State::Alive => {}
            State::Closing { until, .. } | State::Draining { until } => return Some(until),
            State::Over => return None,
        }
        let loss = self.spaces.iter().filter_map(|it| it.flight.loss_time);
        let acks = self.spaces.iter().filter_map(|it| it.acks.due);
        let probe = if self.allowance() == 0 {
            None
        } else {
            self.probe_time().map(|(time, _)| time)
        };
        let handshake = self.started + self.config.handshake_timeout;
        let previous = self.phases.as_ref().and_then(|it| it.previous.as_ref());
        loss.chain(acks)
            .chain(probe)
            .chain(self.pace_until)
            .chain(self.idle_time().map(|idle| self.active + idle))
            .chain(self.keep_alive_time())
            .chain((!self.is_connected()).then_some(handshake))
            .chain(previous.map(|(_, until)| *until))
            .min()
    }

    fn keep_alive_time(&self) -> Option<Instant> {
        let every = self.config.keep_alive.filter(|_| self.is_connected())?;
        (!self.ping).then(|| self.last_sent.max(self.active) + every)
    }

    pub fn on_timeout(&mut self, now: Instant) {
        match self.state {
            State::Alive => {}
            State::Closing { until, .. } | State::Draining { until } => {
                if until <= now {
                    self.state = State::Over;
                }
                return;
            }
            State::Over => return,
        }
        let is_idle = self
            .idle_time()
            .is_some_and(|idle| self.active + idle <= now);
        let is_late = !self.is_connected() && self.started + self.config.handshake_timeout <= now;
        if is_idle || is_late {
            self.over(Closed::TimedOut);
            self.state = State::Over;
            return;
        }
        if self.pace_until.is_some_and(|until| until <= now) {
            self.pace_until = None;
        }
        if self.keep_alive_time().is_some_and(|time| time <= now) {
            self.ping = true;
        }
        if let Some(phases) = &mut self.phases
            && phases
                .previous
                .as_ref()
                .is_some_and(|(_, until)| *until <= now)
        {
            phases.previous = None;
        }
        let mut has_lost = false;
        for index in INITIAL..=DATA {
            let space = &mut self.spaces[index];
            if space.acks.due.is_some_and(|due| due <= now) {
                space.acks.now = true;
                space.acks.due = None;
            }
            if space.flight.loss_time.is_some_and(|time| time <= now) {
                has_lost = true;
                self.find_lost(now, index);
            }
        }
        if !has_lost
            && self.allowance() > 0
            && let Some((time, index)) = self.probe_time()
            && time <= now
        {
            self.probe(index);
        }
    }

    /// Ask for an answer.
    fn probe(&mut self, index: usize) {
        self.timeouts += 1;
        if self.timeouts == 3 && self.mtu.current > MIN_DATAGRAM {
            self.mtu.collapse();
            self.congestion.set_mtu(MIN_DATAGRAM as u64);
        }
        self.spaces[index].probes = 2;
        if index != DATA {
            self.spaces[index].outgoing.restart();
        } else if !self.has_data_to_send() {
            // (Something that may be of use, rather than nothing.)
            let oldest = self.spaces[DATA].flight.sent.values().next();
            let records = oldest.map_or_else(Vec::new, |sent| sent.records.clone());
            for record in records {
                self.say_again(DATA, record);
            }
        }
    }

    // Packets to send.

    fn has_data_to_send(&self) -> bool {
        self.tell_done
            || self.ping
            || !self.announce.is_empty()
            || !self.retire.is_empty()
            || !self.responses.is_empty()
            || self.spaces[DATA].outgoing.has_more()
            || self.streams.has_more()
    }

    /// How many bytes may be sent to who may not be where it says.
    fn allowance(&self) -> usize {
        if self.reach.is_certain {
            return usize::MAX;
        }
        usize::try_from((self.reach.received * 3).saturating_sub(self.reach.sent))
            .unwrap_or(usize::MAX)
    }

    /// Write the next datagram to `out`, which is empty. Returns whether there is one.
    pub fn transmit(&mut self, now: Instant, out: &mut Vec<u8>) -> bool {
        match &mut self.state {
            State::Alive => {}
            State::Closing { tell, .. } => {
                return std::mem::take(tell) && self.transmit_close(now, out);
            }
            State::Draining { .. } | State::Over => return false,
        }
        let allowance = self.allowance();
        let most = self.mtu.current.min(allowance);
        // (Too little for a packet of any use.)
        if most < 64 {
            return false;
        }
        let may_send = self.may_send(now);
        let mut drafts: Vec<Draft> = Vec::new();
        for index in INITIAL..=DATA {
            if self.spaces[index].keys.is_none() || out.len() + 64 > most {
                continue;
            }
            let space = &self.spaces[index];
            let has_data = if index == DATA {
                self.has_data_to_send()
            } else {
                space.outgoing.has_more()
            };
            let is_probe = space.probes > 0;
            let with_data = is_probe || has_data && may_send;
            if with_data || space.acks.now {
                drafts.extend(self.draft(now, index, with_data, out, most));
            }
        }
        if drafts.is_empty() {
            return may_send && self.transmit_probe(now, out);
        }
        // Datagrams that begin a connection show that the path carries enough.
        let has_initial = drafts
            .iter()
            .any(|draft| draft.space == INITIAL && (self.side == Side::Client || draft.elicits));
        if has_initial && out.len() < MIN_DATAGRAM && most >= MIN_DATAGRAM {
            out.resize(MIN_DATAGRAM, 0);
        }
        self.seal_all(now, drafts, out, false);
        true
    }

    /// Whether congestion control lets something leave now.
    fn may_send(&mut self, now: Instant) -> bool {
        self.pace_until = None;
        let has_more = self.has_data_to_send()
            || self.spaces.iter().any(|space| space.outgoing.has_more())
            || self.can_try_larger();
        if !has_more {
            self.congestion.is_full = false;
            return false;
        }
        if !self.congestion.has_room() {
            self.congestion.is_full = true;
            return false;
        }
        self.pace_until = self.pacer.delay(now, &self.congestion, &self.rtt);
        self.pace_until.is_none()
    }

    /// Leave out a packet number now and then: a peer that acknowledges what it cannot have seen
    /// is found out.
    fn skip_number(&mut self) {
        let next = &mut self.spaces[DATA].next;
        if *next < self.skip_at {
            return;
        }
        self.skipped = Some(*next);
        *next += 1;
        let mut random = [0; 2];
        (self.random)(&mut random);
        self.skip_at = *next + 256 + u64::from(u16::from_be_bytes(random));
    }

    /// Write a packet of the space `index`, unless there is nothing to say.
    fn draft(
        &mut self,
        now: Instant,
        index: usize,
        with_data: bool,
        out: &mut Vec<u8>,
        most: usize,
    ) -> Option<Draft> {
        if index == DATA {
            self.skip_number();
        }
        let space = &mut self.spaces[index];
        let number = space.next;
        let fields = Fields {
            kind: KINDS[index],
            to: self.to,
            from: self.ids.values().next().copied().unwrap_or_default(),
            token: &self.fresh.token,
            number,
            number_length: packet::number_length(number, space.flight.largest_acked),
            key_phase: self.phases.as_ref().is_some_and(|phases| phases.bit),
        };
        let written = fields.put(out);
        let end = most - TAG;
        let mut records = Vec::new();
        if space.acks.now || with_data && space.acks.waiting > 0 {
            if let Some((largest, time)) = space.acks.largest
                && !space.acks.received.is_empty()
            {
                let delay = now.saturating_duration_since(time).as_micros() >> ACK_DELAY_EXPONENT;
                Frame::Ack {
                    ranges: space.acks.received.clone(),
                    delay: u64::try_from(delay).unwrap_or(0),
                    ecn: None,
                }
                .put(out);
                records.push(Record::Ack(largest));
            }
            space.acks.sent();
        }
        let before = out.len();
        if with_data {
            self.put_data(index, out, end, &mut records);
            let space = &mut self.spaces[index];
            if out.len() == before && space.probes > 0 {
                Frame::Ping.put(out);
            }
            space.probes = space.probes.saturating_sub(1);
        }
        if out.len() == written.payload_at {
            out.truncate(written.start);
            return None;
        }
        // (Enough for header protection to take its sample.)
        let elicits = out.len() > before;
        out.resize(out.len().max(written.number_at + 4), 0);
        out.extend_from_slice(&[0; TAG]);
        self.spaces[index].next += 1;
        Some(Draft {
            space: index,
            number,
            written,
            records,
            elicits,
        })
    }

    /// Write frames that have to arrive.
    fn put_data(&mut self, index: usize, out: &mut Vec<u8>, end: usize, records: &mut Vec<Record>) {
        // (The largest frame below but for data.)
        const ROOM: usize = 48;
        let outgoing = &mut self.spaces[index].outgoing;
        while outgoing.has_more() && out.len() + ROOM <= end {
            let range = outgoing.take(end - out.len() - 12);
            let mut data = Vec::new();
            outgoing.copy(range.clone(), &mut data);
            let offset = range.start;
            Frame::Crypto {
                offset,
                data: &data,
            }
            .put(out);
            records.push(Record::Crypto(range));
        }
        if index != DATA {
            return;
        }
        if out.len() + ROOM <= end {
            if std::mem::take(&mut self.tell_done) {
                Frame::HandshakeDone.put(out);
                records.push(Record::HandshakeDone);
            }
            if std::mem::take(&mut self.ping) {
                Frame::Ping.put(out);
            }
        }
        while out.len() + ROOM <= end
            && let Some(data) = self.responses.pop_front()
        {
            Frame::PathResponse(data).put(out);
        }
        while out.len() + ROOM <= end
            && let Some(sequence) = self.announce.pop_first()
        {
            if let Some(id) = self.ids.get(&sequence).copied() {
                Frame::NewConnectionId {
                    sequence,
                    retire_before: 0,
                    id,
                    token: (self.reset_tokens)(&id),
                }
                .put(out);
                records.push(Record::NewId(sequence));
            }
        }
        while out.len() + ROOM <= end
            && let Some(sequence) = self.retire.pop_first()
        {
            Frame::RetireConnectionId(sequence).put(out);
            records.push(Record::RetireId(sequence));
        }
        let mut of_streams = Vec::new();
        self.streams.fill(out, end, &mut of_streams);
        records.extend(of_streams.into_iter().map(Record::Stream));
    }

    const fn can_try_larger(&self) -> bool {
        self.is_confirmed() && !self.mtu.is_in_flight && self.mtu.trying.is_some()
    }

    /// See whether a larger datagram arrives.
    fn transmit_probe(&mut self, now: Instant, out: &mut Vec<u8>) -> bool {
        let Some(size) = self.mtu.trying.filter(|_| self.can_try_larger()) else {
            return false;
        };
        self.spaces[DATA].probes += 1;
        let Some(draft) = self.draft(now, DATA, true, out, MIN_DATAGRAM) else {
            return false;
        };
        out.resize(size, 0);
        self.mtu.is_in_flight = true;
        self.seal_all(now, vec![draft], out, true);
        true
    }

    /// Seal the packets in `out`, of which the last goes to its end, and remember them.
    fn seal_all(&mut self, now: Instant, drafts: Vec<Draft>, out: &mut [u8], is_probe: bool) {
        let ends: Vec<usize> = drafts
            .iter()
            .skip(1)
            .map(|next| next.written.start)
            .chain([out.len()])
            .collect();
        for (draft, end) in drafts.into_iter().zip(ends) {
            let size = (end - draft.written.start) as u64;
            self.seal(&draft, &mut out[..end]);
            self.counts.0 += 1;
            if draft.elicits {
                self.congestion.in_flight += size;
                self.pacer.sent(size);
                self.spaces[draft.space].flight.add(
                    draft.number,
                    Sent {
                        time: now,
                        size,
                        elicits: true,
                        is_probe,
                        records: draft.records,
                    },
                );
                // (What is sent after something arrived shows that the connection is in use.)
                if !std::mem::replace(&mut self.has_sent_since, true) {
                    self.active = now;
                }
            }
            if self.side == Side::Client && draft.space == HANDSHAKE {
                self.discard(INITIAL);
            }
        }
        self.reach.sent += out.len() as u64;
        self.last_sent = now;
        self.count_seals(now);
    }

    fn seal(&self, draft: &Draft, out: &mut [u8]) {
        let end = out.len();
        let Written {
            start,
            number_at,
            payload_at,
            ..
        } = draft.written;
        draft.written.set_length(out, end);
        let keys = self.spaces[draft.space]
            .keys
            .as_ref()
            .expect("packets are written for spaces with keys");
        let (header, rest) = out[start..].split_at_mut(payload_at - start);
        let (payload, tag) = rest.split_at_mut(end - payload_at - TAG);
        let sealed = keys
            .packet
            .local
            .seal(draft.number, header, payload)
            .expect("a datagram is not too long to encrypt");
        tag.copy_from_slice(&sealed);
        let sample: [u8; SAMPLE] = out[number_at + 4..][..SAMPLE]
            .try_into()
            .expect("the slice has this length");
        let (head, rest) = out[start..].split_at_mut(number_at - start);
        let number = &mut rest[..payload_at - number_at];
        keys.header.local.hide(&sample, &mut head[0], number);
    }

    /// Use the next keys before the current ones are worn out.
    fn count_seals(&mut self, now: Instant) {
        let is_confirmed = self.is_confirmed();
        let (Some(phases), Some(keys)) = (&mut self.phases, &self.spaces[DATA].keys) else {
            return;
        };
        phases.sealed += 1;
        let limit = keys.packet.local.seal_limit();
        if phases.sealed < limit - limit / 4 {
            return;
        }
        // (The peer has to have seen the current ones.)
        let acked = self.spaces[DATA].flight.largest_acked;
        if is_confirmed
            && phases.previous.is_none()
            && acked.is_some_and(|acked| acked >= phases.first_sent)
        {
            self.update_keys(now);
        } else if phases.sealed >= limit {
            let what = "the keys are worn out";
            self.fail(now, Fault::new(Code::AeadLimit, what));
        }
    }

    fn transmit_close(&mut self, now: Instant, out: &mut Vec<u8>) -> bool {
        let State::Closing {
            code,
            is_application,
            reason,
            ..
        } = &self.state
        else {
            return false;
        };
        let (code, is_application, reason) = (*code, *is_application, reason.clone());
        let mut drafts = Vec::new();
        for index in INITIAL..=DATA {
            if self.spaces[index].keys.is_none() || index == DATA && !self.is_connected() {
                continue;
            }
            let space = &mut self.spaces[index];
            let number = space.next;
            space.next += 1;
            let written = Fields {
                kind: KINDS[index],
                to: self.to,
                from: self.ids.values().next().copied().unwrap_or_default(),
                token: &self.fresh.token,
                number,
                number_length: packet::number_length(number, space.flight.largest_acked),
                key_phase: self.phases.as_ref().is_some_and(|phases| phases.bit),
            }
            .put(out);
            match (index, is_application) {
                (DATA, true) => Frame::Close {
                    code,
                    frame: None,
                    reason: &reason,
                },
                // (What an application says is not for all to read.)
                (_, true) => Frame::Close {
                    code: APPLICATION_ERROR,
                    frame: Some(0),
                    reason: &[],
                },
                (_, false) => Frame::Close {
                    code,
                    frame: Some(0),
                    reason: &reason,
                },
            }
            .put(out);
            out.resize(out.len().max(written.number_at + 4), 0);
            out.extend_from_slice(&[0; TAG]);
            drafts.push(Draft {
                space: index,
                number,
                written,
                records: Vec::new(),
                elicits: false,
            });
        }
        let Some(first) = drafts.first() else {
            return false;
        };
        if first.space == INITIAL && self.side == Side::Client {
            out.resize(MIN_DATAGRAM.max(out.len()), 0);
        }
        if out.len() > self.allowance() {
            out.clear();
            return false;
        }
        self.seal_all(now, drafts, out, false);
        true
    }
}
