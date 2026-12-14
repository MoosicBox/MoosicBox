//! Forwarding: byte streams and datagrams from a peer to services this host
//! names (the `forward` feature).
//!
//! A peer asks for a *target* by name on a stream; the accepting side
//! decides what the name means and whether that peer may reach it (its
//! [`Resolver`]), answers, and then joins the stream to the service until
//! either side closes. Nothing here knows what targets are: names are the
//! application's (an app's name, a port, a share's slug), and so is the
//! policy behind them.
//!
//! ```no_run
//! # async fn run(node: switchy_connect::node::Node, dial: switchy_connect::pool::Dial) {
//! use switchy_async::io::AsyncWriteExt as _;
//! // The dialing side: a stream to the peer's `api`, over the link when the
//! // peer takes forwards there, else by the node's fallback.
//! let mut forwarded = node
//!     .forward(dial.addr.id, dial, b"api")
//!     .await
//!     .expect("forwarded");
//! forwarded.stream.write_all(b"GET / HTTP/1.0\r\n\r\n").await.unwrap();
//! # }
//! ```
//!
//! # Routes
//!
//! **Over a link** (the `resume` feature, which this one needs), each
//! forward is a resumable stream of its own kind ([`ForwardConfig::kind`]),
//! so a forwarded TCP connection survives the link moving between routes
//! with no byte lost or repeated. [`NodeBuilder::forwarding`] serves them
//! with a [`Resolver`] and [`ForwardLimits`], and [`Node::forward`] opens
//! them.
//!
//! **Plain.** A peer that does not take forwards on its links (one without
//! links, or without this kind), or whose link has no room for another
//! (its per-link limit), is reached another way: the application's
//! [`ForwardFallback`] opens a plain stream to it (one stream of a
//! connection for [`ForwardConfig::protocol`], say), and the same request
//! goes on that. [`Forwarding::serve_session`] serves such a connection's
//! streams, and [`request`] asks on any stream.
//!
//! # Wire format
//!
//! The same on a link's stream and on a plain one:
//!
//! ```text
//! requester -> acceptor  version (u8) | target length (u16 BE) | target
//! acceptor -> requester  OPEN (0), then raw bytes both ways
//!                        or OPEN_DATAGRAMS (5), then datagrams both ways
//!                        or a refusal code | reason length (u16 BE) | reason, then finish
//! datagram               length (u16 BE) | payload
//! ```
//!
//! The version is [`ForwardConfig::version`] (1 by default). A target is 1
//! to [`ForwardConfig::max_target`] bytes, UTF-8 when
//! [`ForwardConfig::text_targets`]. Refusal codes are [`Refusal`]'s: 1 not
//! found, 2 forbidden, 3 unavailable (with a reason), 4 busy, and any other
//! code but 0 and 5 the application's own ([`Refusal::Other`]). A reason is
//! UTF-8 of at most [`MAX_REASON`] bytes.
//!
//! An acceptor out of stream permits ([`ForwardLimits::streams`]) answers
//! busy before it reads the request. A request it cannot read (a wrong
//! version, a bad length, a stream that ends or stays silent past
//! [`ForwardConfig::request_timeout`]) ends the stream unanswered, and on a
//! plain stream resets it with [`ForwardConfig::malformed_code`].
//!
//! # Streams and datagrams
//!
//! A [`Destination::Stream`] (a TCP connection, say) is joined to the
//! stream: finishing one direction half-closes the service in that
//! direction, as TCP does; a failure on either ends both. The resolver is
//! asked once per forward, so a joined forward outlives a change of mind
//! unless its destination carries a stop signal ([`Stoppable`],
//! [`Destination::stream_until`]): when it completes, the forward ends.
//!
//! A [`Destination::Datagrams`] (a UDP socket the resolver connected for
//! this stream alone) carries datagrams instead, each framed by its length
//! on the stream ([`encode_datagram`], [`read_datagram`]): reliable and in
//! order, and over a link they move with it. A datagram the service cannot
//! take now is lost, as UDP's are. The requester finishing the stream ends
//! the exchange.
//!
//! # Counters
//!
//! Every forward is metered: [`Forwarding::report`] (the accepting side)
//! and [`Node::forward_report`] (the requesting side) list the live ones
//! with their target, route and bytes, and count every one since the
//! start; [`ForwardingReport`] and [`ForwardReport`] have text forms for
//! status pages.
//!
//! [`NodeBuilder::forwarding`]: crate::node::NodeBuilder::forwarding
//! [`Node::forward`]: crate::node::Node::forward
//! [`Node::forward_report`]: crate::node::Node::forward_report

mod meter;
mod serve;
mod stop;
pub mod tunnel;

#[cfg(test)]
mod tests;

use std::fmt;
use std::io;
use std::time::Duration;

use async_trait::async_trait;
use switchy_async::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use switchy_p2p::PeerId;

use crate::admission::Credential;
use crate::resume::{KindId, StreamKind};

pub(crate) use self::meter::Meters;
pub use self::meter::{ForwardReport, ForwardRoute, ForwardStream, ForwardingReport};
pub(crate) use self::serve::OnError;
pub use self::serve::{Forwarding, ServeError};
pub use self::stop::Stoppable;

/// [`ForwardConfig::protocol`] by default.
pub const DEFAULT_PROTOCOL: &[u8] = b"switchy-forward/1";
/// [`ForwardConfig::kind`] by default: the first kind after the resumable
/// streams' default one.
pub const DEFAULT_KIND: KindId = 1;
/// [`ForwardConfig::kind_name`] by default.
pub const DEFAULT_KIND_NAME: &str = "forward";
/// [`ForwardConfig::version`] by default.
pub const VERSION: u8 = 1;
/// [`ForwardConfig::max_target`] by default.
pub const MAX_TARGET: usize = 256;
/// The longest refusal reason, in bytes; longer ones are cut on a
/// character boundary.
pub const MAX_REASON: usize = 256;
/// The largest datagram a stream carries (its length prefix's range).
pub const MAX_DATAGRAM: usize = u16::MAX as usize;
/// The answer that joins the stream to its target.
pub const OPEN: u8 = 0;
/// The answer that makes the stream carry datagrams.
pub const OPEN_DATAGRAMS: u8 = 5;
/// [`ForwardConfig::malformed_code`] by default.
pub const MALFORMED_REQUEST: u64 = 400;
/// [`ForwardConfig::request_timeout`] by default.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// [`ForwardConfig::answer_timeout`] by default.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(20);
/// [`ForwardLimits::streams`] by default.
pub const DEFAULT_STREAMS: usize = 256;
/// [`ForwardLimits::per_link`] by default.
pub const DEFAULT_PER_LINK: usize = 8;
/// [`ForwardLimits::window`] by default.
pub const DEFAULT_WINDOW: usize = 1024 * 1024;

/// How forwards are named on the wire; both sides must agree on all of it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ForwardConfig {
    /// The protocol plain forward connections are made for (an ALPN, say):
    /// the application's fallback dials it, and its acceptor serves it.
    pub protocol: Vec<u8>,
    /// The resumable stream kind forwards ride on links.
    pub kind: KindId,
    /// That kind's name in reports.
    pub kind_name: String,
    /// The version byte every request starts with.
    pub version: u8,
    /// The longest target, in bytes (at most `u16::MAX`).
    pub max_target: usize,
    /// Whether targets are UTF-8 text: a request naming other bytes is
    /// unreadable, and [`request`] refuses to send one.
    pub text_targets: bool,
    /// How long an acceptor waits for a stream's request.
    pub request_timeout: Duration,
    /// How long a requester waits for the answer (resolving the target and
    /// reaching it).
    pub answer_timeout: Duration,
    /// The code a plain stream whose request is unreadable is reset with.
    pub malformed_code: u64,
}

impl Default for ForwardConfig {
    fn default() -> Self {
        Self {
            protocol: DEFAULT_PROTOCOL.to_vec(),
            kind: DEFAULT_KIND,
            kind_name: DEFAULT_KIND_NAME.to_owned(),
            version: VERSION,
            max_target: MAX_TARGET,
            text_targets: false,
            request_timeout: REQUEST_TIMEOUT,
            answer_timeout: ANSWER_TIMEOUT,
            malformed_code: MALFORMED_REQUEST,
        }
    }
}

impl ForwardConfig {
    /// The defaults: [`DEFAULT_PROTOCOL`], kind [`DEFAULT_KIND`], version
    /// [`VERSION`], targets of up to [`MAX_TARGET`] bytes of any value.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Plain forward connections for `protocol`.
    #[must_use]
    pub fn with_protocol(mut self, protocol: impl Into<Vec<u8>>) -> Self {
        self.protocol = protocol.into();
        self
    }

    /// Forwards ride links as kind `kind`, called `name`.
    #[must_use]
    pub fn with_kind(mut self, kind: KindId, name: impl Into<String>) -> Self {
        self.kind = kind;
        self.kind_name = name.into();
        self
    }

    /// Requests start with `version`.
    #[must_use]
    pub const fn with_version(mut self, version: u8) -> Self {
        self.version = version;
        self
    }

    /// Targets of up to `max_target` bytes (at most `u16::MAX`).
    #[must_use]
    pub fn with_max_target(mut self, max_target: usize) -> Self {
        self.max_target = max_target.min(usize::from(u16::MAX));
        self
    }

    /// Targets are UTF-8 text (`true`) or any bytes.
    #[must_use]
    pub const fn with_text_targets(mut self, text: bool) -> Self {
        self.text_targets = text;
        self
    }

    /// Wait `timeout` for a stream's request.
    #[must_use]
    pub const fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Wait `timeout` for an answer.
    #[must_use]
    pub const fn with_answer_timeout(mut self, timeout: Duration) -> Self {
        self.answer_timeout = timeout;
        self
    }

    /// Reset a plain stream whose request is unreadable with `code`.
    #[must_use]
    pub const fn with_malformed_code(mut self, code: u64) -> Self {
        self.malformed_code = code;
        self
    }

    /// `target`'s length on the wire, when it is a name this configuration
    /// sends.
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::InvalidInput`]: `target` is empty, longer than
    ///   [`Self::max_target`], or not UTF-8 with [`Self::text_targets`]
    pub fn check_target(&self, target: &[u8]) -> io::Result<u16> {
        let length = u16::try_from(target.len())
            .ok()
            .filter(|length| (1..=self.max_target).contains(&usize::from(*length)))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("forward target must be 1..={} bytes", self.max_target),
                )
            })?;
        if self.text_targets && std::str::from_utf8(target).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "forward target is not UTF-8",
            ));
        }
        Ok(length)
    }

    /// The request for `target`.
    ///
    /// # Errors
    ///
    /// * See [`Self::check_target`]
    pub fn encode_request(&self, target: &[u8]) -> io::Result<Vec<u8>> {
        let length = self.check_target(target)?;
        let mut request = Vec::with_capacity(3 + target.len());
        request.push(self.version);
        request.extend_from_slice(&length.to_be_bytes());
        request.extend_from_slice(target);
        Ok(request)
    }

    /// Read one request from `recv`: its target.
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::InvalidData`]: another version, a length outside
    ///   1..=[`Self::max_target`], or bytes that are not UTF-8 with
    ///   [`Self::text_targets`]
    /// * The stream failed or ended inside the request
    pub async fn read_request<R: AsyncRead + Unpin>(&self, recv: &mut R) -> io::Result<Vec<u8>> {
        let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
        let version = recv.read_u8().await?;
        if version != self.version {
            return Err(invalid("unsupported forward request version".to_owned()));
        }
        let length = usize::from(recv.read_u16().await?);
        if !(1..=self.max_target).contains(&length) {
            return Err(invalid(format!(
                "forward target must be 1..={} bytes",
                self.max_target
            )));
        }
        let mut target = vec![0; length];
        recv.read_exact(&mut target).await?;
        if self.text_targets && std::str::from_utf8(&target).is_err() {
            return Err(invalid("forward target is not UTF-8".to_owned()));
        }
        Ok(target)
    }

    /// The resumable stream kind forwards ride, as `limits` size it: taken
    /// up to [`ForwardLimits::per_link`] at once on a link by a side that
    /// serves them (`serving`), and by no other.
    #[must_use]
    pub fn stream_kind(&self, limits: &ForwardLimits, serving: bool) -> StreamKind {
        StreamKind::new(self.kind, self.kind_name.clone())
            .with_window(limits.window)
            .with_accept(if serving { limits.per_link } else { None })
    }
}

/// How many forwards an accepting side serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ForwardLimits {
    /// Forwards joined at once, every route and peer together; one past it
    /// is answered busy.
    pub streams: usize,
    /// Forwards one link carries at once; one past it is refused as busy
    /// by the link (and the requester's fallback carries it). `None` takes
    /// none on links.
    pub per_link: Option<usize>,
    /// The most of its own bytes a forward stream on a link holds
    /// unacknowledged (its kind's window; both sides must agree).
    pub window: usize,
}

impl Default for ForwardLimits {
    fn default() -> Self {
        Self {
            streams: DEFAULT_STREAMS,
            per_link: Some(DEFAULT_PER_LINK),
            window: DEFAULT_WINDOW,
        }
    }
}

impl ForwardLimits {
    /// The defaults: [`DEFAULT_STREAMS`] at once, [`DEFAULT_PER_LINK`] per
    /// link, a window of [`DEFAULT_WINDOW`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `streams` forwards joined at once.
    #[must_use]
    pub const fn with_streams(mut self, streams: usize) -> Self {
        self.streams = streams;
        self
    }

    /// `per_link` forwards on one link at once (`None`: none on links).
    #[must_use]
    pub const fn with_per_link(mut self, per_link: Option<usize>) -> Self {
        self.per_link = per_link;
        self
    }

    /// A window of `window` bytes per forward stream on a link.
    #[must_use]
    pub const fn with_window(mut self, window: usize) -> Self {
        self.window = window;
        self
    }
}

/// Why an accepting side would not join a stream to its target.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// No target by that name (code 1).
    NotFound,
    /// The target exists, but this peer may not reach it (code 2).
    Forbidden,
    /// The target could not be reached, for the reason given (code 3).
    Unavailable(String),
    /// The acceptor is serving as many forwards as it allows (code 4).
    Busy,
    /// An application's own refusal ([`Self::other`]): a code other than
    /// the ones above, [`OPEN`] and [`OPEN_DATAGRAMS`], and a reason.
    Other {
        /// Its code on the wire.
        code: u8,
        /// Why.
        reason: String,
    },
}

impl Refusal {
    /// An application's own refusal with `code`; `None` for a code the
    /// protocol uses (0 to 5).
    #[must_use]
    pub fn other(code: u8, reason: impl Into<String>) -> Option<Self> {
        (code > OPEN_DATAGRAMS).then(|| Self::Other {
            code,
            reason: reason.into(),
        })
    }

    /// Its code on the wire.
    #[must_use]
    pub const fn code(&self) -> u8 {
        match self {
            Self::NotFound => 1,
            Self::Forbidden => 2,
            Self::Unavailable(_) => 3,
            Self::Busy => 4,
            Self::Other { code, .. } => *code,
        }
    }

    /// The reason it carries on the wire (empty for most).
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Self::Unavailable(reason) | Self::Other { reason, .. } => reason,
            Self::NotFound | Self::Forbidden | Self::Busy => "",
        }
    }

    /// The refusal of `code` with `reason`; `None` for an answer that opens
    /// the stream.
    #[must_use]
    pub fn from_wire(code: u8, reason: String) -> Option<Self> {
        Some(match code {
            1 => Self::NotFound,
            2 => Self::Forbidden,
            3 => Self::Unavailable(reason),
            4 => Self::Busy,
            OPEN | OPEN_DATAGRAMS => return None,
            code => Self::Other { code, reason },
        })
    }

    /// Its answer on the wire: the code, the reason's length and the reason,
    /// cut to [`MAX_REASON`] bytes on a character boundary.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let reason = truncate(self.reason(), MAX_REASON).as_bytes();
        let length = u16::try_from(reason.len()).unwrap_or(u16::MAX);
        let mut frame = Vec::with_capacity(3 + reason.len());
        frame.push(self.code());
        frame.extend_from_slice(&length.to_be_bytes());
        frame.extend_from_slice(reason);
        frame
    }
}

/// `text` with control and bidirectional-formatting characters escaped
/// (`escape_debug`), the rest as it is: text a peer chose (a refusal's
/// reason) can't drive the terminal it is printed to, and honest text reads
/// the same.
pub(crate) struct Printable<'a>(pub(crate) &'a str);

impl fmt::Display for Printable<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        use fmt::Write as _;
        for character in self.0.chars() {
            if unprintable(character) {
                write!(formatter, "{}", character.escape_debug())?;
            } else {
                formatter.write_char(character)?;
            }
        }
        Ok(())
    }
}

/// Whether `character` is a control or bidirectional-formatting character.
pub(crate) const fn unprintable(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

/// The refusal's text escapes control characters in the peer's reason.
impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("no such target on the host"),
            Self::Forbidden => f.write_str("this device may not reach that target"),
            Self::Unavailable(reason) if reason.is_empty() => {
                f.write_str("the target is unavailable")
            }
            Self::Unavailable(reason) => {
                write!(f, "the target is unavailable: {}", Printable(reason))
            }
            Self::Busy => f.write_str("the host is forwarding too many streams; try again"),
            Self::Other { code, reason } if reason.is_empty() => {
                write!(f, "the host refused the target (code {code})")
            }
            Self::Other { code, reason } => {
                write!(
                    f,
                    "the host refused the target (code {code}): {}",
                    Printable(reason)
                )
            }
        }
    }
}

impl std::error::Error for Refusal {}

/// The longest prefix of `text` of at most `limit` bytes that ends on a
/// character boundary.
pub(crate) fn truncate(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A byte stream a forward is joined to or carried on.
pub trait ByteStream: AsyncRead + AsyncWrite + Send + Unpin + 'static {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> ByteStream for T {}

/// A datagram socket connected to one service: what a UDP target's forward
/// exchanges datagrams with.
#[async_trait]
pub trait DatagramSocket: Send + Sync + 'static {
    /// Send `datagram` to the service.
    ///
    /// # Errors
    ///
    /// * The socket failed; a refusal of this one datagram
    ///   ([`io::ErrorKind::ConnectionRefused`], `ConnectionReset`,
    ///   `WouldBlock`, `Interrupted`) loses it and carries on
    async fn send(&self, datagram: &[u8]) -> io::Result<()>;

    /// The next datagram from the service, into `buffer`; its length.
    ///
    /// # Errors
    ///
    /// * As [`Self::send`]
    async fn recv(&self, buffer: &mut [u8]) -> io::Result<usize>;
}

/// Where a forward is joined: what a [`Resolver`] reached for a target.
pub enum Destination {
    /// A byte stream (a TCP connection): joined to the forward.
    Stream(Box<dyn ByteStream>),
    /// A datagram socket (a UDP socket connected for this forward alone):
    /// the forward carries datagrams to and from it.
    Datagrams(Box<dyn DatagramSocket>),
}

impl Destination {
    /// Join the forward to `stream`.
    pub fn stream(stream: impl ByteStream) -> Self {
        Self::Stream(Box::new(stream))
    }

    /// Carry the forward's datagrams to and from `socket`.
    pub fn datagrams(socket: impl DatagramSocket) -> Self {
        Self::Datagrams(Box::new(socket))
    }
}

impl fmt::Debug for Destination {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Stream(_) => "Destination::Stream",
            Self::Datagrams(_) => "Destination::Datagrams",
        })
    }
}

/// Who asks for a target, as its [`Resolver`] sees it.
#[derive(Clone, Debug)]
pub struct Requester {
    peer: Option<PeerId>,
    credential: Option<Credential>,
    route: ForwardRoute,
}

impl Requester {
    /// A requester on `route`, of no known peer or credential.
    #[must_use]
    pub const fn new(route: ForwardRoute) -> Self {
        Self {
            peer: None,
            credential: None,
            route,
        }
    }

    /// The requester on a link to `link`'s peer, with what the link was
    /// granted on admission ([`crate::Link::grant`]).
    #[must_use]
    pub fn of_link(link: &crate::Link) -> Self {
        Self {
            peer: Some(link.peer()),
            credential: link.grant(),
            route: ForwardRoute::Link,
        }
    }

    /// It is `peer`.
    #[must_use]
    pub const fn with_peer(mut self, peer: PeerId) -> Self {
        self.peer = Some(peer);
        self
    }

    /// It holds `credential` (what the application proved about it).
    #[must_use]
    pub fn with_credential(mut self, credential: Credential) -> Self {
        self.credential = Some(credential);
        self
    }

    /// The peer, when known.
    #[must_use]
    pub const fn peer(&self) -> Option<PeerId> {
        self.peer
    }

    /// Its credential, when it has one.
    #[must_use]
    pub const fn credential(&self) -> Option<&Credential> {
        self.credential.as_ref()
    }

    /// The route its forward came on.
    #[must_use]
    pub const fn route(&self) -> &ForwardRoute {
        &self.route
    }
}

/// What a target means on this host, and who may reach it.
#[async_trait]
pub trait Resolver: Send + Sync + 'static {
    /// Reach `target` for `requester`, or say why not.
    ///
    /// Called once per forward, before any of its bytes are read; reaching
    /// the target (connecting to it, with a timeout of the resolver's
    /// choosing) is part of it, so a target that cannot be reached is
    /// answered as [`Refusal::Unavailable`] with the reason.
    ///
    /// A forward joined stays joined until either side ends it; to end it
    /// when the target is no longer the requester's to reach (a grant
    /// revoked or expired), answer with a destination that stops on a
    /// signal ([`Destination::stream_until`],
    /// [`Destination::datagrams_until`]).
    async fn resolve(&self, requester: &Requester, target: &[u8]) -> Result<Destination, Refusal>;
}

/// One datagram as a forward stream carries it: its length (u16 BE), then
/// it. `None` when it is longer than [`MAX_DATAGRAM`].
#[must_use]
pub fn encode_datagram(payload: &[u8]) -> Option<Vec<u8>> {
    let length = u16::try_from(payload.len()).ok()?;
    let mut frame = Vec::with_capacity(2 + payload.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(payload);
    Some(frame)
}

/// Read one datagram from a forward stream; `None` at the end of the stream.
///
/// # Errors
///
/// * The stream failed or ended inside a datagram
pub async fn read_datagram<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut length = [0; 2];
    match reader.read_exact(&mut length).await {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut payload = vec![0; usize::from(u16::from_be_bytes(length))];
    reader.read_exact(&mut payload).await?;
    Ok(Some(payload))
}

/// A forward the acceptor opened: its stream, and whether it carries
/// datagrams (a UDP target) rather than bytes.
pub struct Forwarded {
    /// Write to reach the target, read what it sends back; shutting down
    /// writing finishes the forward's direction. Datagrams are framed
    /// ([`encode_datagram`], [`read_datagram`]).
    pub stream: ForwardStream,
    /// Whether the stream carries datagrams.
    pub datagrams: bool,
}

impl Forwarded {
    /// The route it took.
    #[must_use]
    pub fn route(&self) -> ForwardRoute {
        self.stream.route()
    }

    /// Its target, route and bytes so far.
    #[must_use]
    pub fn report(&self) -> ForwardReport {
        self.stream.report()
    }
}

impl fmt::Debug for Forwarded {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Forwarded")
            .field("datagrams", &self.datagrams)
            .field("route", &self.route())
            .finish_non_exhaustive()
    }
}

/// Ask for `target` on `stream`, a stream the acceptor serves forward
/// requests on (a plain one, by default; a link's forward streams are
/// asked on by [`Node::forward`](crate::node::Node::forward)), and wait for
/// its answer, as `config` says.
///
/// The outer result is the transport; the inner one the acceptor's answer.
///
/// # Errors
///
/// * [`io::ErrorKind::InvalidInput`]: `target` is not a name `config` sends
///   ([`ForwardConfig::check_target`]); nothing is written
/// * [`io::ErrorKind::TimedOut`]: no answer within
///   [`ForwardConfig::answer_timeout`]
/// * [`io::ErrorKind::InvalidData`]: a refusal reason longer than
///   [`MAX_REASON`]
/// * The stream failed or ended before the answer
pub async fn request(
    stream: impl ByteStream,
    target: &[u8],
    config: &ForwardConfig,
) -> io::Result<Result<Forwarded, Refusal>> {
    request_on(stream, target, config, ForwardRoute::Plain, None).await
}

/// [`request`] on `route`, metered into `meters` too when given.
pub(crate) async fn request_on(
    mut stream: impl ByteStream,
    target: &[u8],
    config: &ForwardConfig,
    route: ForwardRoute,
    meters: Option<&Meters>,
) -> io::Result<Result<Forwarded, Refusal>> {
    let request = config.encode_request(target)?;
    stream.write_all(&request).await?;
    let answer = async {
        let code = stream.read_u8().await?;
        if code == OPEN || code == OPEN_DATAGRAMS {
            return Ok(Ok(code == OPEN_DATAGRAMS));
        }
        let length = usize::from(stream.read_u16().await?);
        if length > MAX_REASON {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "forward refusal reason is too long",
            ));
        }
        let mut reason = vec![0; length];
        stream.read_exact(&mut reason).await?;
        let reason = String::from_utf8_lossy(&reason).into_owned();
        Ok(Err(Refusal::from_wire(code, reason).unwrap_or_else(|| {
            unreachable!("open answers return above")
        })))
    };
    let answer = switchy_async::time::timeout(config.answer_timeout, answer)
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "the host did not answer the forward request in time",
            )
        })??;
    match (&answer, meters) {
        (Err(Refusal::Busy), Some(meters)) => meters.busy(),
        (Err(_), Some(meters)) => meters.refused(),
        _ => {}
    }
    Ok(answer.map(|datagrams| {
        let meter = meters.map_or_else(
            || meter::Meter::new(target, route.clone(), datagrams),
            |meters| meters.open(target, route.clone(), datagrams),
        );
        Forwarded {
            stream: ForwardStream::new(Box::new(stream), meter),
            datagrams,
        }
    }))
}

/// Why a forward does not go over the peer's link.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FallbackReason {
    /// The peer does not take the link protocol (or did not recently).
    Unsupported,
    /// The peer's links take no forwards ([`ForwardConfig::kind`]).
    NotTaken,
    /// Asking which streams the peer takes failed, as the text says.
    Unknown(String),
    /// The link had no room for another forward (the peer's per-link limit,
    /// or its routes' stream credit), as the text says.
    Busy(String),
}

impl fmt::Display for FallbackReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => formatter.write_str("the peer does not take links"),
            Self::NotTaken => formatter.write_str("the peer takes no forwards on its links"),
            Self::Unknown(error) => write!(
                formatter,
                "the peer did not say whether it takes forwards on links: {error}"
            ),
            Self::Busy(error) => write!(
                formatter,
                "the link has no room for another forward: {error}"
            ),
        }
    }
}

/// Opens a plain stream to a peer, for a forward that cannot go over its
/// link.
///
/// [`Node::forward`](crate::node::Node::forward) then asks for its target
/// on it: one stream of a connection for [`ForwardConfig::protocol`], say,
/// that the peer serves with [`Forwarding::serve_session`].
#[async_trait]
pub trait ForwardFallback<K>: Send + Sync + 'static {
    /// A new plain stream to `key`'s peer, for the reason given.
    ///
    /// # Errors
    ///
    /// * The peer cannot be reached that way either
    async fn open(&self, key: &K, reason: &FallbackReason) -> io::Result<Box<dyn ByteStream>>;
}

/// Where [`Node::forward_over_link`](crate::node::Node::forward_over_link)
/// got.
#[derive(Debug)]
#[non_exhaustive]
pub enum LinkForward {
    /// The forward, over the link.
    Forwarded(Forwarded),
    /// It must go another way, for the reason given.
    Elsewhere(FallbackReason),
}

/// Why a [`Node::forward`](crate::node::Node::forward) has no stream.
#[derive(Debug)]
#[non_exhaustive]
pub enum ForwardError {
    /// The target is not a name the configuration sends
    /// ([`ForwardConfig::check_target`]); nothing was sent.
    InvalidTarget(io::Error),
    /// The peer answered with a refusal.
    Refused(Refusal),
    /// No link to the peer (see [`crate::pool::LinkPool::link`]).
    Link(crate::pool::PoolError),
    /// The link closed under the forward, with this reason, and dialing it
    /// again did not help.
    LinkClosed(switchy_p2p::CloseReason),
    /// The forward could not go over the link, and the node has no
    /// fallback ([`crate::node::NodeBuilder::forward_fallback`]).
    NoFallback(FallbackReason),
    /// The stream failed, or the answer did not come in time.
    Io(io::Error),
}

impl fmt::Display for ForwardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTarget(error) | Self::Io(error) => error.fmt(formatter),
            Self::Refused(refusal) => refusal.fmt(formatter),
            Self::Link(error) => write!(formatter, "no link to the peer: {error}"),
            Self::LinkClosed(reason) => write!(formatter, "the link closed: {reason}"),
            Self::NoFallback(reason) => {
                write!(formatter, "{reason}, and there is no other way to the peer")
            }
        }
    }
}

impl std::error::Error for ForwardError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidTarget(error) | Self::Io(error) => Some(error),
            Self::Refused(refusal) => Some(refusal),
            Self::Link(error) => Some(error),
            Self::LinkClosed(_) | Self::NoFallback(_) => None,
        }
    }
}
