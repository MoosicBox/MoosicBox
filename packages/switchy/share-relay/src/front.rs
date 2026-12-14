//! The public front: visitors' HTTP(S) connections routed by host name to
//! the slug they name (the `front` feature).
//!
//! [`Front::serve`] reads a connection's first request head (at most
//! [`MAX_HEAD`] bytes), takes the slug from its `Host`
//! ([`PublicBase::slug_of`]), opens a stream to it on its host's connection
//! ([`ShareRelay::open`]), replays the head on it, and relays bytes both
//! ways until either side closes. Keep-alive and WebSocket upgrades work
//! without the front understanding them: browsers only reuse a connection
//! for the same host, so one connection is always one slug.
//!
//! What is the application's goes through its [`Site`]:
//!
//! * which slugs it routes at all ([`Site::accepts`]),
//! * what it does with a request before relaying it ([`Site::screen`]: let
//!   it through, rewrite its head, or answer it here: a notice before a
//!   link's first page, say),
//! * what it does to the response ([`Site::wrap`]: scoping cookies, adding
//!   headers),
//! * the text of its pages ([`Site::page`], [`Site::render`]): the index
//!   (the bare domain, which never lists slugs), not found, forbidden,
//!   unreachable, and requests it can't read.
//!
//! [`DefaultSite`] is a plain one with an optional abuse contact.
//!
//! The front owns no sockets or tasks and speaks `switchy_async`'s I/O
//! traits: the embedder accepts connections (or the `server` feature's `Server` does) and
//! hands each to [`Front::serve`]. With a TLS configuration, one
//! port serves HTTPS and plain HTTP both: a TLS handshake's first byte
//! (`0x16`) starts no HTTP request.
//!
//! # Visitors' addresses
//!
//! [`Visit::peer`] is where a visitor's connection came from, for a site
//! to pass on (an `X-Forwarded-For` it adds, say): the connection's own
//! peer ([`Front::serve_from`]) unless the front is told to trust a proxy
//! in front of it to name the client ([`ClientAddr`]).
//!
//! # Limits
//!
//! A connection that has not yet been routed to a slug is cheap to open and
//! costly to keep, so the front bounds it ([`FrontLimits`]):
//!
//! * its first byte, TLS handshake and request head must all arrive within
//!   [`FrontLimits::head_timeout`] together, or the connection is closed;
//! * at most [`FrontLimits::max_pending`] connections wait for that at once;
//!   one more is answered `503` ([`Page::Overloaded`]) and closed at once;
//! * at most [`FrontLimits::max_per_slug`] connections are relayed to one
//!   slug at once; one more is answered as unavailable ([`BUSY_REASON`]);
//! * a relayed connection with no bytes either way for
//!   [`FrontLimits::idle_timeout`] is closed.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use switchy_async::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use switchy_async::time::Instant;
use switchy_connect::forward::Refusal;
use switchy_rustls::rustls;

use crate::links::PublicBase;
use crate::relay::ShareRelay;

/// Longest request head read before routing. Real heads are a few KiB; a
/// longer one is refused rather than buffered.
pub const MAX_HEAD: usize = 32 * 1024;

/// The first byte of a TLS handshake record.
const HANDSHAKE: u8 = 0x16;

/// [`FrontLimits::head_timeout`] by default.
pub const DEFAULT_HEAD_TIMEOUT: Duration = Duration::from_secs(15);

/// [`FrontLimits::max_pending`] by default.
pub const DEFAULT_MAX_PENDING: usize = 3500;

/// [`FrontLimits::max_per_slug`] by default.
pub const DEFAULT_MAX_PER_SLUG: usize = 192;

/// [`FrontLimits::idle_timeout`] by default.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_mins(10);

/// How long the front spends answering a connection it has no room for.
const OVERLOADED_WRITE: Duration = Duration::from_secs(2);

/// How a front bounds visitors' connections (see the [module
/// documentation](self#limits)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FrontLimits {
    /// How long a connection has, from when the front starts serving it,
    /// for its first byte, its TLS handshake (when it is HTTPS) and its
    /// request head, together.
    pub head_timeout: Duration,
    /// Connections at most waiting for their request head (or for their
    /// slug's host to answer) at once, across the front and its clones.
    pub max_pending: usize,
    /// Connections at most relayed to one slug at once.
    pub max_per_slug: usize,
    /// Close a relayed connection after this long with no bytes either
    /// way; `None` never does.
    pub idle_timeout: Option<Duration>,
}

impl Default for FrontLimits {
    fn default() -> Self {
        Self {
            head_timeout: DEFAULT_HEAD_TIMEOUT,
            max_pending: DEFAULT_MAX_PENDING,
            max_per_slug: DEFAULT_MAX_PER_SLUG,
            idle_timeout: Some(DEFAULT_IDLE_TIMEOUT),
        }
    }
}

impl FrontLimits {
    /// The defaults: [`DEFAULT_HEAD_TIMEOUT`], [`DEFAULT_MAX_PENDING`],
    /// [`DEFAULT_MAX_PER_SLUG`] and [`DEFAULT_IDLE_TIMEOUT`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Request heads (with the first byte and TLS) within `timeout`.
    #[must_use]
    pub const fn with_head_timeout(mut self, timeout: Duration) -> Self {
        self.head_timeout = timeout;
        self
    }

    /// At most `max` connections waiting to be routed at once.
    #[must_use]
    pub const fn with_max_pending(mut self, max: usize) -> Self {
        self.max_pending = max;
        self
    }

    /// At most `max` connections relayed to one slug at once.
    #[must_use]
    pub const fn with_max_per_slug(mut self, max: usize) -> Self {
        self.max_per_slug = max;
        self
    }

    /// Relayed connections closed after `timeout` without bytes (`None`:
    /// never).
    #[must_use]
    pub const fn with_idle_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.idle_timeout = timeout;
        self
    }
}

/// The reason a slug whose host answers with datagrams (a UDP target) is
/// unreachable from a browser.
pub const DATAGRAMS_REASON: &str = "this share is a UDP app, which a browser can't reach";

/// The reason a slug whose host is busy is unreachable now.
pub const BUSY_REASON: &str = "the machine sharing this app is busy; try again";

/// A byte stream the front relays: a visitor's connection, or the stream
/// to a slug.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// The stream to a slug, as [`Site::wrap`] sees it.
pub type Upstream = Box<dyn Stream>;

/// What [`Site::screen`] decides about a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Screened {
    /// Relay it, with its head (and whatever arrived with it) replaced
    /// when given.
    Pass(Option<Vec<u8>>),
    /// Answer with this complete HTTP response, then close.
    Answer(Vec<u8>),
}

/// One visit to a slug, as the [`Site`] sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Visit<'a> {
    /// The slug the request's host names.
    pub slug: &'a str,
    /// Whether the relay's links are `https` ([`PublicBase::secure`]):
    /// cookies may be `Secure`, and HSTS applies.
    pub secure: bool,
    /// Where the visitor's connection came from, as the front's
    /// [`ClientAddr`] says to read it; `None` when unknown (a connection
    /// served without its peer, or a trusted proxy that named none). From
    /// a header, the port is 0.
    pub peer: Option<SocketAddr>,
}

/// Where a front reads a visitor's address from ([`Visit::peer`]).
///
/// Trust a proxy's word only when every connection comes through that
/// proxy: a visitor reaching the front directly could otherwise name any
/// address it likes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClientAddr {
    /// The connection's own peer, as the embedder hands it over
    /// ([`Front::serve_from`]).
    #[default]
    Socket,
    /// The IP address in this request header, which a proxy in front sets
    /// (`Fly-Client-IP`, say). A request with none, more than one, or one
    /// that is not an IP address has no peer.
    Header(String),
    /// A PROXY protocol header (version 1 or 2) that a proxy in front
    /// sends before anything else on every connection; a connection
    /// without one is closed. A `LOCAL` (or `UNKNOWN`) header keeps the
    /// connection's own peer.
    ProxyProtocol,
}

/// A page the front answers with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Page<'a> {
    /// The bare domain, or a host that names no slug (200).
    Index,
    /// No connected host published the slug of `host` (404).
    NotFound {
        /// The host name asked for (`<slug>.<domain>`).
        host: &'a str,
    },
    /// The slug's host refused this visitor (403).
    Forbidden {
        /// The host name asked for.
        host: &'a str,
    },
    /// The slug could not be reached, for `reason` (502).
    Unavailable {
        /// The host name asked for.
        host: &'a str,
        /// Why, for people.
        reason: &'a str,
    },
    /// The request isn't HTTP the front can read (400).
    BadRequest,
    /// The request head is longer than [`MAX_HEAD`] (431).
    TooLarge,
    /// The front has no room for another connection now
    /// ([`FrontLimits::max_pending`]) (503).
    Overloaded,
}

impl Page<'_> {
    /// Its HTTP status.
    #[must_use]
    pub const fn status(&self) -> u16 {
        match self {
            Self::Index => 200,
            Self::NotFound { .. } => 404,
            Self::Forbidden { .. } => 403,
            Self::Unavailable { .. } => 502,
            Self::BadRequest => 400,
            Self::TooLarge => 431,
            Self::Overloaded => 503,
        }
    }
}

/// A page's title (text) and body (HTML).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageText {
    /// The title, as text: [`render_page`] escapes it.
    pub title: String,
    /// The body, as HTML: anything taken from the request (the host, a
    /// reason) must be escaped ([`escape`]).
    pub body: String,
}

impl PageText {
    /// A page titled `title` with `body`.
    #[must_use]
    pub fn new(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
        }
    }
}

/// What is the application's about a relay's front (see the [module
/// documentation](self)). Every method has a default.
pub trait Site: Send + Sync + 'static {
    /// Whether to route `slug` at all; a host naming a slug it doesn't take
    /// gets the index page.
    fn accepts(&self, slug: &str) -> bool {
        let _ = slug;
        true
    }

    /// Look at a request before it is relayed: let it through (its head
    /// unchanged, or replaced), or answer it here. `head` is the request
    /// head and whatever arrived with it; a replacement must keep what
    /// follows the head.
    fn screen(&self, visit: &Visit<'_>, head: &[u8]) -> Screened {
        let _ = (visit, head);
        Screened::Pass(None)
    }

    /// The stream the front relays to the slug: `upstream` itself, or a
    /// wrapper that changes what passes.
    fn wrap(&self, visit: &Visit<'_>, upstream: Upstream) -> Upstream {
        let _ = visit;
        upstream
    }

    /// The title and body of `page` ([`default_page`] unless overridden).
    fn page(&self, page: &Page<'_>) -> PageText {
        default_page(page, None)
    }

    /// The whole response for `page` with `text` ([`render_page`] unless
    /// overridden).
    fn render(&self, page: &Page<'_>, text: &PageText) -> Vec<u8> {
        render_page(page.status(), &text.title, &text.body)
    }
}

/// A [`Site`] with the default pages, routing every slug, screening and
/// wrapping nothing, its index naming `contact` for abuse reports when
/// given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefaultSite {
    /// Where to report abuse (an email address).
    pub contact: Option<String>,
}

impl Site for DefaultSite {
    fn page(&self, page: &Page<'_>) -> PageText {
        default_page(page, self.contact.as_deref())
    }
}

/// The default text of `page`, the index naming `contact` for abuse
/// reports when given.
#[must_use]
pub fn default_page(page: &Page<'_>, contact: Option<&str>) -> PageText {
    match page {
        Page::Index => {
            let contact = contact.map_or_else(String::new, |contact| {
                let contact = escape(contact);
                format!("<p>Report abuse: <a href=\"mailto:{contact}\">{contact}</a></p>")
            });
            PageText::new(
                "Share relay",
                format!(
                    "<p>This relay carries links to apps shared from machines that dial it. \
                     A link names its app; this page names none.</p>{contact}"
                ),
            )
        }
        Page::NotFound { host } => PageText::new(
            "No such app",
            format!("<p>Nothing is shared at <b>{}</b>.</p>", escape(host)),
        ),
        Page::Forbidden { host } => PageText::new(
            "Not shared with you",
            format!("<p>You may not reach <b>{}</b>.</p>", escape(host)),
        ),
        Page::Unavailable { host, reason } => PageText::new(
            "App unreachable",
            format!(
                "<p><b>{}</b> could not be reached: {}</p>",
                escape(host),
                escape(reason)
            ),
        ),
        Page::BadRequest => PageText::new(
            "Bad request",
            "<p>That isn't an HTTP request the relay can read.</p>",
        ),
        Page::TooLarge => {
            PageText::new("Request too large", "<p>The request head is too large.</p>")
        }
        Page::Overloaded => {
            PageText::new("Busy", "<p>The relay is busy; try again in a moment.</p>")
        }
    }
}

/// A small HTML page as a complete response with `status`, closing the
/// connection.
#[must_use]
pub fn render_page(status: u16, title: &str, body: &str) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Bad Gateway",
    };
    let page = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font:15px/1.5 system-ui,sans-serif;max-width:40em;margin:3em auto;padding:0 1em}}\
         code{{font-size:90%}}</style></head><body><h1>{title}</h1>{body}</body></html>",
        title = escape(title),
    );
    format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html; charset=utf-8\r\n\
         content-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{page}",
        page.len()
    )
    .into_bytes()
}

/// `text` safe inside HTML text and double-quoted attributes.
#[must_use]
pub fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// A relay's public front: visitors' connections routed to slugs (see the
/// [module documentation](self)).
#[derive(Clone)]
pub struct Front {
    relay: Arc<ShareRelay>,
    site: Arc<dyn Site>,
    tls: Option<Arc<rustls::ServerConfig>>,
    limits: FrontLimits,
    client_addr: ClientAddr,
    pending: Arc<AtomicUsize>,
    per_slug: Arc<Mutex<BTreeMap<String, usize>>>,
}

impl std::fmt::Debug for Front {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Front")
            .field("relay", &self.relay)
            .field("tls", &self.tls.is_some())
            .field("limits", &self.limits)
            .field("client_addr", &self.client_addr)
            .finish_non_exhaustive()
    }
}

impl Front {
    /// The front of `relay`, as `site` says, serving plain HTTP.
    #[must_use]
    pub fn new(relay: Arc<ShareRelay>, site: Arc<dyn Site>) -> Self {
        Self {
            relay,
            site,
            tls: None,
            limits: FrontLimits::default(),
            client_addr: ClientAddr::default(),
            pending: Arc::default(),
            per_slug: Arc::default(),
        }
    }

    /// Bound visitors' connections with `limits` instead of
    /// [`FrontLimits::default`].
    #[must_use]
    pub const fn with_limits(mut self, limits: FrontLimits) -> Self {
        self.limits = limits;
        self
    }

    /// How it bounds visitors' connections.
    #[must_use]
    pub const fn limits(&self) -> &FrontLimits {
        &self.limits
    }

    /// Read visitors' addresses as `client_addr` says instead of from
    /// their connections ([`ClientAddr::Socket`]).
    #[must_use]
    pub fn with_client_addr(mut self, client_addr: ClientAddr) -> Self {
        self.client_addr = client_addr;
        self
    }

    /// Where it reads visitors' addresses from.
    #[must_use]
    pub const fn client_addr(&self) -> &ClientAddr {
        &self.client_addr
    }

    /// Serve HTTPS with `config` too (a certificate for `*.<domain>`).
    #[must_use]
    pub fn with_tls(mut self, config: Arc<rustls::ServerConfig>) -> Self {
        self.tls = Some(config);
        self
    }

    /// The relay it routes to.
    #[must_use]
    pub const fn relay(&self) -> &Arc<ShareRelay> {
        &self.relay
    }

    fn links(&self) -> &PublicBase {
        self.relay.links()
    }

    /// Serve one visitor's connection: HTTPS when it starts a TLS
    /// handshake and the front has a TLS configuration, else HTTP.
    ///
    /// Returns when either side closes, or when a limit ends the
    /// connection ([`FrontLimits`]).
    ///
    /// # Errors
    ///
    /// * Reading from or writing to either stream failed
    /// * The TLS handshake failed (a visitor that doesn't trust the
    ///   certificate, say)
    /// * The request head can't be read (more than [`MAX_HEAD`] bytes, or
    ///   not HTTP), after answering it when possible
    /// * [`io::ErrorKind::TimedOut`]: the request head did not arrive
    ///   within [`FrontLimits::head_timeout`], or the relayed connection
    ///   was idle for [`FrontLimits::idle_timeout`]
    /// * The front had no room for the connection
    ///   ([`FrontLimits::max_pending`]), after answering it
    pub async fn serve<C: Stream>(&self, client: C) -> io::Result<()> {
        self.serve_from(client, None).await
    }

    /// [`Self::serve`] for a connection from `peer` ([`Visit::peer`],
    /// unless the front reads visitors' addresses elsewhere:
    /// [`ClientAddr`]).
    ///
    /// # Errors
    ///
    /// * See [`Self::serve`]
    /// * With [`ClientAddr::ProxyProtocol`]: no valid PROXY header
    pub async fn serve_from<C: Stream>(
        &self,
        mut client: C,
        peer: Option<SocketAddr>,
    ) -> io::Result<()> {
        let Some(pending) = Pending::enter(&self.pending, self.limits.max_pending) else {
            return Err(self.overloaded(&mut client).await);
        };
        let deadline = Instant::now() + self.limits.head_timeout;
        let peer = if self.client_addr == ClientAddr::ProxyProtocol {
            within(deadline, read_proxy_header(&mut client))
                .await??
                .map_or(peer, Some)
        } else {
            peer
        };
        let mut first = [0; 1];
        if within(deadline, client.read(&mut first)).await?? == 0 {
            return Ok(());
        }
        let client = Prefixed::new(first.to_vec(), client);
        match &self.tls {
            Some(config) if first[0] == HANDSHAKE => {
                let accepted = switchy_rustls::accept(Arc::clone(config), client);
                let stream = within(deadline, accepted).await??;
                self.route(stream, deadline, peer, pending).await
            }
            _ => self.route(client, deadline, peer, pending).await,
        }
    }

    /// Serve one visitor's connection as plain HTTP (one already
    /// decrypted, say), its request head within
    /// [`FrontLimits::head_timeout`] from now.
    ///
    /// # Errors
    ///
    /// * See [`Self::serve`]
    pub async fn serve_http<C: Stream>(&self, client: C) -> io::Result<()> {
        self.serve_http_from(client, None).await
    }

    /// [`Self::serve_http`] for a connection from `peer` (see
    /// [`Self::serve_from`]; a PROXY header has been read already, if
    /// there was one).
    ///
    /// # Errors
    ///
    /// * See [`Self::serve`]
    pub async fn serve_http_from<C: Stream>(
        &self,
        mut client: C,
        peer: Option<SocketAddr>,
    ) -> io::Result<()> {
        let Some(pending) = Pending::enter(&self.pending, self.limits.max_pending) else {
            return Err(self.overloaded(&mut client).await);
        };
        let deadline = Instant::now() + self.limits.head_timeout;
        self.route(client, deadline, peer, pending).await
    }

    /// Read the request head by `deadline`, route it to its slug, and relay
    /// (`pending` held until the slug's host answers).
    async fn route<C: Stream>(
        &self,
        mut client: C,
        deadline: Instant,
        peer: Option<SocketAddr>,
        pending: Pending,
    ) -> io::Result<()> {
        let Some(head) = within(deadline, self.read_head(&mut client)).await?? else {
            return Ok(());
        };
        let Ok(host) = host_of(&head) else {
            self.answer(&mut client, &Page::BadRequest).await?;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed request head",
            ));
        };
        let slug = host
            .as_deref()
            .and_then(|host| self.links().slug_of(host))
            .filter(|slug| self.site.accepts(slug));
        let Some(slug) = slug else {
            return self.answer(&mut client, &Page::Index).await;
        };
        let peer = match &self.client_addr {
            ClientAddr::Header(name) => client_ip_of(&head, name).map(|ip| SocketAddr::new(ip, 0)),
            ClientAddr::Socket | ClientAddr::ProxyProtocol => peer,
        };
        let visit = Visit {
            slug: &slug,
            secure: self.links().secure(),
            peer,
        };
        let head = match self.site.screen(&visit, &head) {
            Screened::Pass(None) => head,
            Screened::Pass(Some(replaced)) => replaced,
            Screened::Answer(response) => {
                client.write_all(&response).await?;
                return client.shutdown().await;
            }
        };
        let host = self.links().host_name(&slug);
        let unavailable = |reason: &str| -> Vec<u8> {
            self.response(&Page::Unavailable {
                host: &host,
                reason,
            })
        };
        let Some(in_flight) = SlugGuard::enter(&self.per_slug, &slug, self.limits.max_per_slug)
        else {
            drop(pending);
            client.write_all(&unavailable(BUSY_REASON)).await?;
            return client.shutdown().await;
        };
        let opened = self.relay.open(&slug).await;
        drop(pending);
        let refused = match opened {
            Ok(forwarded) if forwarded.datagrams => unavailable(DATAGRAMS_REASON),
            Ok(forwarded) => {
                let mut upstream = self.site.wrap(&visit, Box::new(forwarded.stream));
                upstream.write_all(&head).await?;
                let relayed = relay(client, upstream, self.limits.idle_timeout).await;
                drop(in_flight);
                return relayed;
            }
            Err(Refusal::NotFound) => self.response(&Page::NotFound { host: &host }),
            Err(Refusal::Forbidden) => self.response(&Page::Forbidden { host: &host }),
            Err(Refusal::Busy) => unavailable(BUSY_REASON),
            Err(Refusal::Unavailable(reason)) => unavailable(&reason),
            Err(refusal) => unavailable(&refusal.to_string()),
        };
        drop(in_flight);
        client.write_all(&refused).await?;
        client.shutdown().await
    }

    /// Answer a connection the front has no room for (503) and close it,
    /// reading what the visitor sent meanwhile (so the answer isn't lost to
    /// a reset), all within [`OVERLOADED_WRITE`].
    async fn overloaded<C: Stream>(&self, client: &mut C) -> io::Error {
        let answered = async {
            self.answer(client, &Page::Overloaded).await?;
            let mut sink = [0; 4096];
            let mut drained = 0;
            while drained < MAX_HEAD {
                let read = client.read(&mut sink).await?;
                if read == 0 {
                    break;
                }
                drained += read;
            }
            io::Result::Ok(())
        };
        let _ = switchy_async::time::timeout(OVERLOADED_WRITE, answered).await;
        io::Error::other("too many connections waiting to be routed")
    }

    fn response(&self, page: &Page<'_>) -> Vec<u8> {
        self.site.render(page, &self.site.page(page))
    }

    /// Answer with `page` and close.
    async fn answer<C: Stream>(&self, client: &mut C, page: &Page<'_>) -> io::Result<()> {
        client.write_all(&self.response(page)).await?;
        client.shutdown().await
    }

    /// The request head (up to and including the blank line) plus whatever
    /// arrived with it, or `None` when the visitor closed before sending
    /// any.
    async fn read_head<C: Stream>(&self, client: &mut C) -> io::Result<Option<Vec<u8>>> {
        let mut head = Vec::with_capacity(4096);
        let mut chunk = [0; 4096];
        loop {
            let read = client.read(&mut chunk).await?;
            if read == 0 {
                if head.is_empty() {
                    return Ok(None);
                }
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            // Search only where the end could be: the new bytes and the
            // three before them.
            let from = head.len().saturating_sub(3);
            head.extend_from_slice(&chunk[..read]);
            if head[from..].windows(4).any(|window| window == b"\r\n\r\n") {
                return Ok(Some(head));
            }
            if head.len() > MAX_HEAD {
                self.answer(client, &Page::TooLarge).await?;
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "request head too large",
                ));
            }
        }
    }
}

/// `future`, unless `deadline` passes first ([`io::ErrorKind::TimedOut`]).
async fn within<F: Future>(deadline: Instant, future: F) -> io::Result<F::Output> {
    switchy_async::time::timeout_at(deadline, future)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the request head took too long"))
}

/// A connection counted against [`FrontLimits::max_pending`] until dropped.
struct Pending(Arc<AtomicUsize>);

impl Pending {
    /// Count one more in `count`, unless `max` already are.
    fn enter(count: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |now| {
                (now < max).then_some(now + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(count)))
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A connection counted against [`FrontLimits::max_per_slug`] until
/// dropped.
struct SlugGuard {
    counts: Arc<Mutex<BTreeMap<String, usize>>>,
    slug: String,
}

impl SlugGuard {
    /// Count one more for `slug` in `counts`, unless `max` already are.
    fn enter(counts: &Arc<Mutex<BTreeMap<String, usize>>>, slug: &str, max: usize) -> Option<Self> {
        let mut locked = counts.lock().unwrap_or_else(PoisonError::into_inner);
        let count = locked.entry(slug.to_owned()).or_default();
        if *count >= max {
            if *count == 0 {
                locked.remove(slug);
            }
            return None;
        }
        *count += 1;
        drop(locked);
        Some(Self {
            counts: Arc::clone(counts),
            slug: slug.to_owned(),
        })
    }
}

impl Drop for SlugGuard {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.slug) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.slug);
            }
        }
    }
}

/// A stream counting the bytes read from it into a shared tally, so a
/// relay can tell when neither side has sent anything for a while.
struct Counted<S> {
    inner: S,
    tally: Arc<AtomicU64>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let polled = Pin::new(&mut this.inner).poll_read(cx, buf);
        let read = buf.filled().len() - before;
        if read > 0 {
            this.tally.fetch_add(read as u64, Ordering::Relaxed);
        }
        polled
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Copy bytes both ways until both directions end, finishing each side's
/// writing when its input ends (a half-close carries over), or until
/// neither side has sent a byte for `idle` ([`io::ErrorKind::TimedOut`]).
async fn relay<A: Stream, B: Stream>(a: A, b: B, idle: Option<Duration>) -> io::Result<()> {
    let Some(idle) = idle else {
        return copy_both(a, b).await;
    };
    let tally = Arc::new(AtomicU64::new(0));
    let a = Counted {
        inner: a,
        tally: Arc::clone(&tally),
    };
    let b = Counted {
        inner: b,
        tally: Arc::clone(&tally),
    };
    let watched = async {
        let mut seen = tally.load(Ordering::Relaxed);
        loop {
            switchy_async::time::sleep(idle).await;
            let now = tally.load(Ordering::Relaxed);
            if now == seen {
                return;
            }
            seen = now;
        }
    };
    switchy_async::select! {
        copied = copy_both(a, b) => copied,
        () = watched => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the relayed connection was idle too long",
        )),
    }
}

/// Copy bytes both ways until both directions end.
async fn copy_both<A: Stream, B: Stream>(a: A, b: B) -> io::Result<()> {
    let (mut a_read, mut a_write) = switchy_async::io::split(a);
    let (mut b_read, mut b_write) = switchy_async::io::split(b);
    let forward = async {
        let copied = switchy_async::io::copy(&mut a_read, &mut b_write).await;
        let finished = b_write.shutdown().await;
        copied.and(finished)
    };
    let backward = async {
        let copied = switchy_async::io::copy(&mut b_read, &mut a_write).await;
        let finished = a_write.shutdown().await;
        copied.and(finished)
    };
    let (forward, backward) = switchy_async::join!(forward, backward);
    forward.and(backward)
}

/// A head that isn't an HTTP request.
struct Malformed;

/// The `Host` header of a complete request head; `None` when it has none.
///
/// A head with more than one `Host`, or whose target is not a path (an
/// absolute URL naming another host, say), is malformed: the front routes
/// by `Host`, and the app must not see a different one.
fn host_of(head: &[u8]) -> Result<Option<String>, Malformed> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut headers);
    match request.parse(head) {
        Ok(httparse::Status::Complete(_)) => {}
        Ok(httparse::Status::Partial) | Err(_) => return Err(Malformed),
    }
    if !request
        .path
        .is_some_and(|path| path.starts_with('/') || path == "*")
    {
        return Err(Malformed);
    }
    let mut hosts = request
        .headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case("host"));
    let first = hosts.next();
    if hosts.next().is_some() {
        return Err(Malformed);
    }
    let host = first
        .map(|header| std::str::from_utf8(header.value).map_err(|_| Malformed))
        .transpose()?;
    Ok(host.map(|host| host.trim().to_owned()))
}

/// The IP address in the one `name` header of a complete request head;
/// `None` when there is none, more than one, or it is not an IP address.
fn client_ip_of(head: &[u8], name: &str) -> Option<IpAddr> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut headers);
    request.parse(head).ok()?;
    let mut values = request
        .headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(name));
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    std::str::from_utf8(value.value).ok()?.trim().parse().ok()
}

/// The PROXY protocol version 2 signature.
const PROXY_V2: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";

/// The longest PROXY protocol version 1 header.
const PROXY_V1_MAX: usize = 107;

/// The most of a PROXY protocol version 2 header's addresses (and TLVs)
/// read.
const PROXY_V2_MAX: usize = 4096;

/// Read a PROXY protocol header (version 1 or 2) from the start of
/// `client`: the client's address, or `None` for a `LOCAL` or `UNKNOWN`
/// one (the connection's own peer stands).
async fn read_proxy_header<C: Stream>(client: &mut C) -> io::Result<Option<SocketAddr>> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut start = [0; 12];
    client.read_exact(&mut start).await?;
    if start == PROXY_V2 {
        let mut fixed = [0; 4];
        client.read_exact(&mut fixed).await?;
        let [version_command, family, high, low] = fixed;
        let length = usize::from(u16::from_be_bytes([high, low]));
        if version_command >> 4 != 2 || length > PROXY_V2_MAX {
            return Err(invalid("invalid PROXY header"));
        }
        let mut rest = vec![0; length];
        client.read_exact(&mut rest).await?;
        return match (version_command & 0x0f, family >> 4) {
            (1, 1) if rest.len() >= 12 => {
                let ip = Ipv4Addr::new(rest[0], rest[1], rest[2], rest[3]);
                let port = u16::from_be_bytes([rest[8], rest[9]]);
                Ok(Some(SocketAddr::new(IpAddr::V4(ip), port)))
            }
            (1, 2) if rest.len() >= 36 => {
                let mut octets = [0; 16];
                octets.copy_from_slice(&rest[..16]);
                let port = u16::from_be_bytes([rest[32], rest[33]]);
                Ok(Some(SocketAddr::new(
                    IpAddr::V6(Ipv6Addr::from(octets)),
                    port,
                )))
            }
            // LOCAL (the proxy's own connection), or no address the front
            // reads: the socket's peer stands.
            (0 | 1, _) => Ok(None),
            _ => Err(invalid("invalid PROXY header")),
        };
    }
    if !start.starts_with(b"PROXY ") {
        return Err(invalid("no PROXY header"));
    }
    let mut line = start.to_vec();
    while !line.ends_with(b"\r\n") {
        if line.len() >= PROXY_V1_MAX {
            return Err(invalid("invalid PROXY header"));
        }
        let mut byte = [0; 1];
        client.read_exact(&mut byte).await?;
        line.push(byte[0]);
    }
    let line = std::str::from_utf8(&line[..line.len() - 2])
        .map_err(|_| invalid("invalid PROXY header"))?;
    let fields: Vec<&str> = line.split(' ').collect();
    match fields.as_slice() {
        ["PROXY", "UNKNOWN", ..] => Ok(None),
        ["PROXY", "TCP4" | "TCP6", source, _, port, _] => {
            let ip: IpAddr = source
                .parse()
                .map_err(|_| invalid("invalid PROXY header"))?;
            let port: u16 = port.parse().map_err(|_| invalid("invalid PROXY header"))?;
            Ok(Some(SocketAddr::new(ip, port)))
        }
        _ => Err(invalid("invalid PROXY header")),
    }
}

/// A stream that yields `prefix` before the rest of `inner`: bytes already
/// read to decide what the connection is, given back.
#[derive(Debug)]
pub struct Prefixed<S> {
    prefix: Vec<u8>,
    at: usize,
    inner: S,
}

impl<S> Prefixed<S> {
    /// `inner`, with `prefix` read first.
    pub const fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix,
            at: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Prefixed<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.at < this.prefix.len() {
            let rest = &this.prefix[this.at..];
            let taken = rest.len().min(buf.remaining());
            buf.put_slice(&rest[..taken]);
            this.at += taken;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Prefixed<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// A TLS configuration serving the PEM certificate chain at `cert` with the
/// PEM private key at `key` (a wildcard certificate for `*.<domain>`), over
/// HTTP/1.1, with rustls's `ring` provider.
///
/// # Errors
///
/// * Either file can't be read, holds no certificate or key, or they don't
///   make a configuration
pub fn load_tls(cert: &Path, key: &Path) -> io::Result<Arc<rustls::ServerConfig>> {
    use rustls::pki_types::pem::PemObject as _;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let read = |path: &Path| {
        std::fs::read(path).map_err(|error| {
            io::Error::new(error.kind(), format!("open {}: {error}", path.display()))
        })
    };
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
    let chain = CertificateDer::pem_slice_iter(&read(cert)?)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| invalid(format!("{}: {error}", cert.display())))?;
    if chain.is_empty() {
        return Err(invalid(format!("no certificate in {}", cert.display())));
    }
    let private = PrivateKeyDer::from_pem_slice(&read(key)?)
        .map_err(|_| invalid(format!("no private key in {}", key.display())))?;
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| invalid(error.to_string()))?
    .with_no_client_auth()
    .with_single_cert(chain, private)
    .map_err(|error| invalid(error.to_string()))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// `chain` and `key` (PEM) written for [`load_tls`], in tests.
#[cfg(test)]
pub(crate) fn pem_files(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let certified = rcgen::generate_simple_self_signed(vec!["*.share.localhost".to_owned()])
        .expect("a self-signed certificate");
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    std::fs::write(&cert, certified.cert.pem()).unwrap();
    std::fs::write(&key, certified.signing_key.serialize_pem()).unwrap();
    (cert, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_small_html_responses() {
        let response = String::from_utf8(render_page(404, "No <such>", "<p>x</p>")).unwrap();
        let page = "<!doctype html><html><head><meta charset=\"utf-8\"><title>No &lt;such&gt;</title>\
                    <style>body{font:15px/1.5 system-ui,sans-serif;max-width:40em;margin:3em auto;padding:0 1em}\
                    code{font-size:90%}</style></head><body><h1>No &lt;such&gt;</h1><p>x</p></body></html>";
        assert_eq!(
            response,
            format!(
                "HTTP/1.1 404 Not Found\r\ncontent-type: text/html; charset=utf-8\r\n\
                 content-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{page}",
                page.len()
            )
        );
        assert!(
            String::from_utf8(render_page(502, "x", ""))
                .unwrap()
                .starts_with("HTTP/1.1 502 Bad Gateway\r\n")
        );
        assert_eq!(
            escape(r#"<a href="x">'&'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
        let index = default_page(&Page::Index, Some("abuse@example.com"));
        assert!(index.body.contains("mailto:abuse@example.com"));
        assert!(!default_page(&Page::Index, None).body.contains("mailto"));
        let unavailable = default_page(
            &Page::Unavailable {
                host: "a.b",
                reason: "<down>",
            },
            None,
        );
        assert!(unavailable.body.contains("&lt;down&gt;"));
        for (page, status) in [
            (Page::Index, 200),
            (Page::NotFound { host: "" }, 404),
            (Page::Forbidden { host: "" }, 403),
            (
                Page::Unavailable {
                    host: "",
                    reason: "",
                },
                502,
            ),
            (Page::BadRequest, 400),
            (Page::TooLarge, 431),
            (Page::Overloaded, 503),
        ] {
            assert_eq!(page.status(), status);
        }
    }

    #[test]
    fn hosts_are_read_from_complete_heads() {
        assert_eq!(
            host_of(b"GET / HTTP/1.1\r\nhOsT:  a.b  \r\n\r\n").ok(),
            Some(Some("a.b".to_owned()))
        );
        assert_eq!(host_of(b"GET / HTTP/1.1\r\n\r\n").ok(), Some(None));
        assert!(host_of(b"NOT HTTP\r\n\r\n").is_err());
        assert!(host_of(b"GET / HTTP/1.1\r\nHost: a.b\r\nHost: c.d\r\n\r\n").is_err());
        assert!(host_of(b"GET http://c.d/ HTTP/1.1\r\nHost: a.b\r\n\r\n").is_err());
        assert!(host_of(b"OPTIONS * HTTP/1.1\r\nHost: a.b\r\n\r\n").is_ok());
    }

    #[test]
    fn client_ips_are_read_from_one_trusted_header() {
        let ip = |head: &[u8]| client_ip_of(head, "fly-client-ip");
        assert_eq!(
            ip(b"GET / HTTP/1.1\r\nHost: a\r\nFly-Client-IP: 203.0.113.9\r\n\r\n"),
            Some("203.0.113.9".parse().unwrap())
        );
        assert_eq!(
            ip(b"GET / HTTP/1.1\r\nfly-client-ip:  2001:db8::1 \r\n\r\n"),
            Some("2001:db8::1".parse().unwrap())
        );
        assert_eq!(ip(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n"), None);
        assert_eq!(ip(b"GET / HTTP/1.1\r\nFly-Client-IP: nope\r\n\r\n"), None);
        assert_eq!(
            ip(b"GET / HTTP/1.1\r\nFly-Client-IP: 1.1.1.1\r\nFly-Client-IP: 2.2.2.2\r\n\r\n"),
            None
        );
    }

    async fn proxied(header: &[u8]) -> (io::Result<Option<SocketAddr>>, Vec<u8>) {
        let (mut near, mut far) = switchy_async::io::duplex(1024);
        far.write_all(header).await.unwrap();
        far.write_all(b"GET").await.unwrap();
        drop(far);
        let read = read_proxy_header(&mut near).await;
        let mut rest = Vec::new();
        let _ = near.read_to_end(&mut rest).await;
        (read, rest)
    }

    #[switchy_async::test]
    async fn proxy_headers_name_the_client() {
        let (read, rest) = proxied(b"PROXY TCP4 203.0.113.9 10.0.0.1 51234 443\r\n").await;
        assert_eq!(read.unwrap(), Some("203.0.113.9:51234".parse().unwrap()));
        assert_eq!(rest, b"GET");
        let (read, _) = proxied(b"PROXY TCP6 2001:db8::1 2001:db8::2 4000 443\r\n").await;
        assert_eq!(read.unwrap(), Some("[2001:db8::1]:4000".parse().unwrap()));
        let (read, rest) = proxied(b"PROXY UNKNOWN\r\n").await;
        assert_eq!(read.unwrap(), None);
        assert_eq!(rest, b"GET");
        let mut v2 = PROXY_V2.to_vec();
        v2.extend_from_slice(&[
            0x21, 0x11, 0, 12, 198, 51, 100, 7, 10, 0, 0, 1, 0x1f, 0x90, 1, 187,
        ]);
        let (read, rest) = proxied(&v2).await;
        assert_eq!(read.unwrap(), Some("198.51.100.7:8080".parse().unwrap()));
        assert_eq!(rest, b"GET");
        let mut local = PROXY_V2.to_vec();
        local.extend_from_slice(&[0x20, 0x00, 0, 0]);
        assert_eq!(proxied(&local).await.0.unwrap(), None);
        assert!(proxied(b"GET / HTTP/1.1\r\n\r\n").await.0.is_err());
        assert!(
            proxied(b"PROXY TCP4 nope 10.0.0.1 1 2\r\n")
                .await
                .0
                .is_err()
        );
    }

    #[test]
    fn tls_is_loaded_from_pem_files() {
        let dir = std::env::temp_dir().join(format!(
            "switchy-share-relay-tls-{}",
            switchy_p2p::SecretKey::generate().public()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (cert, key) = pem_files(&dir);
        let config = load_tls(&cert, &key).unwrap();
        assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);
        assert!(load_tls(&dir.join("missing.pem"), &key).is_err());
        assert!(load_tls(&key, &key).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
