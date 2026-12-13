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
//! bounds each [`Front::serve`] as it likes. With a TLS configuration, one
//! port serves HTTPS and plain HTTP both: a TLS handshake's first byte
//! (`0x16`) starts no HTTP request.

use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use switchy_async::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use switchy_connect::forward::Refusal;
use switchy_rustls::rustls;

use crate::links::PublicBase;
use crate::relay::ShareRelay;

/// Longest request head read before routing. Real heads are a few KiB; a
/// longer one is refused rather than buffered.
pub const MAX_HEAD: usize = 32 * 1024;

/// The first byte of a TLS handshake record.
const HANDSHAKE: u8 = 0x16;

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
}

impl std::fmt::Debug for Front {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Front")
            .field("relay", &self.relay)
            .field("tls", &self.tls.is_some())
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
        }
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
    /// Returns when either side closes. The caller bounds how long a
    /// visitor may take to send its request head.
    ///
    /// # Errors
    ///
    /// * Reading from or writing to either stream failed
    /// * The TLS handshake failed (a visitor that doesn't trust the
    ///   certificate, say)
    /// * The request head can't be read (more than [`MAX_HEAD`] bytes, or
    ///   not HTTP), after answering it when possible
    pub async fn serve<C: Stream>(&self, mut client: C) -> io::Result<()> {
        let mut first = [0; 1];
        if client.read(&mut first).await? == 0 {
            return Ok(());
        }
        let client = Prefixed::new(first.to_vec(), client);
        match &self.tls {
            Some(config) if first[0] == HANDSHAKE => {
                let stream = switchy_rustls::accept(Arc::clone(config), client).await?;
                self.serve_http(stream).await
            }
            _ => self.serve_http(client).await,
        }
    }

    /// Serve one visitor's connection as plain HTTP (one already
    /// decrypted, say).
    ///
    /// # Errors
    ///
    /// * See [`Self::serve`]
    pub async fn serve_http<C: Stream>(&self, mut client: C) -> io::Result<()> {
        let Some(head) = self.read_head(&mut client).await? else {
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
        let visit = Visit {
            slug: &slug,
            secure: self.links().secure(),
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
        let refused = match self.relay.open(&slug).await {
            Ok(forwarded) if forwarded.datagrams => unavailable(DATAGRAMS_REASON),
            Ok(forwarded) => {
                let mut upstream = self.site.wrap(&visit, Box::new(forwarded.stream));
                upstream.write_all(&head).await?;
                return relay(client, upstream).await;
            }
            Err(Refusal::NotFound) => self.response(&Page::NotFound { host: &host }),
            Err(Refusal::Forbidden) => self.response(&Page::Forbidden { host: &host }),
            Err(Refusal::Busy) => unavailable(BUSY_REASON),
            Err(Refusal::Unavailable(reason)) => unavailable(&reason),
            Err(refusal) => unavailable(&refusal.to_string()),
        };
        client.write_all(&refused).await?;
        client.shutdown().await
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

/// Copy bytes both ways until both directions end, finishing each side's
/// writing when its input ends (a half-close carries over).
async fn relay<A: Stream, B: Stream>(a: A, b: B) -> io::Result<()> {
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
fn host_of(head: &[u8]) -> Result<Option<String>, Malformed> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut headers);
    match request.parse(head) {
        Ok(httparse::Status::Complete(_)) => {}
        Ok(httparse::Status::Partial) | Err(_) => return Err(Malformed),
    }
    let host = request
        .headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case("host"))
        .map(|header| std::str::from_utf8(header.value).map_err(|_| Malformed))
        .transpose()?;
    Ok(host.map(|host| host.trim().to_owned()))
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
