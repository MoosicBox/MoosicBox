//! A backend fed its channels by someone else.
//!
//! Sometimes the connector is not what accepts connections: a listener the
//! application already runs owns the endpoint (its protocols, its accept
//! loop, admission checks of its own before any link handshake), and only
//! hands the connections meant for links to the connector. A
//! [`FedBackend`] is that hand-over: it never dials, and its
//! [`Backend::accept`] yields the channels its [`Feed`] is given, so they
//! join or start links like channels any other backend accepted (put to the
//! connector's [`Admission`](crate::admission::Admission) first).
//!
//! It still reports as the endpoint it stands for, when given one
//! ([`FedBackend::over`]): that endpoint's hints are the connector's
//! address, and its events and relays are in the connector's reports.
//!
//! ```no_run
//! # fn run(endpoint: impl switchy_p2p::Endpoint, session: Box<dyn switchy_connect::Session>) {
//! use std::sync::Arc;
//! use switchy_connect::Channel;
//! use switchy_connect::fed::FedBackend;
//!
//! let (backend, feed) = FedBackend::over("relays", endpoint);
//! // ... a connector over `Arc::new(backend)` ...
//! // The listener hands over a connection for links:
//! if feed.offer(Channel::Session(session)).is_err() {
//!     // The connector is closed.
//! }
//! # }
//! ```

use std::io;
use std::sync::Arc;

use async_trait::async_trait;
use switchy_p2p::{
    AddrHint, ConnectError, Detail, Details, Endpoint, EndpointEvent, Observer, PeerAddr,
    TransportLimits,
};

use crate::backend::{Backend, Channel, DialContext};
use crate::link::queue::Queue;
use crate::observe::BackendReport;

/// Why a [`FedBackend`] cannot reach a peer: it never dials.
pub const DOES_NOT_DIAL: &str = "this backend does not dial: its channels are handed to it";

/// What a [`FedBackend`] reports as, beyond its name.
trait Describe: Send + Sync + 'static {
    fn hints(&self) -> Vec<AddrHint>;
    fn observer(&self) -> Option<Observer<EndpointEvent>>;
    fn report(&self, name: &str) -> BackendReport;
}

/// An endpoint a [`FedBackend`] stands for.
struct OverEndpoint<E>(E);

impl<E: Endpoint> Describe for OverEndpoint<E> {
    fn hints(&self) -> Vec<AddrHint> {
        self.0.addr().hints
    }

    fn observer(&self) -> Option<Observer<EndpointEvent>> {
        Some(self.0.observer())
    }

    fn report(&self, name: &str) -> BackendReport {
        let status = self.0.status();
        let mut details = self.0.details();
        details.insert(
            "bound".to_owned(),
            Detail::List(status.bound.iter().copied().map(Detail::Addr).collect()),
        );
        BackendReport {
            name: name.to_owned(),
            hints: status.addr.hints,
            relays: status.relays,
            details,
            history: self.0.observer().history(),
        }
    }
}

/// A backend whose inbound channels are handed to it through a [`Feed`],
/// and that never dials (see the [module documentation](self)).
pub struct FedBackend {
    name: String,
    describe: Option<Box<dyn Describe>>,
    channels: Arc<Queue<Channel>>,
}

impl std::fmt::Debug for FedBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FedBackend")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// What hands a [`FedBackend`] its channels. Clones feed the same backend.
#[derive(Clone)]
pub struct Feed {
    channels: Arc<Queue<Channel>>,
}

impl std::fmt::Debug for Feed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Feed").finish_non_exhaustive()
    }
}

impl Feed {
    /// Hand `channel` to the backend, for its connector to accept.
    ///
    /// # Errors
    ///
    /// * `channel` itself, once the backend is closed (its connector
    ///   closed), for the caller to close as it sees fit
    pub fn offer(&self, channel: Channel) -> Result<(), Box<Channel>> {
        self.channels
            .try_push(channel, usize::MAX)
            .map_err(Box::new)
    }

    /// Whether the backend is closed, so nothing offered is taken.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.channels.is_closed()
    }
}

impl FedBackend {
    /// A backend named `name` with no address of its own (no hints, events
    /// or relays in reports), and the feed that hands it channels.
    #[must_use]
    pub fn new(name: impl Into<String>) -> (Self, Feed) {
        Self::with(name.into(), None)
    }

    /// A backend named `name` standing for `endpoint`, which someone else
    /// accepts on: its hints, events, relays and details (with `bound`, its
    /// sockets) are the backend's. The endpoint's protocols stay its
    /// owner's to set.
    #[must_use]
    pub fn over<E: Endpoint>(name: impl Into<String>, endpoint: E) -> (Self, Feed) {
        Self::with(name.into(), Some(Box::new(OverEndpoint(endpoint))))
    }

    fn with(name: String, describe: Option<Box<dyn Describe>>) -> (Self, Feed) {
        let channels = Arc::new(Queue::new(None));
        let feed = Feed {
            channels: Arc::clone(&channels),
        };
        (
            Self {
                name,
                describe,
                channels,
            },
            feed,
        )
    }

    /// Another feed for it.
    #[must_use]
    pub fn feed(&self) -> Feed {
        Feed {
            channels: Arc::clone(&self.channels),
        }
    }
}

#[async_trait]
impl Backend for FedBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn can_reach(&self, _addr: &PeerAddr) -> bool {
        false
    }

    fn local_hints(&self) -> Vec<AddrHint> {
        self.describe
            .as_ref()
            .map_or_else(Vec::new, |describe| describe.hints())
    }

    fn reachability(&self, _addr: &PeerAddr) -> Result<Vec<AddrHint>, String> {
        Err(DOES_NOT_DIAL.to_owned())
    }

    fn observer(&self) -> Option<Observer<EndpointEvent>> {
        self.describe
            .as_ref()
            .and_then(|describe| describe.observer())
    }

    /// The endpoint's report ([`FedBackend::over`]), else its name alone.
    fn report(&self) -> BackendReport {
        self.describe.as_ref().map_or_else(
            || BackendReport {
                name: self.name.clone(),
                hints: Vec::new(),
                relays: Vec::new(),
                details: Details::new(),
                history: Vec::new(),
            },
            |describe| describe.report(&self.name),
        )
    }

    async fn dial(
        &self,
        _addr: &PeerAddr,
        _protocol: &[u8],
        _limits: &TransportLimits,
        _context: &DialContext,
    ) -> Result<Channel, ConnectError> {
        Err(ConnectError::dial(DOES_NOT_DIAL))
    }

    async fn accept(&self) -> Option<Channel> {
        self.channels.pop().await
    }

    fn set_protocols(&self, _protocols: &[Vec<u8>]) -> io::Result<()> {
        // Whoever accepts on the endpoint sets its protocols.
        Ok(())
    }

    async fn close(&self) {
        self.channels.close();
    }
}
