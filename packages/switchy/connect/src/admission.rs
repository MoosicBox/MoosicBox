//! Deciding which peers may join links accepted here.
//!
//! A connector accepts every channel a peer opens for one of its protocols
//! unless it has an [`Admission`] ([`Connector::with_admission`]). With one,
//! each inbound channel is put to it after the channel's link handshake has
//! named the link, and before the channel joins that link or starts it:
//!
//! * A refused channel never joins a link, so no byte of the application's
//!   crosses it. Its session is closed with the [`Refusal`]'s code and
//!   reason, which the dialing side reads from its
//!   [`ConnectError::closed`](switchy_p2p::ConnectError::closed) (or, for a
//!   route a link already has, from its
//!   [`LinkEvent::RouteRefused`](crate::LinkEvent::RouteRefused)).
//! * An admitted channel that starts a link applies the [`Admitted`]'s
//!   choices to the link before [`Connector::accept`] hands it out: its
//!   grant ([`Link::grant`]) and, with the `resume` feature, each kind's
//!   resumable stream limit for that link, so the peer is never offered more
//!   than the admission allows, not even for a moment.
//! * Whatever the [`Admitted`] holds ([`Admitted::holding`]) lives as long
//!   as the channel: a slot from a semaphore, a guard that unregisters the
//!   channel when it closes.
//!
//! A backend that proved more about a channel than the peer's key (a
//! device that vouched for an ephemeral key, a token checked during its own
//! handshake) attaches it as a [`Credential`] to the session it hands over
//! ([`Credentialed`]), and the admission reads it from
//! [`PeerInfo::credential`].
//!
//! ```
//! use switchy_connect::admission::{Admitted, PeerInfo, Refusal};
//!
//! // Only links for one protocol, from peers on an allow list.
//! fn admit(peer: &PeerInfo, allowed: &[switchy_p2p::PeerId]) -> Result<Admitted, Refusal> {
//!     if peer.protocol != b"example/1" {
//!         return Err(Refusal::new(0x10, "unknown protocol"));
//!     }
//!     if !allowed.contains(&peer.peer) {
//!         return Err(Refusal::new(0x11, "not allowed"));
//!     }
//!     Ok(Admitted::new())
//! }
//! ```
//!
//! [`Connector::with_admission`]: crate::Connector::with_admission
//! [`Connector::accept`]: crate::Connector::accept
//! [`Link::grant`]: crate::Link::grant

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use switchy_p2p::{
    CloseReason, ConnectionEvent, DatagramError, Details, Observer, PeerId, RouteInfo,
};

use crate::backend::{BoxRecvStream, BoxSendStream, Session};
use crate::observe::Security;

/// Something a backend or an admission proved about a peer, of any type the
/// application chooses; cheap to clone.
#[derive(Clone)]
pub struct Credential(Arc<dyn Any + Send + Sync>);

impl Credential {
    /// `value` as a credential.
    #[must_use]
    pub fn new(value: impl Any + Send + Sync) -> Self {
        Self(Arc::new(value))
    }

    /// The value, when it is a `T`.
    #[must_use]
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Credential").finish_non_exhaustive()
    }
}

/// An inbound channel asking to join a link, as an [`Admission`] sees it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct PeerInfo {
    /// The peer, as its channel proved it.
    pub peer: PeerId,
    /// The protocol the link is for (without the link prefix).
    pub protocol: Vec<u8>,
    /// The backend the channel came in on ([`Backend::name`](crate::Backend::name)).
    pub backend: String,
    /// How the channel reaches the peer, when its session says.
    pub route: Option<RouteInfo>,
    /// What the backend proved about the channel beyond the peer's key
    /// ([`Credentialed`]), if anything.
    pub credential: Option<Credential>,
    /// The link the channel joins ([`Link::stable_id`](crate::Link::stable_id));
    /// `None` when it starts a new one. A channel racing the first channel
    /// of its link may be told it starts the link and then join it: what it
    /// was admitted with for the link is then dropped.
    pub joins: Option<u64>,
}

/// Why an [`Admission`] refused a channel: the application close code and
/// reason its session is closed with.
///
/// The link layer's own codes ([`ROUTE_RETIRED`](crate::link::ROUTE_RETIRED),
/// [`LINK_LOST`](crate::link::LINK_LOST)) mean other things to the peer;
/// choose others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The application close code.
    pub code: u64,
    /// The reason, as the peer reads it.
    pub reason: Vec<u8>,
}

impl Refusal {
    /// A refusal with `code` and `reason`.
    #[must_use]
    pub fn new(code: u64, reason: impl Into<Vec<u8>>) -> Self {
        Self {
            code,
            reason: reason.into(),
        }
    }

    /// The refusal a dial failed with, when the peer closed it with an
    /// application code (an [`Admission`]'s refusal, say).
    #[must_use]
    pub fn of(error: &switchy_p2p::ConnectError) -> Option<Self> {
        match error.closed.as_ref()? {
            CloseReason::ApplicationClosed { code, reason } => Some(Self {
                code: *code,
                reason: reason.clone(),
            }),
            _ => None,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "refused ({}): {}",
            self.code,
            String::from_utf8_lossy(&self.reason).escape_debug()
        )
    }
}

impl std::error::Error for Refusal {}

/// What an admitted channel brings: what it holds while it lives and, when
/// it starts a link, what that link is given.
#[derive(Default)]
pub struct Admitted {
    pub(crate) hold: Option<Box<dyn Any + Send + Sync>>,
    pub(crate) grant: Option<Credential>,
    #[cfg(feature = "resume")]
    pub(crate) accept_limits: Vec<(crate::resume::KindId, Option<usize>)>,
}

impl fmt::Debug for Admitted {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = formatter.debug_struct("Admitted");
        debug
            .field("holds", &self.hold.is_some())
            .field("grant", &self.grant);
        #[cfg(feature = "resume")]
        debug.field("accept_limits", &self.accept_limits);
        debug.finish()
    }
}

impl Admitted {
    /// Admitted, with nothing held or granted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Hold `value` as long as the channel lives (until its session
    /// closes), then drop it.
    #[must_use]
    pub fn holding(mut self, value: impl Any + Send + Sync) -> Self {
        self.hold = Some(Box::new(value));
        self
    }

    /// Give the link this channel starts `grant` ([`Link::grant`](crate::Link::grant)):
    /// who the admission decided the peer is, say. Ignored for a channel
    /// that joins a link.
    #[must_use]
    pub fn with_grant(mut self, grant: impl Any + Send + Sync) -> Self {
        self.grant = Some(Credential::new(grant));
        self
    }

    /// Take up to `limit` resumable streams of `kind` at once on the link
    /// this channel starts, or none (`None`), from before the link answers
    /// any ([`Link::set_accept_limit`](crate::Link::set_accept_limit)).
    /// Ignored for a channel that joins a link.
    #[cfg(feature = "resume")]
    #[must_use]
    pub fn with_accept_limit(mut self, kind: crate::resume::KindId, limit: Option<usize>) -> Self {
        self.accept_limits.push((kind, limit));
        self
    }
}

/// Decides, per inbound channel, whether a peer may join a link accepted
/// here (see the [module documentation](self)).
///
/// Any `Fn(&PeerInfo) -> Result<Admitted, Refusal>` is one.
#[async_trait]
pub trait Admission: Send + Sync + 'static {
    /// Admit the channel `peer` describes, or refuse it.
    ///
    /// # Errors
    ///
    /// * The [`Refusal`] its session is closed with
    async fn admit(&self, peer: &PeerInfo) -> Result<Admitted, Refusal>;
}

#[async_trait]
impl<F> Admission for F
where
    F: Fn(&PeerInfo) -> Result<Admitted, Refusal> + Send + Sync + 'static,
{
    async fn admit(&self, peer: &PeerInfo) -> Result<Admitted, Refusal> {
        self(peer)
    }
}

/// A session with a [`Credential`] its backend attached
/// ([`Session::credential`]); everything else is the session's.
pub struct Credentialed {
    session: Box<dyn Session>,
    credential: Credential,
}

impl Credentialed {
    /// `session`, carrying `credential`.
    #[must_use]
    pub fn new(session: Box<dyn Session>, credential: Credential) -> Self {
        Self {
            session,
            credential,
        }
    }
}

#[async_trait]
impl Session for Credentialed {
    fn peer(&self) -> PeerId {
        self.session.peer()
    }

    fn protocol(&self) -> Vec<u8> {
        self.session.protocol()
    }

    fn routes(&self) -> Vec<RouteInfo> {
        self.session.routes()
    }

    fn observer(&self) -> Option<Observer<ConnectionEvent>> {
        self.session.observer()
    }

    fn details(&self) -> Details {
        self.session.details()
    }

    fn security(&self) -> Security {
        self.session.security()
    }

    fn credential(&self) -> Option<Credential> {
        Some(self.credential.clone())
    }

    async fn open_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        self.session.open_bi().await
    }

    async fn accept_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        self.session.accept_bi().await
    }

    fn max_datagram_size(&self) -> Option<usize> {
        self.session.max_datagram_size()
    }

    fn incoming_stream_limit(&self) -> Option<usize> {
        self.session.incoming_stream_limit()
    }

    fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError> {
        self.session.send_datagram(data)
    }

    async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError> {
        self.session.read_datagram().await
    }

    fn close(&self, code: u64, reason: &[u8]) {
        self.session.close(code, reason);
    }

    fn close_reason(&self) -> Option<CloseReason> {
        self.session.close_reason()
    }

    async fn closed(&self) -> CloseReason {
        self.session.closed().await
    }
}
