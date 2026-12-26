//! Byte streams that outlive the route under them (the `resume` feature).
//!
//! A [`Link`](crate::Link) survives losing a route, but a stream it hands
//! out stays on the route it opened on and fails with it, and a stream that
//! lives for minutes or hours would break whenever the link moves away from
//! a failing or throttled route. A resumable stream is one logical byte
//! stream carried by a carrier stream at a time: when the carrier fails, or
//! the link moves to another route, the opening side opens a new carrier on
//! the link's current route and both sides carry on from where the other one
//! got to, so the bytes each side reads are exactly the bytes the other
//! wrote, in order, with no gap and no repeat.
//!
//! ```no_run
//! # async fn run(link: switchy_connect::Link) -> std::io::Result<()> {
//! use switchy_async::io::AsyncWriteExt as _;
//! // The dialing side opens a stream of the default kind.
//! let mut stream = link.open_resumable(switchy_connect::resume::DEFAULT_KIND).await?;
//! stream.write_all(b"hello").await?;
//! # Ok(()) }
//! # async fn serve(link: switchy_connect::Link) {
//! // The accepting side takes each stream with its kind.
//! while let Some((kind, stream)) = link.accept_resumable().await {
//!     // dispatch `stream` by `kind`
//! #   let _ = (kind, stream);
//! }
//! # }
//! ```
//!
//! # Kinds
//!
//! Every stream has a kind ([`KindId`], an application-defined byte), which
//! the opener names when it opens the stream and the acceptor hands over
//! with it, so the accepting side dispatches each stream by what it carries.
//! [`ResumeConfig::kinds`] describes each kind ([`StreamKind`]): its name in
//! reports, its window, and how many streams of it an acceptor takes at once
//! on one link. An acceptor takes only the kinds it accepts, each up to its
//! own limit ([`Link::set_accept_limit`](crate::Link::set_accept_limit)
//! changes one link's); an opener asks which with
//! [`Link::peer_accepts`](crate::Link::peer_accepts) before it opens a kind
//! other than the default one ([`ResumeConfig::default_kind`]).
//!
//! The configuration is the connector's
//! ([`Connector::set_resume`](crate::Connector::set_resume)); both sides
//! must agree on each kind's window (the receiver refuses a peer that sends
//! past it).
//!
//! # Flow control and budgets
//!
//! Both sides keep what they wrote until the other acknowledges reading it
//! (at most the kind's window; past that, writing waits), and number every
//! byte by its offset in the stream. All streams of one link side share a
//! [`Ledger`]: it counts each kind's streams and bytes, and bounds the
//! bytes they hold unacknowledged together ([`ResumeConfig::link_budget`];
//! past it, each stream sends at most a frame at a time until
//! acknowledgements free some).
//!
//! A stream whose window or the link budget is full while its application
//! has more to send holds that data back, and reports so through the
//! link's [`HoldBack`]: the link's meter sees paced resumable traffic as
//! demand on the route without any application plumbing, and the report
//! clears as soon as the stream can send again.
//!
//! A route's transport may bound how many streams the peer has open on it
//! at once ([`Session::incoming_stream_limit`](crate::Session::incoming_stream_limit),
//! or [`ResumeConfig::stream_credit`] when the backend does not say), and a
//! peer opening past that waits instead of failing. The acceptor keeps
//! every resumable stream of the link within that credit, less the streams
//! the link needs for itself ([`ResumeConfig::reserved_streams`]): a new
//! stream past it is refused as busy at once, so streams within the limits
//! always find credit, also when every stream reopens its carrier on a new
//! route at once. [`ResumeConfig::fits`] checks a configuration's limits
//! against a credit.
//!
//! # Resuming
//!
//! A new carrier starts with a header naming the stream and how much of the
//! other side's bytes this side has received; the answer says the same back;
//! each side then sends again everything past what the other received.
//! Bytes that arrive twice (on the old carrier and again on the new one) are
//! dropped by offset. The application sees an ordinary in-memory duplex
//! stream; a task per stream moves its bytes to and from the carriers. A
//! stream that has no carrier for longer than [`ResumeConfig::resume_window`]
//! fails: the application reads its end and writes fail.
//!
//! # Wire format
//!
//! ```text
//! opener -> acceptor  tag (4) | op | stream id (16) | received (u64) [| kind (u8)]
//!   op 0  a new stream of the default kind (no kind byte)
//!   op 1  a new carrier for an open stream (no kind byte)
//!   op 2  a new stream of the kind that follows
//!   op 3  which kinds do you take? (stream id and received are zero)
//! acceptor -> opener  status (0 ok, 1 unknown, 2 busy, 3 unsupported kind) | received (u64)
//!   after op 3: count (u8) | kinds (count bytes), then the acceptor finishes
//! then frames, both ways:
//!   1 data   | offset (u64) | length (u32) | bytes
//!   2 ack    | delivered (u64) | end delivered (u8)
//!   3 end    | offset (u64)
//!   4 reset
//! ```
//!
//! The tag is [`ResumeConfig::tag`]. An acceptor that reads only ops 0 and
//! 1 (one from before kinds) closes the carrier of any other op without
//! answering, which [`accepted_kinds`] reports as [`Accepts::Unanswered`],
//! so the opener knows to carry other kinds some other way.
//!
//! Integers are big-endian. Acknowledgements count bytes the application
//! has read, so a side never holds more than a window of the other's bytes
//! unread (twice that across a resume).
//!
//! # Without a link
//!
//! [`open`], [`accepted_kinds`] and [`Acceptor`] run the same streams over
//! any carriers an [`Opener`] provides (a test's in-memory pipes, another
//! multiplexed transport).

mod ledger;
mod link;
mod stream;
mod wire;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::time::Duration;
use switchy_thread::sync::atomic::{AtomicBool, Ordering};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use switchy_async::io::{
    AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, DuplexStream,
};
use switchy_async::sync::{mpsc, watch};
use switchy_async::time::{Instant, timeout};

pub use self::ledger::Ledger;
pub(crate) use self::link::LinkStreams;
use self::stream::{Attach, Driven, Side, Stream, spawn_stream};
use self::wire::{
    Header, OP_KINDS, OP_RESUME, STATUS_BUSY, STATUS_OK, STATUS_UNKNOWN, STATUS_UNSUPPORTED,
    kinds_reply, protocol_error, reply,
};
use crate::link::HoldBack;
pub use crate::observe::{ResumableKindReport, ResumableReport};

/// A stream kind's id on the wire, chosen by the application.
pub type KindId = u8;

/// A logical stream's name on its link, chosen at random by the opener.
pub type StreamId = [u8; 16];

/// [`ResumeConfig::tag`] by default.
pub const DEFAULT_TAG: [u8; 4] = *b"SRS1";
/// The kind of [`ResumeConfig::default`], and its default kind.
pub const DEFAULT_KIND: KindId = 0;
/// [`StreamKind::window`] by default: the most of its own bytes a stream
/// holds unacknowledged.
pub const DEFAULT_WINDOW: usize = 2 * 1024 * 1024;
/// [`StreamKind::accept`] by default: streams of a kind an acceptor takes on
/// one link at once.
pub const DEFAULT_ACCEPT_LIMIT: usize = 20;
/// [`ResumeConfig::link_budget`] by default.
pub const LINK_BUDGET: usize = 8 * 1024 * 1024;
/// [`ResumeConfig::resume_window`] by default: a link's own reconnect
/// window ([`crate::link::RECONNECT_WINDOW`]), after which the link is gone
/// anyway.
pub const RESUME_WINDOW: Duration = Duration::from_secs(30);
/// [`ResumeConfig::handshake_timeout`] by default.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest data frame.
pub const MAX_FRAME: usize = wire::MAX_FRAME;

/// Carriers of one link an acceptor sets up at once.
const MAX_PENDING_CARRIERS: usize = 16;

/// Resumes of one link's streams an acceptor takes in a burst; past it,
/// [`RESUMES_PER_SECOND`] (a resume past that is refused as busy, and the
/// opener tries again later). A link that moves resumes each of its
/// streams once.
const RESUME_BURST: u64 = 64;
/// Resumes per second an acceptor takes once its burst is spent.
const RESUMES_PER_SECOND: u64 = 16;

/// A token bucket for one link's resumes, in millionths of a token.
struct Resumes {
    micro_tokens: u64,
    at: Instant,
}

impl Resumes {
    const WHOLE: u64 = 1_000_000;

    fn new() -> Self {
        Self {
            micro_tokens: RESUME_BURST * Self::WHOLE,
            at: Instant::now(),
        }
    }

    /// Take a token, unless none is left.
    fn take(&mut self) -> bool {
        let now = Instant::now();
        let elapsed =
            u64::try_from(now.saturating_duration_since(self.at).as_micros()).unwrap_or(u64::MAX);
        self.at = now;
        self.micro_tokens = elapsed
            .saturating_mul(RESUMES_PER_SECOND)
            .saturating_add(self.micro_tokens)
            .min(RESUME_BURST * Self::WHOLE);
        if self.micro_tokens >= Self::WHOLE {
            self.micro_tokens -= Self::WHOLE;
            true
        } else {
            false
        }
    }
}

/// One kind of stream: what an application's streams of it carry decides
/// who serves them on the accepting side.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StreamKind {
    /// Its id on the wire.
    pub id: KindId,
    /// Its name in reports and logs.
    pub name: String,
    /// The most of its own bytes a stream of this kind holds
    /// unacknowledged; both sides must agree on it.
    pub window: usize,
    /// How many streams of it an acceptor takes on one link at once;
    /// `None`: it takes none (and does not list the kind as taken).
    pub accept: Option<usize>,
}

impl StreamKind {
    /// Kind `id`, called `name`, with [`DEFAULT_WINDOW`], accepted up to
    /// [`DEFAULT_ACCEPT_LIMIT`] at once.
    #[must_use]
    pub fn new(id: KindId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            window: DEFAULT_WINDOW,
            accept: Some(DEFAULT_ACCEPT_LIMIT),
        }
    }

    /// This kind with `window` ([`Self::window`]).
    #[must_use]
    pub const fn with_window(mut self, window: usize) -> Self {
        self.window = window;
        self
    }

    /// This kind accepted up to `limit` at once on a link, or not at all
    /// (`None`; [`Self::accept`]).
    #[must_use]
    pub const fn with_accept(mut self, limit: Option<usize>) -> Self {
        self.accept = limit;
        self
    }
}

/// How a connector's resumable streams behave. The default has one kind
/// ([`DEFAULT_KIND`], `default`) and today's limits; every field has a
/// `with_` method.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ResumeConfig {
    /// The 4 bytes every carrier header starts with: peers with different
    /// tags do not understand each other.
    pub tag: [u8; 4],
    /// Every kind, in the order acceptors list them.
    pub kinds: Vec<StreamKind>,
    /// The kind a new stream gets without a kind byte (op 0): what openers
    /// that predate kinds open.
    pub default_kind: KindId,
    /// The most bytes all streams of one link side hold unacknowledged
    /// together ([`Ledger`]).
    pub link_budget: usize,
    /// How long a stream waits for a carrier before it fails.
    pub resume_window: Duration,
    /// How long a carrier's header (and its answer) may take.
    pub handshake_timeout: Duration,
    /// The streams a peer may have open on one route at once, for routes
    /// whose backend does not say
    /// ([`Session::incoming_stream_limit`](crate::Session::incoming_stream_limit));
    /// `None`: no limit beyond each kind's.
    pub stream_credit: Option<usize>,
    /// The streams of a route's credit no resumable stream may count on;
    /// `None`: [`Self::reserved_for`]'s default.
    pub reserved_streams: Option<usize>,
}

impl Default for ResumeConfig {
    fn default() -> Self {
        Self {
            tag: DEFAULT_TAG,
            kinds: vec![StreamKind::new(DEFAULT_KIND, "default")],
            default_kind: DEFAULT_KIND,
            link_budget: LINK_BUDGET,
            resume_window: RESUME_WINDOW,
            handshake_timeout: HANDSHAKE_TIMEOUT,
            stream_credit: None,
            reserved_streams: None,
        }
    }
}

impl ResumeConfig {
    /// The default configuration ([`Self::default`]).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// This configuration with `tag` ([`Self::tag`]).
    #[must_use]
    pub const fn with_tag(mut self, tag: [u8; 4]) -> Self {
        self.tag = tag;
        self
    }

    /// This configuration with exactly `kinds` ([`Self::kinds`]).
    #[must_use]
    pub fn with_kinds(mut self, kinds: Vec<StreamKind>) -> Self {
        self.kinds = kinds;
        self
    }

    /// This configuration with `kind` added (replacing one of its id).
    #[must_use]
    pub fn with_kind(mut self, kind: StreamKind) -> Self {
        if let Some(known) = self.kinds.iter_mut().find(|known| known.id == kind.id) {
            *known = kind;
        } else {
            self.kinds.push(kind);
        }
        self
    }

    /// This configuration with `kind` as the default kind
    /// ([`Self::default_kind`]).
    #[must_use]
    pub const fn with_default_kind(mut self, kind: KindId) -> Self {
        self.default_kind = kind;
        self
    }

    /// This configuration with `budget` ([`Self::link_budget`]).
    #[must_use]
    pub const fn with_link_budget(mut self, budget: usize) -> Self {
        self.link_budget = budget;
        self
    }

    /// This configuration with `window` ([`Self::resume_window`]).
    #[must_use]
    pub const fn with_resume_window(mut self, window: Duration) -> Self {
        self.resume_window = window;
        self
    }

    /// This configuration with `timeout` ([`Self::handshake_timeout`]).
    #[must_use]
    pub const fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    /// This configuration with `credit` ([`Self::stream_credit`]).
    #[must_use]
    pub const fn with_stream_credit(mut self, credit: Option<usize>) -> Self {
        self.stream_credit = credit;
        self
    }

    /// This configuration with `reserved` ([`Self::reserved_streams`]).
    #[must_use]
    pub const fn with_reserved_streams(mut self, reserved: Option<usize>) -> Self {
        self.reserved_streams = reserved;
        self
    }

    /// Kind `id`, when configured.
    #[must_use]
    pub fn kind(&self, id: KindId) -> Option<&StreamKind> {
        self.kinds.iter().find(|kind| kind.id == id)
    }

    /// Streams of a route's credit `credit` no resumable stream may count
    /// on: [`Self::reserved_streams`], or by default the link's control
    /// stream, one question of which kinds are taken, and an eighth of the
    /// credit (QUIC raises a peer's credit only once an eighth of it has
    /// closed, so up to that many closed streams may still count).
    #[must_use]
    pub fn reserved_for(&self, credit: usize) -> usize {
        self.reserved_streams.unwrap_or(2 + credit / 8)
    }

    /// The most resumable streams one link carries at once within a route's
    /// credit `credit`.
    #[must_use]
    pub fn stream_budget(&self, credit: usize) -> usize {
        credit.saturating_sub(self.reserved_for(credit))
    }

    /// Check that every accepted kind at its limit fits a route's credit
    /// `credit` ([`Self::stream_budget`]): then a stream within its kind's
    /// limit is never refused for the credit.
    ///
    /// # Errors
    ///
    /// * The limits together exceed the budget (the message says by how much)
    pub fn fits(&self, credit: usize) -> Result<(), String> {
        let wanted: usize = self.kinds.iter().filter_map(|kind| kind.accept).sum();
        let budget = self.stream_budget(credit);
        if wanted <= budget {
            Ok(())
        } else {
            Err(format!(
                "the accepted kinds take {wanted} streams, but a route's credit of {credit} \
                 leaves {budget} after {} reserved",
                self.reserved_for(credit)
            ))
        }
    }

    /// The kinds an acceptor takes, each with its limit, in order.
    fn accepted(&self) -> Vec<(KindId, usize)> {
        self.kinds
            .iter()
            .filter_map(|kind| kind.accept.map(|limit| (kind.id, limit)))
            .collect()
    }
}

/// Overrides of a [`ResumeConfig`]'s limits and windows.
///
/// Each field left `None` keeps the configuration's own value: what an
/// application reads from its configuration to tune resumable streams
/// without restating its kinds.
///
/// The wire identity (the tag, the kinds' ids and the default kind) is not
/// overridable: peers with different ones do not understand each other.
/// Kinds are overridden by name ([`StreamKind::name`]); a name no kind has
/// is left out ([`Self::unknown_kinds`] lists them). Both sides must agree
/// on each kind's window, so a window override belongs on both. Check the
/// result's limits with [`ResumeConfig::fits`].
///
/// # Configuration
///
/// With the `serde` feature it (de)serializes from any format serde reads,
/// every field optional. Durations are whole milliseconds under the field's
/// name with `_ms` appended; unknown fields are refused. In TOML:
///
/// ```toml
/// link_budget = 4194304
/// resume_window_ms = 10000
///
/// [kinds.bulk]
/// window = 524288
/// accept = 4
/// ```
///
/// # Example
///
/// ```
/// use switchy_connect::resume::{KindOverrides, ResumeConfig, ResumeOverrides, StreamKind};
///
/// let config = ResumeConfig::default().with_kind(StreamKind::new(1, "bulk"));
/// let overrides = ResumeOverrides {
///     link_budget: Some(4 * 1024 * 1024),
///     ..ResumeOverrides::default()
/// }
/// .with_kind("bulk", KindOverrides { window: Some(512 * 1024), accept: Some(4) });
/// let tuned = overrides.apply(config);
/// assert_eq!(tuned.link_budget, 4 * 1024 * 1024);
/// assert_eq!(tuned.kind(1).map(|kind| (kind.window, kind.accept)), Some((512 * 1024, Some(4))));
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default, deny_unknown_fields))]
pub struct ResumeOverrides {
    /// [`ResumeConfig::link_budget`], in bytes.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub link_budget: Option<usize>,
    /// [`ResumeConfig::resume_window`] (`resume_window_ms`).
    #[cfg_attr(
        feature = "serde",
        serde(
            rename = "resume_window_ms",
            with = "crate::serde_millis",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub resume_window: Option<Duration>,
    /// [`ResumeConfig::handshake_timeout`] (`handshake_timeout_ms`).
    #[cfg_attr(
        feature = "serde",
        serde(
            rename = "handshake_timeout_ms",
            with = "crate::serde_millis",
            skip_serializing_if = "Option::is_none"
        )
    )]
    pub handshake_timeout: Option<Duration>,
    /// [`ResumeConfig::stream_credit`]: a credit for routes whose backend
    /// does not say (overrides can only set one).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub stream_credit: Option<usize>,
    /// [`ResumeConfig::reserved_streams`] (overrides can only set a
    /// number).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub reserved_streams: Option<usize>,
    /// Each kind's overrides, by its name.
    #[cfg_attr(
        feature = "serde",
        serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")
    )]
    pub kinds: std::collections::BTreeMap<String, KindOverrides>,
}

/// Overrides of one [`StreamKind`] in [`ResumeOverrides::kinds`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default, deny_unknown_fields))]
pub struct KindOverrides {
    /// [`StreamKind::window`], in bytes.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub window: Option<usize>,
    /// [`StreamKind::accept`]: how many an acceptor takes on one link at
    /// once (overrides can only set a number; a kind is turned off in code,
    /// or on one link with [`Link::set_accept_limit`](crate::Link::set_accept_limit)).
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub accept: Option<usize>,
}

impl ResumeOverrides {
    /// These overrides with `kind`'s (by its name) set to `overrides`.
    #[must_use]
    pub fn with_kind(mut self, kind: impl Into<String>, overrides: KindOverrides) -> Self {
        self.kinds.insert(kind.into(), overrides);
        self
    }

    /// Whether it overrides nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.link_budget.is_none()
            && self.resume_window.is_none()
            && self.handshake_timeout.is_none()
            && self.stream_credit.is_none()
            && self.reserved_streams.is_none()
            && self
                .kinds
                .values()
                .all(|kind| *kind == KindOverrides::default())
    }

    /// The kind names it overrides that `config` has no kind of.
    #[must_use]
    pub fn unknown_kinds(&self, config: &ResumeConfig) -> Vec<&str> {
        self.kinds
            .keys()
            .filter(|name| !config.kinds.iter().any(|kind| &kind.name == *name))
            .map(String::as_str)
            .collect()
    }

    /// `config` with these overrides.
    #[must_use]
    pub fn apply(&self, mut config: ResumeConfig) -> ResumeConfig {
        if let Some(budget) = self.link_budget {
            config.link_budget = budget;
        }
        if let Some(window) = self.resume_window {
            config.resume_window = window;
        }
        if let Some(timeout) = self.handshake_timeout {
            config.handshake_timeout = timeout;
        }
        if let Some(credit) = self.stream_credit {
            config.stream_credit = Some(credit);
        }
        if let Some(reserved) = self.reserved_streams {
            config.reserved_streams = Some(reserved);
        }
        for kind in &mut config.kinds {
            let Some(overrides) = self.kinds.get(&kind.name) else {
                continue;
            };
            if let Some(window) = overrides.window {
                kind.window = window;
            }
            if let Some(accept) = overrides.accept {
                kind.accept = Some(accept);
            }
        }
        config
    }
}

/// A carrier's sending half.
pub type CarrierSend = Pin<Box<dyn AsyncWrite + Send>>;
/// A carrier's receiving half.
pub type CarrierRecv = Pin<Box<dyn AsyncRead + Send>>;

/// One bidirectional stream that carries a logical stream for now, on
/// route `route` of its link.
pub struct Carrier {
    /// The route it is on (see [`crate::LinkRoute::id`]).
    pub route: u32,
    /// Its sending half.
    pub send: CarrierSend,
    /// Its receiving half.
    pub recv: CarrierRecv,
}

impl std::fmt::Debug for Carrier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Carrier")
            .field("route", &self.route)
            .finish_non_exhaustive()
    }
}

/// A carrier being opened, with nothing borrowed.
pub type OpenFuture = Pin<Box<dyn Future<Output = io::Result<Carrier>> + Send>>;

/// What the opening side needs from whatever carries its streams. A
/// [`Link`](crate::Link) is one ([`crate::Link::open_resumable`]); implement
/// it to run resumable streams over other carriers.
pub trait Opener: Send + Sync + 'static {
    /// Open a carrier on the current route (waiting for one while there is
    /// none).
    fn open(&self) -> OpenFuture;

    /// The route new carriers go to now, when there is one. A stream whose
    /// carrier is on another route moves when its `changes` change.
    fn current_route(&self) -> Option<u32>;

    /// A report for a stream to make while it holds data back (see
    /// [`HoldBack`]); `None` (the default): nobody measures it.
    fn hold_back(&self) -> Option<HoldBack> {
        None
    }
}

fn stream_id() -> io::Result<StreamId> {
    let mut id = [0; 16];
    switchy_random::secure_fill_bytes(&mut id)
        .map_err(|error| io::Error::other(format!("no randomness for a stream id: {error}")))?;
    Ok(id)
}

/// Open a new resumable stream of `kind` over `opener`'s carriers, counted
/// in `ledger` (the side's, shared by all its streams).
///
/// `changes` changes whenever the routes do (a switch, a route draining or
/// closing), and closes when the carriers' link does; the stream then
/// follows the link to its current route. It fails after
/// [`ResumeConfig::resume_window`] without a carrier.
///
/// # Errors
///
/// * [`io::ErrorKind::InvalidInput`]: `kind` is not configured
/// * No carrier can be opened within the resume window
/// * The acceptor refuses the stream: [`io::ErrorKind::ConnectionRefused`]
///   when it has as many streams of `kind` as it takes (or as fit the
///   route's credit), [`io::ErrorKind::Unsupported`] when it takes none
pub async fn open(
    opener: Arc<dyn Opener>,
    changes: watch::Receiver<u64>,
    config: Arc<ResumeConfig>,
    kind: KindId,
    ledger: Arc<Ledger>,
) -> io::Result<DuplexStream> {
    let (Some(spec), Some(index)) = (config.kind(kind), ledger.index(kind)) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("stream kind {kind} is not configured"),
        ));
    };
    let window = spec.window;
    let id = stream_id()?;
    let mut carrier = stream::open_carrier(opener.as_ref(), config.resume_window).await?;
    let header = Header::new_stream(kind, config.default_kind, id);
    let received = stream::handshake(&mut carrier, &header, &config).await?;
    let (events_tx, events) = mpsc::unbounded_channel();
    let mut stream = Stream::new(
        id,
        (index, window),
        config.resume_window,
        ledger,
        opener.hold_back(),
        events_tx,
    );
    stream.attach(carrier, received, false)?;
    let (app, ours) = switchy_async::io::duplex(stream::APP_BUFFER);
    spawn_stream(
        Driven {
            stream,
            events,
            side: Side::Opener(opener),
            changes,
            config,
        },
        ours,
        || {},
    );
    Ok(app)
}

/// What an acceptor answered when asked which kinds it takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Accepts {
    /// The kinds it takes (kinds this side does not configure are left
    /// out).
    Kinds(Vec<KindId>),
    /// It closed the carrier, which went on route `route`, without an
    /// answer: an acceptor from before kinds, which takes streams of the
    /// default kind only. A carrier that failed with its route reads the
    /// same, so the caller checks the route is still up before trusting it
    /// ([`crate::Link::peer_accepts`] does).
    Unanswered {
        /// The route the question went on.
        route: u32,
    },
}

/// Whether a carrier failure reads as the acceptor closing it on purpose
/// (it finished or stopped the carrier) rather than a transport failure.
fn closed_by_peer(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe
    )
}

/// Ask the acceptor at the other end of `opener`'s carriers which kinds of
/// stream it takes, on a carrier of its own.
///
/// # Errors
///
/// * No carrier can be opened within the resume window
/// * The acceptor answers something unreadable
/// * Nothing comes back within the handshake timeout
pub async fn accepted_kinds(opener: &dyn Opener, config: &ResumeConfig) -> io::Result<Accepts> {
    let mut carrier = stream::open_carrier(opener, config.resume_window).await?;
    let route = carrier.route;
    let header = Header::kinds();
    let exchange = async {
        let sent = async {
            carrier.send.write_all(&header.encode(config.tag)).await?;
            carrier.send.flush().await
        };
        if let Err(error) = sent.await {
            return if closed_by_peer(&error) {
                Ok(Accepts::Unanswered { route })
            } else {
                Err(error)
            };
        }
        let status = match carrier.recv.read_u8().await {
            Ok(status) => status,
            Err(error) if closed_by_peer(&error) => return Ok(Accepts::Unanswered { route }),
            Err(error) => return Err(error),
        };
        if status != STATUS_OK {
            return Err(protocol_error("unknown answer to which kinds are taken"));
        }
        let _received = carrier.recv.read_u64().await?;
        let count = usize::from(carrier.recv.read_u8().await?);
        let mut codes = vec![0; count];
        carrier.recv.read_exact(&mut codes).await?;
        let _ = carrier.send.shutdown().await;
        Ok(Accepts::Kinds(
            codes
                .into_iter()
                .filter(|code| config.kind(*code).is_some())
                .collect(),
        ))
    };
    timeout(config.handshake_timeout, exchange)
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "no answer to which kinds are taken",
            )
        })?
}

/// An accepted stream's carriers, by stream id, with its kind. In
/// id order, so that dropping them ends the streams in the same order every
/// time.
type Registry = BTreeMap<StreamId, (KindId, mpsc::UnboundedSender<Attach>)>;

/// How an acceptor learns the stream credit of its routes.
type CreditFn = Arc<dyn Fn() -> Option<usize> + Send + Sync>;
/// How an acceptor makes its streams' hold-back reports.
type HoldBackFn = Arc<dyn Fn() -> HoldBack + Send + Sync>;

/// The accepting side's streams of one link. Clones share it.
#[derive(Clone)]
pub struct Acceptor {
    inner: Arc<AcceptorInner>,
}

struct AcceptorInner {
    streams: Mutex<Registry>,
    changes: watch::Receiver<u64>,
    config: Arc<ResumeConfig>,
    /// The kinds it takes, each with how many may be open at once.
    limits: Mutex<Vec<(KindId, usize)>>,
    ledger: Arc<Ledger>,
    credit: Option<CreditFn>,
    hold_back: Option<HoldBackFn>,
    /// Whether it warned that its limits exceed a route's credit.
    warned: AtomicBool,
    /// Resumes it takes.
    resumes: Mutex<Resumes>,
}

impl std::fmt::Debug for Acceptor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Acceptor")
            .field("streams", &self.len())
            .field("limits", &self.limits())
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> switchy_thread::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Acceptor {
    /// Streams over carriers whose routes change as `changes` does (closed
    /// when their link closes), of the kinds `config` accepts, each up to
    /// its limit, counted in `ledger`.
    #[must_use]
    pub fn new(
        changes: watch::Receiver<u64>,
        config: Arc<ResumeConfig>,
        ledger: Arc<Ledger>,
    ) -> Self {
        Self {
            inner: Arc::new(AcceptorInner {
                streams: Mutex::new(BTreeMap::new()),
                changes,
                limits: Mutex::new(config.accepted()),
                config,
                ledger,
                credit: None,
                hold_back: None,
                warned: AtomicBool::new(false),
                resumes: Mutex::new(Resumes::new()),
            }),
        }
    }

    fn rebuild(self, update: impl FnOnce(&mut AcceptorInner)) -> Self {
        match Arc::try_unwrap(self.inner) {
            Ok(mut inner) => {
                update(&mut inner);
                Self {
                    inner: Arc::new(inner),
                }
            }
            Err(inner) => Self { inner },
        }
    }

    /// This acceptor bounding its streams by the stream credit `credit`
    /// reports for its routes (falling back to
    /// [`ResumeConfig::stream_credit`]). Set before it is cloned.
    #[must_use]
    pub fn with_stream_credit(
        self,
        credit: impl Fn() -> Option<usize> + Send + Sync + 'static,
    ) -> Self {
        self.rebuild(|inner| inner.credit = Some(Arc::new(credit)))
    }

    /// This acceptor's streams reporting data they hold back through the
    /// reports `hold_back` makes. Set before it is cloned.
    #[must_use]
    pub fn with_hold_back(self, hold_back: impl Fn() -> HoldBack + Send + Sync + 'static) -> Self {
        self.rebuild(|inner| inner.hold_back = Some(Arc::new(hold_back)))
    }

    /// Streams open now.
    #[must_use]
    pub fn len(&self) -> usize {
        lock(&self.inner.streams).len()
    }

    /// Whether no stream is open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The kinds it takes, each with how many at once, in the order it
    /// lists them.
    #[must_use]
    pub fn limits(&self) -> Vec<(KindId, usize)> {
        lock(&self.inner.limits).clone()
    }

    /// Take up to `limit` streams of `kind` at once from now on, or none
    /// (`None`: the kind is refused as unsupported, and not listed). Streams
    /// already open stay.
    pub fn set_limit(&self, kind: KindId, limit: Option<usize>) {
        let mut limits = lock(&self.inner.limits);
        match (limits.iter().position(|(known, _)| *known == kind), limit) {
            (Some(index), Some(limit)) => limits[index].1 = limit,
            (Some(index), None) => {
                limits.remove(index);
            }
            (None, Some(limit)) => {
                // In configuration order.
                limits.push((kind, limit));
                let order = |id: &KindId| {
                    self.inner
                        .config
                        .kinds
                        .iter()
                        .position(|known| known.id == *id)
                };
                limits.sort_by_key(|(id, _)| order(id));
            }
            (None, None) => {}
        }
    }

    /// How many streams of `kind` may be open at once; `None` for a kind
    /// it does not take.
    fn limit(&self, kind: KindId) -> Option<usize> {
        lock(&self.inner.limits)
            .iter()
            .find(|(known, _)| *known == kind)
            .map(|(_, limit)| *limit)
    }

    /// The most streams open at once within the routes' credit, when known.
    fn stream_budget(&self) -> Option<usize> {
        let config = &self.inner.config;
        let credit = self
            .inner
            .credit
            .as_ref()
            .and_then(|credit| credit())
            .or(config.stream_credit)?;
        if let Err(problem) = config.fits(credit)
            && !self.inner.warned.swap(true, Ordering::Relaxed)
        {
            log::warn!("resumable streams: {problem}; streams past it are refused as busy");
        }
        Some(config.stream_budget(credit))
    }

    /// A new stream `id`'s carriers, unless the acceptor has as many
    /// streams of `kind` as it takes (or as fit the routes' credit) or has
    /// a stream by that id.
    fn register(&self, id: StreamId, kind: KindId) -> Option<mpsc::UnboundedReceiver<Attach>> {
        let limit = self.limit(kind).unwrap_or(0);
        let budget = self.stream_budget();
        let mut streams = lock(&self.inner.streams);
        let open = streams.values().filter(|(known, _)| *known == kind).count();
        if open >= limit
            || budget.is_some_and(|budget| streams.len() >= budget)
            || streams.contains_key(&id)
        {
            return None;
        }
        let (sender, receiver) = mpsc::unbounded_channel();
        streams.insert(id, (kind, sender));
        drop(streams);
        Some(receiver)
    }

    /// Answer which kinds this acceptor takes, and finish the carrier.
    async fn answer_kinds(&self, mut carrier: Carrier) -> io::Result<()> {
        let kinds: Vec<KindId> = self.limits().into_iter().map(|(kind, _)| kind).collect();
        carrier.send.write_all(&kinds_reply(&kinds)).await?;
        let _ = carrier.send.shutdown().await;
        Ok(())
    }

    async fn refuse(mut carrier: Carrier, status: u8) -> io::Result<()> {
        carrier.send.write_all(&reply(status, 0)).await?;
        let _ = carrier.send.shutdown().await;
        Ok(())
    }

    /// Take a carrier the opener opened: a new stream (returned with its
    /// kind, for whoever serves that kind), or a new carrier for a stream
    /// already open, or a question about which kinds it takes (`None`).
    ///
    /// The whole of it (the header, and any answer that goes back before
    /// the stream is set up) takes at most
    /// [`ResumeConfig::handshake_timeout`].
    ///
    /// # Errors
    ///
    /// * A malformed or late header, or an answer the peer did not take in
    ///   time
    /// * A carrier that fails before its stream is set up
    pub async fn accept(&self, carrier: Carrier) -> io::Result<Option<(KindId, DuplexStream)>> {
        timeout(
            self.inner.config.handshake_timeout,
            self.accept_within(carrier),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "stream setup timed out"))?
    }

    async fn accept_within(
        &self,
        mut carrier: Carrier,
    ) -> io::Result<Option<(KindId, DuplexStream)>> {
        let config = &self.inner.config;
        let header = timeout(
            config.handshake_timeout,
            Header::read(&mut carrier.recv, config.tag, config.default_kind),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "stream header timed out"))??;
        match header.op {
            OP_KINDS => {
                self.answer_kinds(carrier).await?;
                return Ok(None);
            }
            OP_RESUME => {
                let attaches = lock(&self.inner.streams)
                    .get(&header.id)
                    .map(|(_, sender)| sender.clone());
                let Some(attaches) = attaches else {
                    Self::refuse(carrier, STATUS_UNKNOWN).await?;
                    return Ok(None);
                };
                // A peer resuming over and over makes its streams drop and
                // resend their windows each time: only so many.
                if !lock(&self.inner.resumes).take() {
                    Self::refuse(carrier, STATUS_BUSY).await?;
                    return Ok(None);
                }
                let attach = Attach {
                    carrier,
                    received: header.received,
                };
                if let Err(mpsc::error::SendError(attach)) = attaches.send(attach) {
                    // The stream ended in the meantime.
                    Self::refuse(attach.carrier, STATUS_UNKNOWN).await?;
                }
                return Ok(None);
            }
            _ => {}
        }
        let kind = header.kind;
        let spec = config
            .kind(kind)
            .zip(self.inner.ledger.index(kind))
            .filter(|_| self.limit(kind).is_some());
        let Some((spec, index)) = spec else {
            Self::refuse(carrier, STATUS_UNSUPPORTED).await?;
            return Ok(None);
        };
        let Some(attached) = self.register(header.id, kind) else {
            Self::refuse(carrier, STATUS_BUSY).await?;
            return Ok(None);
        };
        let (events_tx, events) = mpsc::unbounded_channel();
        let hold_back = self.inner.hold_back.as_ref().map(|make| make());
        let mut stream = Stream::new(
            header.id,
            (index, spec.window),
            config.resume_window,
            Arc::clone(&self.inner.ledger),
            hold_back,
            events_tx,
        );
        if let Err(error) = stream.attach(carrier, header.received, true) {
            lock(&self.inner.streams).remove(&header.id);
            return Err(error);
        }
        let (app, ours) = switchy_async::io::duplex(stream::APP_BUFFER);
        let acceptor = self.clone();
        let id = header.id;
        spawn_stream(
            Driven {
                stream,
                events,
                side: Side::Acceptor(attached),
                changes: self.inner.changes.clone(),
                config: Arc::clone(config),
            },
            ours,
            move || {
                lock(&acceptor.inner.streams).remove(&id);
            },
        );
        Ok(Some((kind, app)))
    }
}
