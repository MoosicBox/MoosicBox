//! Seeing how a connector reaches its peers, and why.
//!
//! Three views, from the same records:
//!
//! * **Reports**: [`Connector::report`](crate::Connector::report) and
//!   [`Link::report`](crate::Link::report) snapshot everything now: each
//!   backend's reachability and details, each link's routes with every path
//!   and its measurements, how each route was secured, the latest route
//!   decision with every candidate's score by criterion (on the side that
//!   accepted the link, also the latest its peer, which leads the link,
//!   acted on and told it of: [`LinkReport::peer_decision`]), stream and
//!   byte counts, and the recent history. With the `serde` feature, reports
//!   serialize, so tools can print or ship them as they are.
//! * **Events**: [`Connector::observer`](crate::Connector::observer) and
//!   [`Link::observer`](crate::Link::observer) stream what happens as it
//!   happens: [`ConnectorEvent`]s (dial attempts per backend and why a
//!   backend was skipped, inbound channels, links opening and closing, and
//!   every backend's own [`EndpointEvent`]s), and [`LinkEvent`]s (routes
//!   joining, decisions and the peer's, switches, throttling with either
//!   side's evidence, the paths underneath each route changing). Each keeps a bounded history, so a link can be
//!   diagnosed after the fact; a reader that falls behind learns how many
//!   events it missed and never slows the link. A report's history keeps
//!   the connector's own events apart from its backends' (each in its
//!   [`BackendReport`]), so a chatty backend never pushes them out.
//!   Redials that keep failing the same way are coalesced into
//!   [`ConnectorEvent::RedialsRepeated`] summaries, so a backend that never
//!   reaches the peer does not push them out either. A connector's dial
//!   and its backend's own record of it (the backend's
//!   [`EndpointEvent::DialStarted`] and how it ended) carry the same number
//!   (the connector's `attempt`, the backend's `tag`), so they join exactly.
//! * **Counters**: [`ConnectorCounters`], per backend since the connector
//!   started: dials and their outcomes, inbound channels, routes by how
//!   they started (direct, relayed) and how many that started relayed went
//!   direct (`went_direct / routes["relayed"]` is the hole-punching success
//!   rate), switches by reason, throttling detected, bytes.
//!
//! Every event and log line names its link and route by id (`link=` and
//! `route=` in logs), so the three views and the logs line up. Secrets never
//! appear; peer ids and addresses do.
//!
//! [`LinkEvent`]: crate::LinkEvent

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use switchy_p2p::{
    AddrHint, CloseReason, ConnectError, ConnectionEvent, Details, EndpointEvent, IncomingAddr,
    Observed, PeerAddr, PeerId, RelayStatus, RouteInfo, RouteKind,
};

pub use crate::describe::DecisionScores;
use crate::link::{LinkEvent, LinkRoute};
pub use crate::status::ThrottledRoute;

/// Something that happened to a connector.
///
/// Dials carry an `attempt` number, unique within the connector, tying a
/// [`Connector::connect`](crate::Connector::connect)'s per-backend events
/// together. Backends that record their own dials record it too, as the
/// `tag` of their [`EndpointEvent::DialStarted`], `DialSucceeded` and
/// `DialFailed` (see [`crate::DialContext`]): a connector event
/// `DialStarted { attempt: n, backend: b, .. }` and backend `b`'s events with
/// `tag: Some(n)` are the same dial, and a route a dial brought up says its
/// attempt too ([`RouteReport::attempt`]).
///
/// # Redials that keep failing
///
/// A link redials backends without a route every
/// [`REDIAL_INTERVAL`](crate::link::REDIAL_INTERVAL), and one that cannot
/// reach the peer fails every time. So the history keeps its value, such
/// repeats are coalesced: a redial of a link that ends exactly as the link's
/// previous redial did (the same peer address, the same backends skipped
/// for the same reasons, dialed with the same hints and failing with the
/// same errors, the same final error) is left out of the history (the
/// connector's observer and its report alike), and
/// [`Self::RedialsRepeated`] summarizes the repeats instead: recorded at the
/// 1st, 2nd, 4th, 8th... repeat (so a thousand repeats leave ten), and once
/// more when the streak ends (a redial ends differently, or the link
/// closes) with repeats not yet summarized. The first failure, and every
/// change in how redials fail, is recorded in full, as are redials that
/// bring a channel up. [`ConnectorCounters`] still count every redial and
/// its dials.
///
/// A redial that starts while its link's previous redial had failed holds
/// its events until it ends (or until it brings a channel up), so live
/// readers see such a redial's events only then, stamped with that time
/// (their `elapsed` fields still say how long each step took).
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum ConnectorEvent {
    /// A connect (or a link's redial) started.
    ConnectStarted {
        /// The connect's number.
        attempt: u64,
        /// The link it redials for, when it is a redial.
        link: Option<u64>,
        /// The peer and the hints given.
        addr: PeerAddr,
        /// The protocol.
        protocol: Vec<u8>,
    },
    /// A backend was not tried for a connect.
    BackendSkipped {
        /// The connect's number.
        attempt: u64,
        /// The backend.
        backend: String,
        /// Why (no hint it can dial and no lookup, closed).
        reason: String,
    },
    /// A backend started dialing.
    DialStarted {
        /// The connect's number.
        attempt: u64,
        /// The backend.
        backend: String,
        /// The hints it was given that it can use.
        hints: Vec<AddrHint>,
    },
    /// A backend's dial produced a channel, before the link handshake.
    DialConnected {
        /// The connect's number.
        attempt: u64,
        /// The backend.
        backend: String,
        /// The route it connected over.
        route: RouteInfo,
        /// How the channel is secured.
        security: Security,
        /// How long the dial (and any pipe upgrade) took.
        elapsed: Duration,
    },
    /// A backend's dial failed.
    DialFailed {
        /// The connect's number.
        attempt: u64,
        /// The backend.
        backend: String,
        /// Why.
        error: ConnectError,
        /// How long it took to fail.
        elapsed: Duration,
    },
    /// A connect finished: the link it made or joined, or why it failed.
    ConnectFinished {
        /// The connect's number.
        attempt: u64,
        /// The link it redialed for, when it was a redial (as
        /// [`ConnectorEvent::ConnectStarted::link`] said).
        redial: Option<u64>,
        /// The link, when it succeeded.
        link: Option<u64>,
        /// The error returned, when it failed.
        error: Option<ConnectError>,
        /// How long it took.
        elapsed: Duration,
    },
    /// Redials of a link that failed exactly as the redial `like` did, and
    /// are left out of the history (see "Redials that keep failing" above).
    RedialsRepeated {
        /// The link.
        link: u64,
        /// The redial recorded in full that these repeat (the `attempt` of
        /// its events).
        like: u64,
        /// How many redials have repeated it so far (each summary of a
        /// streak counts from `like`, so the latest has the total).
        repeats: u64,
        /// The latest of them.
        last_attempt: u64,
        /// When the first of them ended.
        first_at: SystemTime,
        /// When the latest of them ended.
        last_at: SystemTime,
    },
    /// A backend accepted a channel from a peer.
    InboundAccepted {
        /// The backend.
        backend: String,
        /// The peer.
        peer: PeerId,
        /// The route.
        route: RouteInfo,
        /// How the channel is secured.
        security: Security,
    },
    /// A backend's inbound channel was refused or failed before joining a
    /// link (a failed upgrade, a full backlog, an unknown protocol).
    InboundFailed {
        /// The backend.
        backend: String,
        /// Where it came from, when known.
        from: Option<IncomingAddr>,
        /// Why.
        reason: String,
    },
    /// A channel came up (dialed, or accepted: see [`Self::DialConnected`]
    /// and [`Self::InboundAccepted`]) but did not join its link, and was
    /// closed: the link already has a live route on that backend, has
    /// [`MAX_ROUTES`](crate::link::MAX_ROUTES), or closed meanwhile.
    RouteRefused {
        /// The link it was for.
        link: u64,
        /// The backend.
        backend: String,
        /// The channel's route id (its generation) within the link.
        route: u32,
        /// Why.
        reason: String,
    },
    /// A link opened.
    LinkOpened {
        /// The link's id.
        link: u64,
        /// The peer.
        peer: PeerId,
        /// The protocol.
        protocol: Vec<u8>,
        /// Whether this side dialed it.
        dialer: bool,
    },
    /// A link closed.
    LinkClosed {
        /// The link's id.
        link: u64,
        /// Why.
        reason: CloseReason,
    },
    /// Something happened to a backend's endpoint (relays, its address).
    Backend {
        /// The backend.
        backend: String,
        /// What happened.
        event: EndpointEvent,
    },
}

/// How a channel is secured: who proved the peer's identity and what
/// encrypts it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "kind", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum Security {
    /// The backend's own session (QUIC's TLS, say) proved and encrypts it.
    Native {
        /// The backend's description (`"quic tls1.3"`), when it gives one.
        description: Option<String>,
    },
    /// The pipe was upgraded with a Noise handshake.
    Noise {
        /// The handshake pattern and suite (`"Noise_XX_25519_ChaChaPoly_BLAKE2s"`).
        protocol: String,
        /// How long the handshake took.
        handshake: Duration,
    },
    /// The pipe was already encrypted to the peer; the identity proof was
    /// bound to its channel binding instead of running Noise.
    PipeBound {
        /// How long the identity proof took.
        handshake: Duration,
    },
}

/// Why a link changed routes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum SwitchReason {
    /// Its first route.
    First,
    /// Another route scored better by enough ([`RoutePolicy::min_improvement`](crate::RoutePolicy::min_improvement)).
    Better,
    /// The current route failed.
    Failover,
    /// The current route was throttled.
    Throttled,
    /// The peer, which leads the link, moved it (this side accepted the
    /// link; the decision the peer sent, [`LinkReport::peer_decision`] and
    /// [`LinkEvent::PeerDecided`], says why).
    Peer,
}

/// One criterion's part of a candidate's score.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CriterionScore {
    /// The criterion, as [`Criterion`](crate::Criterion)'s `Display` names it.
    pub criterion: String,
    /// Its weight.
    pub weight: f64,
    /// Its score for the candidate, from 0 to 1.
    pub score: f64,
}

/// A route as the policy scored it.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScoredRoute {
    /// The route's id within the link.
    pub route: u32,
    /// Its backend.
    pub backend: String,
    /// How it reaches the peer.
    pub kind: RouteKind,
    /// Its round-trip time, when measured.
    pub rtt: Option<Duration>,
    /// Its measured throughput, in bytes per second.
    pub throughput: Option<u64>,
    /// Whether it is throttled.
    pub throttled: bool,
    /// The weighted total.
    pub total: f64,
    /// Each criterion's part.
    pub breakdown: Vec<CriterionScore>,
}

/// What a route decision concluded.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "outcome", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum DecisionOutcome {
    /// The current route is the best.
    Keep,
    /// Switch to the best.
    Switch {
        /// Why.
        reason: SwitchReason,
    },
    /// The best beats the current, but not by the policy's margin.
    NotBetterEnough {
        /// By how much (as a fraction of the current score) it beats it.
        improvement: f64,
    },
    /// The best beats the current, but has not for the policy's settle time.
    Settling {
        /// How much longer it must keep winning.
        remaining: Duration,
    },
}

/// One evaluation of a link's routes.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RouteDecision {
    /// When it was made.
    pub at: SystemTime,
    /// Every candidate, best first.
    pub candidates: Vec<ScoredRoute>,
    /// The route new streams went to before it.
    pub current: Option<u32>,
    /// The best candidate, by this side's scores.
    pub best: Option<u32>,
    /// The route new streams go to after it: the one switched to, for a
    /// switch (on the side that accepted the link, the route its peer moved
    /// it to, which need not be its own `best`; after a failover with only
    /// draining routes left, the draining route it fell back to), else the
    /// current one.
    pub chosen: Option<u32>,
    /// What it concluded.
    pub outcome: DecisionOutcome,
}

/// Who caught a route throttling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum ThrottleSource {
    /// This side measured it (it was sending on the route).
    Local,
    /// The peer measured it and reported it over the route's control
    /// stream (it was sending; often the side that accepted the link, which
    /// sends most of the bytes).
    Peer,
}

/// Evidence that a route is throttled (see the meter's docs on
/// [`LinkEvent::Throttled`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ThrottleEvidence {
    /// Who measured it. For [`ThrottleSource::Peer`], the evidence is the
    /// peer's own (its rates, round trips, hold and strikes), sent with its
    /// catch. A peer from before peers sent evidence reports only that the
    /// route is throttled and its throughput: then `rates` is that
    /// throughput (when it reported one), `rtt` and `min_rtt` are this
    /// side's, `hold` is zero (it counts as long as the peer reports it) and
    /// `strikes` is zero. Either way the route counts as throttled for as
    /// long as the peer reports it.
    pub source: ThrottleSource,
    /// The rates of the plateau, bytes per second, oldest first.
    pub rates: Vec<u64>,
    /// The round-trip time when detected.
    pub rtt: Option<Duration>,
    /// The lowest round-trip time seen on the route.
    pub min_rtt: Option<Duration>,
    /// How long the route counts as throttled.
    pub hold: Duration,
    /// How many times it has been caught.
    pub strikes: u32,
}

/// Stream and datagram counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrafficCounts {
    /// Streams open now.
    pub streams_open: u64,
    /// Streams this side opened.
    pub streams_opened: u64,
    /// Streams the peer opened.
    pub streams_accepted: u64,
    /// Bytes written to streams.
    pub bytes_sent: u64,
    /// Bytes read from streams.
    pub bytes_received: u64,
    /// Datagrams sent.
    pub datagrams_sent: u64,
    /// Datagrams received.
    pub datagrams_received: u64,
}

/// A route of a link, in a report.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RouteReport {
    /// The route, with every path and its measurements.
    pub route: LinkRoute,
    /// How it is secured.
    pub security: Security,
    /// When it joined the link.
    pub joined_at: SystemTime,
    /// The connector attempt that dialed it: the `attempt` of the
    /// [`ConnectorEvent::DialStarted`] and [`ConnectorEvent::DialConnected`]
    /// of its dial, and the `tag` of its backend's own dial events
    /// ([`EndpointEvent::DialStarted`], [`EndpointEvent::DialSucceeded`],
    /// whose `connection` is the backend session's id). `None` for a route
    /// this side accepted.
    #[cfg_attr(feature = "serde", serde(default))]
    pub attempt: Option<u64>,
    /// What went over it.
    pub traffic: TrafficCounts,
    /// The latest throttling evidence, while it counts as throttled: this
    /// side's, else the peer's report.
    pub throttle: Option<ThrottleEvidence>,
    /// What the backend knows about its session beyond the paths.
    pub details: Details,
    /// The session's own path events (hole punching, path changes), latest
    /// last.
    pub path_history: Vec<Observed<ConnectionEvent>>,
}

/// Everything about a link now.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LinkReport {
    /// Its id ([`Link::stable_id`](crate::Link::stable_id)).
    pub id: u64,
    /// The peer.
    pub peer: PeerId,
    /// The protocol.
    pub protocol: Vec<u8>,
    /// Whether this side dialed it.
    pub dialer: bool,
    /// When it opened.
    pub opened_at: SystemTime,
    /// Its routes, current first.
    pub routes: Vec<RouteReport>,
    /// The latest route decision this side made. On the side that
    /// accepted the link, which follows its peer, its switches are
    /// [`SwitchReason::Peer`]; [`Self::peer_decision`] says why.
    pub decision: Option<RouteDecision>,
    /// The latest route decision the peer acted on, as it told this side
    /// ([`LinkEvent::PeerDecided`]): only on the side that accepted the link
    /// (the dialer leads it), and only from a peer that shares its
    /// decisions (`None` with one from before).
    #[cfg_attr(feature = "serde", serde(default))]
    pub peer_decision: Option<RouteDecision>,
    /// What went over it, all routes together.
    pub traffic: TrafficCounts,
    /// Switches so far, by reason.
    pub switches: BTreeMap<SwitchReason, u64>,
    /// Why it closed, once it has.
    pub closed: Option<CloseReason>,
    /// Its recent events, oldest first.
    pub history: Vec<Observed<LinkEvent>>,
    /// This side's resumable streams on it, by kind (with the `resume`
    /// feature, once the link has used them; `None` otherwise).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub resumable: Option<ResumableReport>,
}

/// One side's resumable streams on a link (see `switchy_connect::resume`,
/// with the `resume` feature): the bytes they hold until the peer
/// acknowledges them, and each kind's streams.
///
/// Deserialized, a field it lacks (a report from an older version) is zero.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct ResumableReport {
    /// Bytes held unacknowledged now, every stream together.
    pub buffered: u64,
    /// The most they hold before each stream slows to a frame at a time
    /// (the link budget).
    pub budget: u64,
    /// Every configured kind, in configuration order.
    pub kinds: Vec<ResumableKindReport>,
}

/// One kind's resumable streams in a [`ResumableReport`].
///
/// Deserialized, a field it lacks (a report from an older version) is zero.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct ResumableKindReport {
    /// The kind's id on the wire.
    pub id: u8,
    /// Its name.
    pub kind: String,
    /// Streams open now.
    pub open: u64,
    /// Streams opened (or accepted) since the link started.
    pub opened: u64,
    /// Bytes this side's applications wrote to them.
    pub bytes_sent: u64,
    /// Bytes this side's applications read from them.
    pub bytes_received: u64,
    /// Bytes they hold unacknowledged now.
    pub buffered: u64,
    /// Streams holding data back now (their window or the link budget is
    /// full while the application has more to send).
    pub held_back: u64,
}

/// A backend, in a report.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BackendReport {
    /// Its name.
    pub name: String,
    /// The hints it gives peers.
    pub hints: Vec<AddrHint>,
    /// Its relays, when it has any.
    pub relays: Vec<RelayStatus>,
    /// What it knows beyond that, by name.
    pub details: Details,
    /// Its endpoint's recent events, when it has an endpoint.
    pub history: Vec<Observed<EndpointEvent>>,
}

/// One backend's counts since the connector started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BackendCounters {
    /// Dials started.
    pub dials: u64,
    /// Dials that produced a channel.
    pub dials_connected: u64,
    /// Dials that failed.
    pub dials_failed: u64,
    /// Connects it was skipped for.
    pub skipped: u64,
    /// Inbound channels accepted.
    pub inbound: u64,
    /// Inbound channels refused or failed.
    pub inbound_failed: u64,
    /// Channels (dialed or accepted) that came up but were closed instead of
    /// joining their link ([`ConnectorEvent::RouteRefused`]).
    pub routes_refused: u64,
    /// Routes that joined a link, by how their session reached the peer
    /// when it started: `direct`, `relayed`, or the `Other` kind's name. A
    /// session that started relayed and punched through before it joined
    /// counts as `relayed`.
    pub routes: BTreeMap<String, u64>,
    /// Of the routes counted `relayed`, those that went direct (hole
    /// punches), each once: `went_direct / routes["relayed"]` is the
    /// hole-punching success rate.
    pub went_direct: u64,
    /// Times a route of it was caught throttling, by this side or as the
    /// peer reported ([`LinkEvent::Throttled`] events recorded).
    pub throttled: u64,
    /// Bytes sent over its routes.
    pub bytes_sent: u64,
    /// Bytes received over its routes.
    pub bytes_received: u64,
}

/// A connector's counts since it started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ConnectorCounters {
    /// Connects started by [`Connector::connect`](crate::Connector::connect)
    /// (redials are counted apart).
    pub connects: u64,
    /// Of those, connects that failed on every backend.
    pub connects_failed: u64,
    /// Redials a link started on its own: rounds after it lost every route,
    /// and the periodic redials of backends without a live route
    /// ([`REDIAL_INTERVAL`](crate::link::REDIAL_INTERVAL)).
    /// Every one is counted, including the repeats the history leaves out
    /// ([`ConnectorEvent::RedialsRepeated`]).
    pub redials: u64,
    /// Of those, redials that failed on every backend (a periodic redial of
    /// a backend that cannot reach the peer fails every time).
    pub redials_failed: u64,
    /// Links opened (dialed and accepted).
    pub links_opened: u64,
    /// Links closed.
    pub links_closed: u64,
    /// Route switches, by reason.
    pub switches: BTreeMap<SwitchReason, u64>,
    /// Per backend, by name.
    pub backends: BTreeMap<String, BackendCounters>,
}

/// Everything about a connector now.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ConnectorReport {
    /// Its identity.
    pub id: PeerId,
    /// Its address, as peers should be told it.
    pub addr: PeerAddr,
    /// When it started.
    pub started_at: SystemTime,
    /// Its backends.
    pub backends: Vec<BackendReport>,
    /// Its open links.
    pub links: Vec<LinkReport>,
    /// Its counts.
    pub counters: ConnectorCounters,
    /// Its own recent events, oldest first: not its backends' (each
    /// backend's are in its [`BackendReport::history`]), so they never push
    /// the connector's out.
    pub history: Vec<Observed<ConnectorEvent>>,
}
