//! Any `switchy_p2p` endpoint as a [`Backend`].
//!
//! Peer-to-peer endpoints authenticate peers and multiplex streams
//! themselves, so every channel a [`P2pBackend`] produces is a
//! [`Channel::Session`] passing the endpoint's connection through.
//!
//! Inbound connections are admitted before any handshake work (see
//! [`P2pBackend::with_admission`]) and their handshakes run concurrently,
//! at most [`MAX_PENDING_HANDSHAKES`] at once and each for at most
//! [`ACCEPT_HANDSHAKE_TIMEOUT`], so a peer that starts a handshake and goes
//! silent holds up nobody else.
//!
//! What happens underneath is the endpoint's to record: the backend passes
//! its endpoint's observer, relays and details through
//! ([`Backend::observer`], [`Backend::report`]) and each connection's
//! ([`Session::observer`], [`Session::details`]). Admission refusals happen
//! before the endpoint hands a connection over, so the endpoint's
//! `IncomingRefused` is the backend's own record of them, with why
//! (`refused by the admission policy`, or `busy: N handshakes running`); a handshake given
//! up past its timeout is the endpoint's `IncomingFailed` (every backend
//! records a handshake whose future is dropped as failed).

use std::io;
use std::time::Duration;
use switchy_thread::sync::atomic::{AtomicUsize, Ordering};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use switchy_async::task::{JoinHandle, spawn};
use switchy_p2p::{
    AddrHint, CloseReason, ConnectError, Connection, ConnectionEvent, DatagramError, Detail,
    Details, DialOptions, Endpoint, EndpointEvent, Incoming, IncomingAddr, Observer, PeerAddr,
    PeerId, RelayHints, RouteInfo, TransportLimits,
};

use crate::backend::{
    Backend, BoxRecvStream, BoxSendStream, Channel, DialContext, Session, unreachable_reason,
};
use crate::link::queue::Queue;
use crate::observe::{BackendReport, Security};

/// The name a [`P2pBackend`] has unless given another.
pub const DEFAULT_NAME: &str = "p2p";

/// The most inbound handshakes a [`P2pBackend`] runs at once by default;
/// connections arriving past it are refused before any handshake work.
pub const MAX_PENDING_HANDSHAKES: usize = 64;

/// How long an inbound handshake may take by default.
pub const ACCEPT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// What to do with an incoming connection, decided from where it came from
/// before any handshake work.
pub enum Admission {
    /// Run its handshake. `permit`, when given, is held until the handshake
    /// ends (a slot of a per-source quota, say).
    Accept {
        /// Dropped when the handshake ends, however it ends.
        permit: Option<Box<dyn Send>>,
    },
    /// Refuse it, telling the peer.
    Refuse,
    /// Drop it without answering.
    Ignore,
}

impl Admission {
    /// Run its handshake, holding nothing.
    #[must_use]
    pub const fn accept() -> Self {
        Self::Accept { permit: None }
    }
}

impl std::fmt::Debug for Admission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Accept { permit } => formatter
                .debug_struct("Accept")
                .field("permit", &permit.is_some())
                .finish(),
            Self::Refuse => formatter.write_str("Refuse"),
            Self::Ignore => formatter.write_str("Ignore"),
        }
    }
}

/// Decides each incoming connection's [`Admission`].
pub type Admit = Arc<dyn Fn(&IncomingAddr) -> Admission + Send + Sync>;

/// How a [`P2pBackend`] admits inbound connections.
#[derive(Clone)]
struct Admitting {
    admit: Option<Admit>,
    max_pending: usize,
    timeout: Duration,
}

/// The accept side, started on the first [`Backend::accept`].
struct Accepting {
    channels: Arc<Queue<Channel>>,
    pump: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Accepting {
    fn drop(&mut self) {
        if let Some(pump) = self
            .pump
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            pump.abort();
        }
    }
}

/// A `switchy_p2p` endpoint as a [`Backend`].
pub struct P2pBackend<E: Endpoint> {
    endpoint: E,
    name: String,
    lookup: bool,
    relays: RelayHints,
    limits: TransportLimits,
    security: Option<String>,
    admitting: Admitting,
    accepting: Accepting,
}

impl<E: Endpoint> std::fmt::Debug for P2pBackend<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("P2pBackend")
            .field("name", &self.name)
            .field("id", &self.endpoint.id())
            .field("lookup", &self.lookup)
            .field("relays", &self.relays)
            .finish_non_exhaustive()
    }
}

impl<E: Endpoint> P2pBackend<E> {
    /// `endpoint` as a backend named [`DEFAULT_NAME`], which reaches peers
    /// whose address has a hint the endpoint can dial
    /// ([`Endpoint::can_dial`]), or any peer when the endpoint looks peers up
    /// by id ([`Endpoint::can_look_up`]).
    #[must_use]
    pub fn new(endpoint: E) -> Self {
        Self {
            endpoint,
            name: DEFAULT_NAME.to_string(),
            lookup: false,
            relays: RelayHints::All,
            limits: TransportLimits::default(),
            security: None,
            admitting: Admitting {
                admit: None,
                max_pending: MAX_PENDING_HANDSHAKES,
                timeout: ACCEPT_HANDSHAKE_TIMEOUT,
            },
            accepting: Accepting {
                channels: Arc::new(Queue::new(None)),
                pump: Mutex::new(None),
            },
        }
    }

    /// This backend named `name`.
    #[must_use]
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Whether any address is worth a dial, whatever its hints (the
    /// endpoint finds peers some way it does not report).
    #[must_use]
    pub const fn with_lookup(mut self, lookup: bool) -> Self {
        self.lookup = lookup;
        self
    }

    /// Dial only through the relay hints `relays` lets through: a backend
    /// over an endpoint homed on some relays leaves the others to the
    /// endpoints homed there (see [`crate::homes`]). Every other hint is
    /// used as before, and an endpoint that looks peers up still may.
    #[must_use]
    pub fn with_relay_hints(mut self, relays: RelayHints) -> Self {
        self.relays = relays;
        self
    }

    /// The relay hints it dials through ([`Self::with_relay_hints`]).
    #[must_use]
    pub const fn relay_hints(&self) -> &RelayHints {
        &self.relays
    }

    /// Limits for the connections it dials when a dial sets none of its own
    /// (see [`crate::Connector::connect_with`]).
    #[must_use]
    pub const fn with_limits(mut self, limits: TransportLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Describe how its connections are secured as `description` (`"quic
    /// tls1.3"`) in [`Security::Native`]. Without one, a connection's
    /// `security` detail ([`Connection::details`]) describes it, when it has
    /// one.
    #[must_use]
    pub fn with_security_description(mut self, description: impl Into<String>) -> Self {
        self.security = Some(description.into());
        self
    }

    /// Admit inbound connections with `admit` (called with where each came
    /// from, before any handshake work), run at most `max_pending`
    /// handshakes at once (more are refused), and give each `timeout`.
    #[must_use]
    pub fn with_admission(
        mut self,
        admit: Option<Admit>,
        max_pending: usize,
        timeout: Duration,
    ) -> Self {
        self.admitting = Admitting {
            admit,
            max_pending: max_pending.max(1),
            timeout,
        };
        self
    }

    /// The endpoint.
    #[must_use]
    pub const fn endpoint(&self) -> &E {
        &self.endpoint
    }

    /// Start taking the endpoint's incoming connections, once.
    fn start_accepting(&self) {
        let mut pump = self
            .accepting
            .pump
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if pump.is_some() {
            return;
        }
        *pump = Some(spawn(accept_loop(
            self.endpoint.clone(),
            self.name.clone(),
            self.security.clone(),
            self.admitting.clone(),
            self.accepting.channels.clone(),
        )));
    }
}

/// Releases a handshake slot, and the admission's permit, when dropped.
struct Slot {
    pending: Arc<AtomicUsize>,
    _permit: Option<Box<dyn Send>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.pending.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Take `endpoint`'s incoming connections, admit them, and run each
/// admitted one's handshake in its own task, handing the connections that
/// come up to `channels`.
async fn accept_loop<E: Endpoint>(
    endpoint: E,
    name: String,
    security: Option<String>,
    admitting: Admitting,
    channels: Arc<Queue<Channel>>,
) {
    let pending = Arc::new(AtomicUsize::new(0));
    while let Some(incoming) = endpoint.accept().await {
        let remote = incoming.remote();
        let admission = admitting
            .admit
            .as_ref()
            .map_or_else(Admission::accept, |admit| admit(&remote));
        let permit = match admission {
            Admission::Accept { permit } => permit,
            Admission::Refuse => {
                log::debug!("{name}: refusing a connection from {remote:?}");
                incoming.refuse_with("refused by the admission policy");
                continue;
            }
            Admission::Ignore => {
                incoming.ignore();
                continue;
            }
        };
        if pending.load(Ordering::Acquire) >= admitting.max_pending {
            let reason = format!("busy: {} handshakes running", admitting.max_pending);
            log::debug!("{name}: {reason}; refusing a connection from {remote:?}");
            incoming.refuse_with(&reason);
            continue;
        }
        pending.fetch_add(1, Ordering::AcqRel);
        let slot = Slot {
            pending: pending.clone(),
            _permit: permit,
        };
        let (channels, name, limit, security) = (
            channels.clone(),
            name.clone(),
            admitting.timeout,
            security.clone(),
        );
        spawn(async move {
            let _slot = slot;
            match switchy_async::time::timeout(limit, incoming.accept()).await {
                Ok(Ok(connection)) => {
                    channels.push(Channel::Session(Box::new(P2pSession {
                        connection,
                        security,
                    })));
                }
                Ok(Err(error)) => {
                    log::debug!("{name}: incoming connection from {remote:?} failed: {error}");
                }
                Err(_) => {
                    log::debug!(
                        "{name}: incoming connection from {remote:?} did not finish its handshake within {limit:?}"
                    );
                }
            }
        });
    }
    channels.close();
}

#[async_trait]
impl<E: Endpoint> Backend for P2pBackend<E> {
    fn name(&self) -> &str {
        &self.name
    }

    fn can_reach(&self, addr: &PeerAddr) -> bool {
        self.reachability(addr).is_ok()
    }

    fn local_hints(&self) -> Vec<AddrHint> {
        self.endpoint.addr().hints
    }

    fn reachability(&self, addr: &PeerAddr) -> Result<Vec<AddrHint>, String> {
        if self.endpoint.is_closed() {
            return Err("the endpoint is closed".to_string());
        }
        // The hints it may use: a refusal names only those.
        let addr = addr.with_relays_from(&self.relays);
        let usable: Vec<AddrHint> = addr
            .hints
            .iter()
            .filter(|hint| self.endpoint.can_dial(hint))
            .cloned()
            .collect();
        if usable.is_empty() && !self.lookup && !self.endpoint.can_look_up() {
            return Err(unreachable_reason(&addr));
        }
        Ok(usable)
    }

    fn observer(&self) -> Option<Observer<EndpointEvent>> {
        Some(self.endpoint.observer())
    }

    /// The endpoint's hints, relays ([`Endpoint::status`]), details (with
    /// `bound`: its sockets, and `lookup`: whether it finds peers by id) and
    /// history.
    fn report(&self) -> BackendReport {
        let status = self.endpoint.status();
        let mut details = self.endpoint.details();
        details.insert(
            "bound".to_string(),
            Detail::List(status.bound.iter().copied().map(Detail::Addr).collect()),
        );
        details.insert(
            "lookup".to_string(),
            (self.lookup || self.endpoint.can_look_up()).into(),
        );
        BackendReport {
            name: self.name.clone(),
            hints: status.addr.hints,
            relays: status.relays,
            details,
            history: self.endpoint.observer().history(),
        }
    }

    async fn dial(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
        context: &DialContext,
    ) -> Result<Channel, ConnectError> {
        let limits = limits.or(&self.limits);
        let mut options = DialOptions::new();
        if let Some(attempt) = context.attempt {
            options = options.with_tag(attempt);
        }
        let addr = addr.with_relays_from(&self.relays);
        let connection = self
            .endpoint
            .connect_with(&addr, protocol, &limits, options)
            .await?;
        Ok(Channel::Session(Box::new(P2pSession {
            connection,
            security: self.security.clone(),
        })))
    }

    async fn accept(&self) -> Option<Channel> {
        self.start_accepting();
        self.accepting.channels.pop().await
    }

    fn set_protocols(&self, protocols: &[Vec<u8>]) -> io::Result<()> {
        self.endpoint.set_protocols(protocols.to_vec())
    }

    async fn close(&self) {
        self.endpoint.close().await;
        self.accepting.channels.close();
    }
}

/// A `switchy_p2p` connection as a [`Session`]: its observer and details
/// pass through, and it is secured natively ([`Security::Native`]).
#[derive(Clone)]
pub struct P2pSession<C: Connection> {
    connection: C,
    security: Option<String>,
}

impl<C: Connection> P2pSession<C> {
    /// `connection` as a session, its security described by its `security`
    /// detail, when it has one.
    #[must_use]
    pub const fn new(connection: C) -> Self {
        Self {
            connection,
            security: None,
        }
    }

    /// This session with its security described as `description`.
    #[must_use]
    pub fn with_security_description(mut self, description: impl Into<String>) -> Self {
        self.security = Some(description.into());
        self
    }

    /// The connection.
    #[must_use]
    pub const fn connection(&self) -> &C {
        &self.connection
    }
}

#[async_trait]
impl<C: Connection> Session for P2pSession<C> {
    fn peer(&self) -> PeerId {
        self.connection.remote_id()
    }

    fn protocol(&self) -> Vec<u8> {
        self.connection.protocol()
    }

    fn routes(&self) -> Vec<RouteInfo> {
        self.connection.routes()
    }

    fn observer(&self) -> Option<Observer<ConnectionEvent>> {
        Some(self.connection.observer())
    }

    fn details(&self) -> Details {
        self.connection.details()
    }

    fn security(&self) -> Security {
        let description =
            self.security
                .clone()
                .or_else(|| match self.connection.details().get("security") {
                    Some(Detail::Text(description)) => Some(description.clone()),
                    _ => None,
                });
        Security::Native { description }
    }

    async fn open_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        let (send, recv) = self.connection.open_bi().await?;
        Ok((Box::pin(send), Box::pin(recv)))
    }

    async fn accept_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        let (send, recv) = self.connection.accept_bi().await?;
        Ok((Box::pin(send), Box::pin(recv)))
    }

    fn max_datagram_size(&self) -> Option<usize> {
        self.connection.max_datagram_size()
    }

    fn incoming_stream_limit(&self) -> Option<usize> {
        self.connection
            .incoming_stream_limit()
            .and_then(|limit| usize::try_from(limit).ok())
    }

    fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError> {
        self.connection.send_datagram(data)
    }

    async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError> {
        self.connection.read_datagram().await
    }

    fn close(&self, code: u64, reason: &[u8]) {
        self.connection.close(code, reason);
    }

    fn close_reason(&self) -> Option<CloseReason> {
        self.connection.close_reason()
    }

    async fn closed(&self) -> CloseReason {
        self.connection.closed().await
    }
}
