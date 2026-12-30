//! All connections of one UDP socket.
//!
//! Whoever has the socket hands each datagram to [`Endpoint::receive`] and sends those that
//! [`Endpoint::transmit`] writes, calls [`Endpoint::on_timeout`] at [`Endpoint::timeout`], and
//! finds in [`Endpoint::event`] what came of it. After any call, there may be more to transmit.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::connection::{Accepted, CID, Connection, IdChange, MIN_DATAGRAM, ResetTokens, Setup};
pub use crate::connection::{Closed, Config, Event, MAX_DATAGRAM, Random, Stats};
use crate::crypto::{ClientCrypto, ServerCrypto};
use crate::frame::{Direction, RESET_TOKEN};
use crate::packet::{self, ConnectionId, Header, Kind};
use crate::streams::{ReadError, WriteError};

/// How long a client has to come back with the token of a Retry packet.
const TOKEN_TIME: Duration = Duration::from_secs(15);
/// The bytes of what is signed of a token's signature.
const SIGNATURE: usize = 16;

/// A connection of an endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(pub u64);

/// What an endpoint that accepts connections needs.
#[derive(Clone)]
pub struct Accept {
    /// Its cryptography.
    pub crypto: Arc<dyn ServerCrypto>,
    /// How its connections behave.
    pub config: Arc<Config>,
    /// Connections it has at most. Others are not answered.
    pub max_connections: usize,
    /// With this many handshakes under way, clients have to show that they are where they say
    /// before anything is kept for them, which takes a round trip more.
    pub max_unvalidated: usize,
}

impl Accept {
    /// Accept connections with `crypto` and the usual limits.
    #[must_use]
    pub fn new(crypto: Arc<dyn ServerCrypto>) -> Self {
        Self {
            crypto,
            config: Arc::default(),
            max_connections: 10_000,
            max_unvalidated: 100,
        }
    }
}

/// The connections of one socket.
pub struct Endpoint {
    accept: Option<Accept>,
    random: Random,
    reset_tokens: ResetTokens,
    /// When it began, which tokens count from.
    started: Instant,
    connections: BTreeMap<Id, Connection>,
    by_id: BTreeMap<ConnectionId, Id>,
    next: u64,
    /// When each connection wants to be called.
    timers: BTreeSet<(Instant, Id)>,
    timer_of: BTreeMap<Id, Instant>,
    /// Those that may have something to send.
    ready: BTreeSet<Id>,
    /// Those that may have events.
    eventful: BTreeSet<Id>,
    /// How many handshakes of clients are under way.
    handshakes: BTreeSet<Id>,
    /// Answers that belong to no connection.
    replies: Vec<(SocketAddr, Vec<u8>)>,
}

impl Endpoint {
    /// An endpoint. `random` fills buffers with bytes that nobody else can guess.
    #[must_use]
    pub fn new(now: Instant, random: Random, accept: Option<Accept>) -> Self {
        let reset_tokens = reset_tokens(accept.as_ref(), &random);
        Self {
            accept,
            random,
            reset_tokens,
            started: now,
            connections: BTreeMap::new(),
            by_id: BTreeMap::new(),
            next: 0,
            timers: BTreeSet::new(),
            timer_of: BTreeMap::new(),
            ready: BTreeSet::new(),
            eventful: BTreeSet::new(),
            handshakes: BTreeSet::new(),
            replies: Vec::new(),
        }
    }

    /// Take no more connections from clients.
    pub fn stop_accepting(&mut self) {
        self.accept = None;
    }

    /// Begin a connection to the server `name` at `remote`.
    ///
    /// # Errors
    ///
    /// * If the name or the configuration is of no use
    pub fn connect(
        &mut self,
        now: Instant,
        remote: SocketAddr,
        name: &str,
        crypto: &Arc<dyn ClientCrypto>,
        config: Arc<Config>,
    ) -> Result<Id, String> {
        let setup = Setup {
            now,
            remote,
            config,
            random: self.random.clone(),
            reset_tokens: self.reset_tokens.clone(),
            initial: crypto.clone(),
        };
        let connection = Connection::connect(setup, |parameters| crypto.start(name, parameters))?;
        Ok(self.add(connection))
    }

    fn add(&mut self, connection: Connection) -> Id {
        let id = Id(self.next);
        self.next += 1;
        self.connections.insert(id, connection);
        self.settle(id);
        id
    }

    /// See to it that `id` is called when it has to be, after anything happened to it.
    fn settle(&mut self, id: Id) {
        let Some(connection) = self.connections.get_mut(&id) else {
            return;
        };
        for change in std::mem::take(&mut connection.id_changes) {
            match change {
                IdChange::Added(cid) => {
                    self.by_id.insert(cid, id);
                }
                IdChange::Removed(cid) => {
                    self.by_id.remove(&cid);
                }
            }
        }
        if connection.is_connected() || !connection.is_alive() {
            self.handshakes.remove(&id);
        }
        self.ready.insert(id);
        self.eventful.insert(id);
        self.set_timer(id);
    }

    fn set_timer(&mut self, id: Id) {
        let next = self.connections.get(&id).and_then(Connection::timeout);
        if self.timer_of.get(&id).copied() == next {
            return;
        }
        if let Some(old) = self.timer_of.remove(&id) {
            self.timers.remove(&(old, id));
        }
        if let Some(next) = next {
            self.timer_of.insert(id, next);
            self.timers.insert((next, id));
        }
    }

    /// Take in a datagram, which is changed.
    pub fn receive(&mut self, now: Instant, from: SocketAddr, datagram: &mut [u8]) {
        let Ok(header) = Header::read(datagram, CID) else {
            return;
        };
        let to = match &header {
            Header::Numbered { to, .. }
            | Header::Retry { to, .. }
            | Header::Versions { to, .. } => *to,
            Header::Unknown {
                to, from: source, ..
            } => {
                if self.accept.is_some() && datagram.len() >= MIN_DATAGRAM {
                    let mut out = Vec::new();
                    packet::put_versions(&mut out, source, to);
                    self.reply(from, out);
                }
                return;
            }
        };
        let id = if let Some(id) = self.by_id.get(&to).copied() {
            id
        } else {
            match header {
                Header::Numbered {
                    kind: Kind::Initial,
                    from: source,
                    token,
                    ..
                } if datagram.len() >= MIN_DATAGRAM => {
                    let Some(id) = self.accept(now, from, to, source, token) else {
                        return;
                    };
                    id
                }
                Header::Numbered {
                    kind: Kind::OneRtt, ..
                } => {
                    if !self.was_forgotten(now, from, datagram) {
                        self.say_unknown(from, &to, datagram.len());
                    }
                    return;
                }
                _ => return,
            }
        };
        if let Some(connection) = self.connections.get_mut(&id)
            // (Moving to another address is not supported, and peers are told so.)
            && connection.remote == from
        {
            connection.receive(now, datagram);
            self.settle(id);
        }
    }

    fn accept(
        &mut self,
        now: Instant,
        from: SocketAddr,
        first: ConnectionId,
        peer: ConnectionId,
        token: &[u8],
    ) -> Option<Id> {
        let accept = self.accept.clone()?;
        // (Shorter ones could be guessed.)
        if first.len() < 8 || self.connections.len() >= accept.max_connections {
            return None;
        }
        let original = self.read_token(now, from, &first, token);
        if original.is_none() && self.handshakes.len() >= accept.max_unvalidated {
            self.retry(now, &accept, from, &first, &peer);
            return None;
        }
        let accepted = Accepted {
            first,
            original: original.unwrap_or(first),
            peer,
            is_validated: original.is_some(),
        };
        let setup = Setup {
            now,
            remote: from,
            config: accept.config.clone(),
            random: self.random.clone(),
            reset_tokens: self.reset_tokens.clone(),
            initial: accept.crypto.clone(),
        };
        let start = |parameters| accept.crypto.start(parameters);
        let connection = Connection::accept(setup, &accepted, start).ok()?;
        let id = self.add(connection);
        self.handshakes.insert(id);
        Some(id)
    }

    fn retry(
        &mut self,
        now: Instant,
        accept: &Accept,
        to: SocketAddr,
        first: &ConnectionId,
        peer: &ConnectionId,
    ) {
        let mut id = [0; CID];
        (self.random)(&mut id);
        let Some(id) = ConnectionId::new(&id) else {
            return;
        };
        let time = now.saturating_duration_since(self.started).as_millis();
        let mut token = u64::try_from(time).unwrap_or(0).to_be_bytes().to_vec();
        token.extend_from_slice(first);
        let signature = sign_token(accept, to, &id, &token);
        token.extend_from_slice(&signature);
        let mut out = Vec::new();
        packet::put_retry(&mut out, peer, &id, &token);
        let tag = accept.crypto.retry_tag(first, &out);
        out.extend_from_slice(&tag);
        self.reply(to, out);
    }

    /// The ID a client first sent to, from the token it was given for that.
    fn read_token(
        &self,
        now: Instant,
        from: SocketAddr,
        first: &ConnectionId,
        token: &[u8],
    ) -> Option<ConnectionId> {
        let (told, signature) = token.split_at_checked(token.len().checked_sub(SIGNATURE)?)?;
        let accept = self.accept.as_ref()?;
        let expected = sign_token(accept, from, first, told);
        let differs = expected
            .iter()
            .zip(signature)
            .fold(0, |differs, (one, other)| differs | (one ^ other));
        let (time, original) = told.split_first_chunk::<8>()?;
        let made = self.started + Duration::from_millis(u64::from_be_bytes(*time));
        (differs == 0 && now <= made + TOKEN_TIME)
            .then(|| ConnectionId::new(original))
            .flatten()
    }

    /// Whether `datagram`, which seems to be for nobody, says that the peer at `from` does not know
    /// one of our connections any more, which ends that.
    fn was_forgotten(&mut self, now: Instant, from: SocketAddr, datagram: &[u8]) -> bool {
        let Some((_, token)) = datagram.split_last_chunk::<RESET_TOKEN>() else {
            return false;
        };
        let forgotten = self
            .connections
            .iter_mut()
            .filter(|(_, connection)| connection.remote == from)
            .find_map(|(id, connection)| connection.was_forgotten(now, token).then_some(*id));
        if let Some(id) = forgotten {
            self.settle(id);
        }
        forgotten.is_some()
    }

    /// Tell a peer that its connection is not known (RFC 9000 section 10.3).
    fn say_unknown(&mut self, to: SocketAddr, id: &ConnectionId, length: usize) {
        // (It looks like any packet, and is shorter than what it answers, so that two who do not
        // know each other come to an end.)
        const LEAST: usize = 5 + RESET_TOKEN;
        if self.accept.is_none() || length <= LEAST {
            return;
        }
        let mut out = vec![0; (length - 1).min(42)];
        (self.random)(&mut out);
        out[0] = out[0] & 0x3f | 0x40;
        let at = out.len() - RESET_TOKEN;
        out[at..].copy_from_slice(&(self.reset_tokens)(id));
        self.reply(to, out);
    }

    fn reply(&mut self, to: SocketAddr, datagram: Vec<u8>) {
        // (If they cannot be sent as fast, it does not matter that some are not.)
        if self.replies.len() < 64 {
            self.replies.push((to, datagram));
        }
    }

    /// Write the next datagram to `out`. Returns to whom to send it; `None` if there is none now.
    pub fn transmit(&mut self, now: Instant, out: &mut Vec<u8>) -> Option<SocketAddr> {
        out.clear();
        if let Some((to, datagram)) = self.replies.pop() {
            out.extend_from_slice(&datagram);
            return Some(to);
        }
        while let Some(id) = self.ready.pop_first() {
            let Some(connection) = self.connections.get_mut(&id) else {
                continue;
            };
            let is_sent = connection.transmit(now, out);
            let to = connection.remote;
            let is_over = connection.is_over();
            self.set_timer(id);
            if is_sent {
                self.ready.insert(id);
                return Some(to);
            }
            if is_over && !self.eventful.contains(&id) {
                self.forget(id);
            }
        }
        None
    }

    fn forget(&mut self, id: Id) {
        self.connections.remove(&id);
        self.by_id.retain(|_, of| *of != id);
        self.handshakes.remove(&id);
        self.set_timer(id);
    }

    /// When to call [`Self::on_timeout`].
    #[must_use]
    pub fn timeout(&self) -> Option<Instant> {
        self.timers.first().map(|(time, _)| *time)
    }

    /// Do what is due.
    pub fn on_timeout(&mut self, now: Instant) {
        while let Some((time, id)) = self.timers.first().copied()
            && time <= now
        {
            self.timers.remove(&(time, id));
            self.timer_of.remove(&id);
            if let Some(connection) = self.connections.get_mut(&id) {
                connection.on_timeout(now);
                self.settle(id);
            }
        }
    }

    /// What happened next, and to which connection.
    pub fn event(&mut self) -> Option<(Id, Event)> {
        while let Some(id) = self.eventful.first().copied() {
            if let Some(connection) = self.connections.get_mut(&id) {
                if let Some(event) = connection.event() {
                    return Some((id, event));
                }
                if connection.is_over() {
                    self.forget(id);
                }
            }
            self.eventful.remove(&id);
        }
        None
    }

    /// How many connections there are, with those that are ending.
    #[must_use]
    pub fn len(&self) -> usize {
        self.connections.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.connections.is_empty()
    }

    // The connections.

    fn alive(&mut self, id: Id) -> Option<&mut Connection> {
        self.connections
            .get_mut(&id)
            .filter(|connection| connection.is_alive())
    }

    /// Open a stream. `None` if the peer allows no more now: an event tells when it does.
    pub fn open(&mut self, id: Id, direction: Direction) -> Option<u64> {
        self.alive(id)?.streams.open(direction)
    }

    /// The next stream the peer opened.
    pub fn accept_stream(&mut self, id: Id, direction: Direction) -> Option<u64> {
        self.alive(id)?.streams.accept(direction)
    }

    /// Write to a stream. Returns how many bytes were taken.
    ///
    /// # Errors
    ///
    /// * [`WriteError::Blocked`] if none can be now: an event tells when they can
    /// * If the stream or the connection is over
    pub fn write(&mut self, id: Id, stream: u64, bytes: &[u8]) -> Result<usize, WriteError> {
        let connection = self.alive(id).ok_or(WriteError::Closed)?;
        let written = connection.streams.write(stream, bytes);
        self.ready.insert(id);
        written
    }

    /// End a stream after what was written.
    ///
    /// # Errors
    ///
    /// * If the stream or the connection is over
    pub fn finish(&mut self, id: Id, stream: u64) -> Result<(), WriteError> {
        let connection = self.alive(id).ok_or(WriteError::Closed)?;
        connection.streams.finish(stream)?;
        self.ready.insert(id);
        Ok(())
    }

    /// Abandon a stream, telling the peer `code`.
    ///
    /// # Errors
    ///
    /// * If the stream or the connection is over
    ///
    /// # Panics
    ///
    /// * If `code` is more than a variable-length integer holds (2^62 - 1)
    pub fn reset(&mut self, id: Id, stream: u64, code: u64) -> Result<(), WriteError> {
        assert!(code <= crate::varint::MAX, "the code is too large");
        let connection = self.alive(id).ok_or(WriteError::Closed)?;
        connection.streams.reset(stream, code)?;
        self.ready.insert(id);
        self.eventful.insert(id);
        Ok(())
    }

    /// Read from a stream. No bytes, for a buffer with room, are its end.
    ///
    /// # Errors
    ///
    /// * [`ReadError::Blocked`] if none are there: an event tells when they are
    /// * If the peer reset the stream, or it or the connection is over
    pub fn read(&mut self, id: Id, stream: u64, out: &mut [u8]) -> Result<usize, ReadError> {
        let connection = self.alive(id).ok_or(ReadError::Closed)?;
        let read = connection.streams.read(stream, out);
        if connection.streams.has_more() {
            self.ready.insert(id);
        }
        read
    }

    /// Read no more of a stream, telling the peer `code`.
    ///
    /// # Errors
    ///
    /// * If the stream or the connection is over
    ///
    /// # Panics
    ///
    /// * If `code` is more than a variable-length integer holds (2^62 - 1)
    pub fn stop(&mut self, id: Id, stream: u64, code: u64) -> Result<(), ReadError> {
        assert!(code <= crate::varint::MAX, "the code is too large");
        let connection = self.alive(id).ok_or(ReadError::Closed)?;
        connection.streams.stop(stream, code)?;
        self.ready.insert(id);
        Ok(())
    }

    /// Close a connection, telling the peer `code` and `reason` (its first 256 bytes).
    ///
    /// # Panics
    ///
    /// * If `code` is more than a variable-length integer holds (2^62 - 1)
    pub fn close(&mut self, now: Instant, id: Id, code: u64, reason: &[u8]) {
        assert!(code <= crate::varint::MAX, "the code is too large");
        if let Some(connection) = self.connections.get_mut(&id) {
            connection.close(now, code, reason);
            self.settle(id);
        }
    }

    /// Where the peer is.
    #[must_use]
    pub fn remote(&self, id: Id) -> Option<SocketAddr> {
        self.connections.get(&id).map(|it| it.remote)
    }

    /// The protocol agreed on (ALPN).
    #[must_use]
    pub fn protocol(&self, id: Id) -> Option<Vec<u8>> {
        self.connections.get(&id)?.protocol()
    }

    /// The name the client asked for, if we are the server.
    #[must_use]
    pub fn server_name(&self, id: Id) -> Option<String> {
        self.connections.get(&id)?.server_name()
    }

    /// The peer's certificates (DER), its own first.
    #[must_use]
    pub fn certificates(&self, id: Id) -> Vec<Vec<u8>> {
        self.connections
            .get(&id)
            .map_or_else(Vec::new, Connection::certificates)
    }

    /// Measurements of a connection.
    #[must_use]
    pub fn stats(&self, id: Id) -> Option<Stats> {
        self.connections.get(&id).map(Connection::stats)
    }
}

/// What makes the reset token of each connection ID.
fn reset_tokens(accept: Option<&Accept>, random: &Random) -> ResetTokens {
    let Some(accept) = accept else {
        // (Clients forget connections without a word: nobody needs to know the token.)
        let random = random.clone();
        return Arc::new(move |_| {
            let mut token = [0; RESET_TOKEN];
            random(&mut token);
            token
        });
    };
    let crypto = accept.crypto.clone();
    Arc::new(move |id| {
        let mut message = b"reset".to_vec();
        message.extend_from_slice(id);
        let mut token = [0; RESET_TOKEN];
        token.copy_from_slice(&crypto.sign(&message)[..RESET_TOKEN]);
        token
    })
}

/// Sign what a token says, for who it is given to.
fn sign_token(accept: &Accept, to: SocketAddr, id: &ConnectionId, token: &[u8]) -> [u8; SIGNATURE] {
    let mut message = b"token".to_vec();
    match to.ip() {
        IpAddr::V4(ip) => message.extend_from_slice(&ip.octets()),
        IpAddr::V6(ip) => message.extend_from_slice(&ip.octets()),
    }
    message.extend_from_slice(&to.port().to_be_bytes());
    #[allow(clippy::cast_possible_truncation)]
    message.push(id.len() as u8);
    message.extend_from_slice(id);
    message.extend_from_slice(token);
    let mut signature = [0; SIGNATURE];
    signature.copy_from_slice(&accept.crypto.sign(&message)[..SIGNATURE]);
    signature
}
