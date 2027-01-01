//! Async HTTP/1.1 and HTTP/2 client over [`crate::net`] sockets and rustls
//! (`switchy_rustls`).
//!
//! The protocols are [`switchy_http_wire`]; this module supplies the async transport. Policy
//! is explicit and the same as [`crate::blocking`]: a per-request deadline covering
//! connect, request and the whole body; a connect timeout; a redirect limit; `https_only`;
//! proxies from the environment; the operating system's trust store.
//!
//! Connections are pooled per origin. HTTP/1.1 connections are kept alive and reused,
//! with an idle timeout, a cap on idle connections per host and a cap on connections per
//! host (requests beyond it wait for a connection to free up). With the `http2` feature,
//! TLS connections offer `h2` through ALPN; an HTTP/2 connection carries every request
//! to its origin concurrently, multiplexed on one connection.
//!
//! With the `http3` feature, a server that says it speaks HTTP/3 (`Alt-Svc`) is asked over it
//! the next time there is no connection. HTTP/2 is tried as well if that takes long, and
//! HTTP/3 left alone for a while if it does not work, as where a firewall drops UDP. Requests
//! through a proxy never use it.
//!
//! In a simulation (see [`crate::net`]) the client reaches the run's hosts, by their names.
//! Unless [`ClientBuilder::tls_config`] gives it a TLS configuration, `https` connections
//! are carried in the clear there (on port 443 like any other), so a simulated host serves
//! them as it serves `http`, and no proxies are read from the environment.
//!
//! ```rust,no_run
//! # async fn demo() -> Result<(), switchy_http::native::Error> {
//! let client = switchy_http::native::Client::builder()
//!     .timeout(std::time::Duration::from_secs(3))
//!     .redirect_limit(0)
//!     .build()?;
//! let response = client
//!     .post("https://relay.example/v1/start")
//!     .bearer_auth("key")
//!     .header("content-type", "application/json")
//!     .body(r#"{"publisher_id":1}"#)
//!     .send()
//!     .await?;
//! let body = response.bytes_limited(4096).await?;
//! # Ok(())
//! # }
//! ```

use std::{
    collections::BTreeMap,
    future::poll_fn,
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, Weak},
    task::{Context, Poll, Waker},
    time::Duration,
};

use crate::net::{ConnectError, SIMULATED, rt::time::Instant};
use switchy_async::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use switchy_async::socket::Keepalive;
use switchy_http_wire::{
    BodyDecoder, BodyKind, HeadReader, Headers, Limits, Parsed, Request, Response as Head, Scheme,
    Url, redirect,
};
use switchy_rustls::ClientTlsStream;

pub use crate::common::{Error, platform_tls};
use crate::common::{Proxies, proxy_authorization};

#[cfg(feature = "cache")]
mod cache;
#[cfg(feature = "http3")]
mod h3;
#[cfg(feature = "cache")]
pub use cache::{BoxedStorage, SharedCache};

const READ_CHUNK: usize = 16 * 1024;
const MAX_DRAIN: u64 = 64 * 1024;
/// Whether this build can decode content codings.
const DECODING: bool = cfg!(any(
    feature = "gzip",
    feature = "deflate",
    feature = "brotli",
    feature = "zstd"
));

type Tcp = crate::net::TcpStream;

/// Connection pool limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolConfig {
    /// Idle HTTP/1.1 connections kept per host.
    pub max_idle_per_host: usize,
    /// How long an idle connection (HTTP/1.1, or HTTP/2 with no streams) is kept.
    pub idle_timeout: Option<Duration>,
    /// Connections open at once per host (in use, idle or HTTP/2). Requests beyond it
    /// wait for one to be released.
    pub max_connections_per_host: usize,
}

impl Default for PoolConfig {
    /// Browser-like limits: 6 connections per host, 6 kept idle, 90 seconds idle.
    fn default() -> Self {
        Self {
            max_idle_per_host: 6,
            idle_timeout: Some(Duration::from_secs(90)),
            max_connections_per_host: 6,
        }
    }
}

/// When HTTP/2 is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Http2Options {
    /// Offer `h2` through ALPN on TLS connections.
    alpn: bool,
    /// Speak HTTP/2 directly on cleartext connections.
    prior_knowledge: bool,
}

/// Configures a [`Client`].
#[derive(Debug, Clone)]
pub struct ClientBuilder {
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    tcp_keepalive: Option<Keepalive>,
    redirect_limit: usize,
    https_only: bool,
    user_agent: Option<String>,
    proxies: Option<Proxies>,
    limits: Limits,
    tls: Option<Arc<rustls::ClientConfig>>,
    pool: PoolConfig,
    http2: Http2Options,
    http3: bool,
    decompress: bool,
    #[cfg(feature = "cookies")]
    cookies: Option<Arc<Mutex<switchy_http_cookie::CookieJar>>>,
    #[cfg(feature = "cache")]
    cache: Option<cache::SharedCache>,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self {
            timeout: None,
            connect_timeout: None,
            tcp_keepalive: None,
            redirect_limit: 10,
            https_only: false,
            user_agent: None,
            proxies: None,
            limits: Limits::DEFAULT,
            tls: None,
            pool: PoolConfig::default(),
            http2: Http2Options {
                alpn: cfg!(feature = "http2"),
                prior_knowledge: false,
            },
            http3: cfg!(feature = "http3"),
            decompress: true,
            #[cfg(feature = "cookies")]
            cookies: None,
            #[cfg(feature = "cache")]
            cache: None,
        }
    }
}

impl ClientBuilder {
    /// A deadline for each request: from connecting until the body has been read.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// A limit on connecting (TCP, proxy tunnel and TLS handshake).
    #[must_use]
    pub const fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    /// Has the operating system ask a silent server whether it is still there, so that a response without a [`Self::timeout`] fails when its server is gone.
    /// Without it such a response waits for as long as it is read.
    #[must_use]
    pub const fn tcp_keepalive(mut self, keepalive: Keepalive) -> Self {
        self.tcp_keepalive = Some(keepalive);
        self
    }

    /// The most redirects one request follows; 0 returns redirects as responses.
    #[must_use]
    pub const fn redirect_limit(mut self, limit: usize) -> Self {
        self.redirect_limit = limit;
        self
    }

    /// Refuse any request or redirect to a URL that is not `https`.
    #[must_use]
    pub const fn https_only(mut self, https_only: bool) -> Self {
        self.https_only = https_only;
        self
    }

    /// The `User-Agent` sent with every request.
    #[must_use]
    pub fn user_agent(mut self, user_agent: &str) -> Self {
        self.user_agent = Some(user_agent.to_owned());
        self
    }

    /// Ignore proxy environment variables.
    #[must_use]
    pub fn no_proxy(mut self) -> Self {
        self.proxies = Some(Proxies::default());
        self
    }

    /// Send every request through this HTTP proxy instead of the environment's.
    ///
    /// # Errors
    ///
    /// * [`Error::Url`] if `proxy` is not an `http` URL
    pub fn proxy(mut self, proxy: &str) -> Result<Self, Error> {
        let url = Url::parse(proxy).map_err(Error::Url)?;
        if url.scheme() != Scheme::Http {
            return Err(Error::Url(switchy_http_wire::Error::UnsupportedScheme));
        }
        self.proxies = Some(Proxies {
            http: Some(url.clone()),
            https: Some(url),
            no_proxy: Vec::new(),
        });
        Ok(self)
    }

    /// Parsing limits for response heads and chunked bodies.
    #[must_use]
    pub const fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Use this TLS configuration instead of the platform verifier. Its ALPN protocols
    /// are replaced by the client's.
    #[must_use]
    pub fn tls_config(mut self, config: Arc<rustls::ClientConfig>) -> Self {
        self.tls = Some(config);
        self
    }

    /// Connection pool limits.
    #[must_use]
    pub const fn pool(mut self, pool: PoolConfig) -> Self {
        self.pool = pool;
        self
    }

    /// Offer HTTP/2 through ALPN on TLS connections (on by default with the `http2`
    /// feature; without it this does nothing).
    #[must_use]
    pub const fn http2(mut self, enabled: bool) -> Self {
        self.http2.alpn = enabled;
        self
    }

    /// Speak HTTP/2 without negotiation on cleartext `http` connections (h2c with prior
    /// knowledge, RFC 9113 section 3.3). Needs the `http2` feature.
    #[must_use]
    pub const fn http2_prior_knowledge(mut self, enabled: bool) -> Self {
        self.http2.prior_knowledge = enabled;
        self
    }

    /// Use HTTP/3 with servers that say they speak it (on by default with the `http3` feature;
    /// without it this does nothing).
    #[must_use]
    pub const fn http3(mut self, enabled: bool) -> Self {
        self.http3 = enabled;
        self
    }

    /// Keep cookies in `jar` (feature `cookies`): `Set-Cookie` fields of every response
    /// (redirects included) are stored, and matching cookies are sent with every request
    /// that does not set its own `Cookie`. The client has no notion of sites, so every
    /// request counts as same-site and top-level. Times come from `switchy_time`.
    #[cfg(feature = "cookies")]
    #[must_use]
    pub fn cookie_store(mut self, jar: Arc<Mutex<switchy_http_cookie::CookieJar>>) -> Self {
        self.cookies = Some(jar);
        self
    }

    /// Keep cookies in a new, empty jar (see [`ClientBuilder::cookie_store`]).
    #[cfg(feature = "cookies")]
    #[must_use]
    pub fn cookies(self) -> Self {
        self.cookie_store(Arc::default())
    }

    /// Keep responses in an HTTP cache (RFC 9111) over `storage`: fresh responses are
    /// served from it, stale ones revalidated with `If-None-Match` /
    /// `If-Modified-Since`, following `Cache-Control` and `Vary`.
    #[cfg(feature = "cache")]
    #[must_use]
    pub fn cache(self, storage: impl switchy_http_cache::Storage + Send + 'static) -> Self {
        self.cache_store(Arc::new(Mutex::new(switchy_http_cache::HttpCache::new(
            cache::BoxedStorage::new(storage),
            switchy_http_cache::Policy::default(),
        ))))
    }

    /// Keep responses in an in-memory cache of at most `max_bytes` (see
    /// [`ClientBuilder::cache`]).
    #[cfg(feature = "cache")]
    #[must_use]
    pub fn memory_cache(self, max_bytes: usize) -> Self {
        self.cache(switchy_http_cache::MemoryStorage::new(max_bytes))
    }

    /// Share `cache` (which may be shared with other clients).
    #[cfg(feature = "cache")]
    #[must_use]
    pub fn cache_store(mut self, cache: cache::SharedCache) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Decode `gzip`, `deflate`, `br` and `zstd` response bodies (features `gzip`,
    /// `deflate`, `brotli` and `zstd`),
    /// offering them in `Accept-Encoding` unless the request sets `Accept-Encoding` or
    /// `Range` itself. On by default; without the features this does nothing.
    #[must_use]
    pub const fn decompress(mut self, enabled: bool) -> Self {
        self.decompress = enabled;
        self
    }

    /// Build the client.
    ///
    /// # Errors
    ///
    /// * [`Error::Tls`] if the platform certificate verifier cannot be set up
    pub fn build(self) -> Result<Client, Error> {
        let tls = match self.tls {
            Some(config) => Some(Tls::new((*config).clone())),
            None if SIMULATED => None,
            None => Some(Tls::new(platform_tls()?)),
        };
        #[cfg(not(feature = "http3"))]
        let _ = self.http3;
        let proxies = self.proxies.unwrap_or_else(|| {
            if SIMULATED {
                Proxies::default()
            } else {
                Proxies::from_env()
            }
        });
        Ok(Client {
            inner: Arc::new(Inner {
                timeout: self.timeout,
                connect_timeout: self.connect_timeout,
                tcp_keepalive: self.tcp_keepalive,
                redirect_limit: self.redirect_limit,
                https_only: self.https_only,
                user_agent: self.user_agent,
                proxies,
                limits: self.limits,
                tls,
                http2: Http2Options {
                    alpn: self.http2.alpn && cfg!(feature = "http2"),
                    prior_knowledge: self.http2.prior_knowledge && cfg!(feature = "http2"),
                },
                #[cfg(feature = "http3")]
                http3: self.http3,
                #[cfg(feature = "http3")]
                alternatives: Mutex::default(),
                pool_config: self.pool,
                decompress: self.decompress && DECODING,
                #[cfg(feature = "cookies")]
                cookies: self.cookies,
                #[cfg(feature = "cache")]
                cache: self.cache,
                pool: Mutex::new(Pool::default()),
            }),
        })
    }
}

// ---- the pool ----

type IdleEntry = (Transport, Slot, Instant);

#[derive(Default)]
struct Host {
    idle: Vec<IdleEntry>,
    open: usize,
    waiters: Vec<Waker>,
    #[cfg(feature = "http2")]
    h2: Option<(crate::h2_client::H2Connection, Option<SocketAddr>)>,
    #[cfg(feature = "http3")]
    h3: Option<(crate::h3_client::H3Connection, SocketAddr)>,
    /// HTTP/3 is tried beside the connections there are.
    #[cfg(feature = "http3")]
    moving: bool,
    /// A connection that may negotiate HTTP/2 is being set up: other requests wait for
    /// it rather than open their own.
    probing: bool,
    /// ALPN chose HTTP/1.1 here before, so requests do not wait for a probe.
    h1_only: bool,
}

#[derive(Default)]
struct Pool {
    hosts: BTreeMap<String, Host>,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map()
            .entries(
                self.hosts
                    .iter()
                    .map(|(key, host)| (key, (host.open, host.idle.len()))),
            )
            .finish()
    }
}

/// One counted connection to a host. Dropping it frees the place for another.
struct Slot {
    inner: Weak<Inner>,
    key: String,
    /// The server's address, if the connection goes to the server itself.
    remote: Option<SocketAddr>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            let mut pool = inner.lock_pool();
            if let Some(host) = pool.hosts.get_mut(&self.key) {
                host.open = host.open.saturating_sub(1);
                for waker in host.waiters.drain(..) {
                    waker.wake();
                }
            }
        }
    }
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Slot").field(&self.key).finish()
    }
}

/// Clears a host's `probing` flag and wakes the requests waiting on it, however the
/// probing connection attempt ends.
struct Probe {
    inner: Weak<Inner>,
    key: String,
}

impl Drop for Probe {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            let mut pool = inner.lock_pool();
            if let Some(host) = pool.hosts.get_mut(&self.key) {
                host.probing = false;
                for waker in host.waiters.drain(..) {
                    waker.wake();
                }
            }
        }
    }
}

// The simulator's sockets are large; it is a test backend, so they stay unboxed.
#[cfg_attr(feature = "net-simulator", allow(clippy::large_enum_variant))]
enum Acquired {
    Idle(Transport, Slot),
    /// A place for a new connection; `true` if it probes for HTTP/2 (see `Probe`).
    New(Slot, bool),
    #[cfg(feature = "http2")]
    Shared(Shared),
}

/// A connection that carries many requests at once, and the server's address.
#[cfg(feature = "http2")]
enum Shared {
    H2(crate::h2_client::H2Connection, Option<SocketAddr>),
    #[cfg(feature = "http3")]
    H3(crate::h3_client::H3Connection, SocketAddr),
}

/// Why a request on a shared connection got no response.
#[cfg(feature = "http2")]
struct Unanswered {
    error: Error,
    /// The server did not process it, or processing it again does no harm.
    may_retry: bool,
}

/// A connection for one request.
// The simulator's sockets are large; it is a test backend, so they stay unboxed.
#[cfg_attr(feature = "net-simulator", allow(clippy::large_enum_variant))]
enum Ready {
    /// With whether it was used before.
    H1(Transport, Slot, bool),
    #[cfg(feature = "http2")]
    Shared(Shared),
}

/// A new connection.
// The simulator's sockets are large; it is a test backend, so they stay unboxed.
#[cfg_attr(feature = "net-simulator", allow(clippy::large_enum_variant))]
enum Connected {
    /// With whether it speaks HTTP/2, and the server's address if there is no proxy.
    Tcp(Transport, bool, Option<SocketAddr>),
    #[cfg(feature = "http3")]
    H3(crate::h3_client::H3Connection, SocketAddr),
}

/// TLS as configured, by the protocols it offers.
#[derive(Debug)]
struct Tls {
    h1: Arc<rustls::ClientConfig>,
    h2: Arc<rustls::ClientConfig>,
    #[cfg(feature = "http3")]
    h3: Arc<rustls::ClientConfig>,
}

impl Tls {
    fn new(base: rustls::ClientConfig) -> Self {
        let mut h1 = base.clone();
        h1.alpn_protocols = vec![b"http/1.1".to_vec()];
        #[cfg(feature = "http3")]
        let mut h3 = base.clone();
        #[cfg(feature = "http3")]
        {
            h3.alpn_protocols = vec![b"h3".to_vec()];
        }
        let mut h2 = base;
        h2.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Self {
            h1: Arc::new(h1),
            h2: Arc::new(h2),
            #[cfg(feature = "http3")]
            h3: Arc::new(h3),
        }
    }
}

#[derive(Debug)]
struct Inner {
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    tcp_keepalive: Option<Keepalive>,
    redirect_limit: usize,
    https_only: bool,
    user_agent: Option<String>,
    proxies: Proxies,
    limits: Limits,
    /// None for a simulated client given no configuration, whose secure connections are
    /// carried in the clear.
    tls: Option<Tls>,
    http2: Http2Options,
    #[cfg(feature = "http3")]
    http3: bool,
    #[cfg(feature = "http3")]
    alternatives: Mutex<crate::alternatives::Alternatives>,
    pool_config: PoolConfig,
    decompress: bool,
    #[cfg(feature = "cookies")]
    cookies: Option<Arc<Mutex<switchy_http_cookie::CookieJar>>>,
    #[cfg(feature = "cache")]
    cache: Option<cache::SharedCache>,
    pool: Mutex<Pool>,
}

impl Inner {
    fn lock_pool(&self) -> MutexGuard<'_, Pool> {
        self.pool
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A server that said it speaks HTTP/3 (see [`Client::http3_servers`]).
#[cfg(feature = "http3")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Http3Server {
    /// The host, and the port if it is not the usual one, of the server's URLs.
    pub authority: String,
    /// The UDP port it speaks HTTP/3 at.
    pub port: u16,
    /// How much longer it is believed.
    pub lasts: Duration,
    /// How often connecting to it over HTTP/3 failed since that worked.
    pub failures: u32,
    /// How much longer HTTP/3 is not tried because of that.
    pub rests: Duration,
}

/// An async HTTP client. Cloning shares configuration and pooled connections.
#[derive(Debug, Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl Client {
    /// A builder with the defaults.
    #[must_use]
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// A client with the defaults.
    ///
    /// # Errors
    ///
    /// * As [`ClientBuilder::build`]
    pub fn new() -> Result<Self, Error> {
        Self::builder().build()
    }

    /// A GET request.
    #[must_use]
    pub fn get(&self, url: &str) -> RequestBuilder {
        self.request("GET", url)
    }

    /// A POST request.
    #[must_use]
    pub fn post(&self, url: &str) -> RequestBuilder {
        self.request("POST", url)
    }

    /// A request with any method.
    #[must_use]
    pub fn request(&self, method: &str, url: &str) -> RequestBuilder {
        self.request_url(method, Url::parse(url).map_err(Error::Url))
    }

    /// A request to an already parsed URL.
    #[must_use]
    pub fn request_to(&self, method: &str, url: Url) -> RequestBuilder {
        self.request_url(method, Ok(url))
    }

    fn request_url(&self, method: &str, url: Result<Url, Error>) -> RequestBuilder {
        RequestBuilder {
            client: self.clone(),
            method: method.to_owned(),
            url,
            headers: Headers::new(),
            body: Vec::new(),
            timeout: self.inner.timeout,
            addresses: None,
            error: None,
        }
    }

    /// The cookie jar, if the client keeps cookies.
    #[cfg(feature = "cookies")]
    #[must_use]
    pub fn cookie_jar(&self) -> Option<Arc<Mutex<switchy_http_cookie::CookieJar>>> {
        self.inner.cookies.clone()
    }

    /// Replace the request's `Cookie` with the jar's cookies for `url`.
    /// The client's HTTP cache, if it has one.
    #[cfg(feature = "cache")]
    #[must_use]
    pub fn http_cache(&self) -> Option<cache::SharedCache> {
        self.inner.cache.clone()
    }

    #[cfg(feature = "cookies")]
    fn add_cookies(&self, url: &Url, headers: &mut Headers) -> Result<(), Error> {
        let Some(jar) = &self.inner.cookies else {
            return Ok(());
        };
        headers.remove("cookie");
        let Ok(url) = switchy_url::Url::parse(&url.to_string()) else {
            return Ok(());
        };
        let value = jar
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .header_now(&url, switchy_http_cookie::Context::SAME_SITE_HTTP);
        if let Some(value) = value {
            headers.append("Cookie", value).map_err(Error::Protocol)?;
        }
        Ok(())
    }

    /// Store a response's `Set-Cookie` fields for `url`.
    #[cfg(feature = "cookies")]
    fn store_cookies(&self, url: &Url, headers: &Headers) {
        let Some(jar) = &self.inner.cookies else {
            return;
        };
        let Ok(url) = switchy_url::Url::parse(&url.to_string()) else {
            return;
        };
        let mut jar = jar
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for value in headers.get_all("set-cookie") {
            if let Ok(value) = std::str::from_utf8(value) {
                let _ = jar.set_now(&url, value, switchy_http_cookie::Context::SAME_SITE_HTTP);
            }
        }
    }

    /// How many connections to `origin` (such as `http://127.0.0.1:8080`, scheme and
    /// authority as the URL spells them) are open: in use, idle, or HTTP/2.
    #[must_use]
    pub fn open_connections(&self, origin: &str) -> usize {
        self.inner
            .lock_pool()
            .hosts
            .iter()
            .filter(|(key, _)| key.split('|').next() == Some(origin))
            .map(|(_, host)| host.open)
            .sum()
    }
}

/// Decides which addresses a request may connect to.
#[derive(Clone)]
struct AddressRule(Arc<dyn Fn(IpAddr) -> bool + Send + Sync>);

impl std::fmt::Debug for AddressRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AddressRule")
    }
}

/// Whether `rule` lets a request use a connection to `remote`.
fn may_use(rule: Option<&AddressRule>, remote: Option<SocketAddr>) -> bool {
    rule.is_none_or(|rule| remote.is_some_and(|remote| (rule.0)(remote.ip())))
}

/// A request being configured.
#[derive(Debug)]
pub struct RequestBuilder {
    client: Client,
    method: String,
    url: Result<Url, Error>,
    headers: Headers,
    body: Vec<u8>,
    timeout: Option<Duration>,
    addresses: Option<AddressRule>,
    error: Option<Error>,
}

impl RequestBuilder {
    /// Add a header field. An invalid name or value fails the request when sent.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        if let Err(error) = self.headers.append(name, value) {
            self.error.get_or_insert(Error::Protocol(error));
        }
        self
    }

    /// Add `Authorization: Bearer <token>`.
    #[must_use]
    pub fn bearer_auth(self, token: &str) -> Self {
        self.header("Authorization", &format!("Bearer {token}"))
    }

    /// Set the body.
    #[must_use]
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// Set a JSON body and `Content-Type: application/json`.
    #[cfg(feature = "json")]
    #[must_use]
    pub fn json<T: serde::Serialize + ?Sized>(mut self, value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(body) => {
                self.body = body;
                if !self.headers.contains("content-type") {
                    self = self.header("Content-Type", "application/json");
                }
            }
            Err(error) => {
                self.error.get_or_insert(Error::Io(io::Error::other(error)));
            }
        }
        self
    }

    /// Set a URL-encoded form body (a struct, a map, or a list of `(name,
    /// value)` pairs) and `Content-Type: application/x-www-form-urlencoded`.
    #[cfg(feature = "json")]
    #[must_use]
    pub fn form<T: serde::Serialize + ?Sized>(mut self, form: &T) -> Self {
        match serde_urlencoded::to_string(form) {
            Ok(body) => {
                self.body = body.into_bytes();
                if !self.headers.contains("content-type") {
                    self = self.header("Content-Type", "application/x-www-form-urlencoded");
                }
            }
            Err(error) => {
                self.error.get_or_insert(Error::Io(io::Error::other(error)));
            }
        }
        self
    }

    /// Override the client's deadline for this request.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Connect only to addresses that are `allowed`, on every redirect, too. The rule is asked
    /// about the addresses that the host resolves to, before anything is sent to them, and
    /// about connections that were kept. If none is allowed, the request fails with
    /// [`Error::Address`].
    ///
    /// A proxy resolves hosts itself, so the rule is not asked for requests that go through one,
    /// nor for responses from the client's cache.
    #[must_use]
    pub fn connect_to(mut self, allowed: impl Fn(IpAddr) -> bool + Send + Sync + 'static) -> Self {
        self.addresses = Some(AddressRule(Arc::new(allowed)));
        self
    }

    /// Send the request and read the response head, following redirects.
    ///
    /// # Errors
    ///
    /// * Any [`Error`]
    pub async fn send(self) -> Result<Response, Error> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if !switchy_http_wire::is_token(self.method.as_bytes()) {
            return Err(Error::Protocol(switchy_http_wire::Error::InvalidMethod));
        }
        let inner = &self.client.inner;
        let deadline = self.timeout.map(|timeout| Instant::now() + timeout);
        let mut url = self.url?;
        if inner.https_only && url.scheme() != Scheme::Https {
            return Err(Error::Refused("https_only"));
        }
        if !matches!(url.scheme(), Scheme::Http | Scheme::Https) {
            return Err(Error::Url(switchy_http_wire::Error::UnsupportedScheme));
        }
        let addresses = self.addresses.as_ref();
        let mut method = self.method;
        let mut headers = self.headers;
        let mut body = Some(self.body);
        let decode =
            inner.decompress && !headers.contains("accept-encoding") && !headers.contains("range");
        #[cfg(any(
            feature = "gzip",
            feature = "deflate",
            feature = "brotli",
            feature = "zstd"
        ))]
        if decode {
            headers
                .append("Accept-Encoding", crate::decoding::accept_encoding())
                .map_err(Error::Protocol)?;
        }
        #[cfg(feature = "cookies")]
        let own_cookie = headers.contains("cookie");
        let mut followed = 0;
        loop {
            #[cfg(feature = "cookies")]
            if !own_cookie {
                self.client.add_cookies(&url, &mut headers)?;
            }
            #[cfg(feature = "cache")]
            let response = self
                .client
                .fetch(
                    &method,
                    &url,
                    &headers,
                    body.as_deref(),
                    deadline,
                    addresses,
                )
                .await?;
            #[cfg(not(feature = "cache"))]
            let response = within(
                deadline,
                self.client.exchange(
                    &method,
                    &url,
                    &headers,
                    body.as_deref(),
                    deadline,
                    addresses,
                ),
            )
            .await??;
            #[cfg(feature = "cookies")]
            self.client.store_cookies(&url, &response.head.headers);
            let location = response.head.headers.get("location").map(str::to_owned);
            let hop = match redirect::next_hop(
                &url,
                &method,
                response.head.status,
                location.as_deref(),
                followed,
                inner.redirect_limit,
                inner.https_only,
            ) {
                Ok(Some(hop)) => hop,
                Ok(None) => return Ok(response.decoded(decode)),
                Err(redirect::Refusal::TooManyRedirects) if inner.redirect_limit == 0 => {
                    return Ok(response.decoded(decode));
                }
                Err(refusal) => return Err(Error::Redirect(refusal)),
            };
            response.discard().await;
            redirect::prepare_headers(&mut headers, &hop);
            if !hop.keep_body {
                body = None;
            }
            followed += 1;
            method = hop.method;
            url = hop.url;
        }
    }
}

/// Run `future` before `deadline` (if any).
async fn within<T>(deadline: Option<Instant>, future: impl Future<Output = T>) -> Result<T, Error> {
    match deadline {
        Some(deadline) => crate::net::rt::time::timeout_at(deadline, future)
            .await
            .map_err(|_| Error::Timeout),
        None => Ok(future.await),
    }
}

/// The name in the pool of the connections to the server of `url`, through `proxy`.
fn host_key(url: &Url, proxy: Option<&Url>) -> String {
    format!(
        "{}://{}|{}",
        url.scheme().as_str(),
        url.authority(),
        proxy.map_or_default(Url::authority)
    )
}

/// Whether a request may be retried on a fresh connection after a reused one failed
/// before any response.
fn idempotent(method: &str) -> bool {
    matches!(
        method,
        "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE" | "TRACE"
    )
}

/// One request, ready for either protocol.
struct Exchange<'a> {
    method: &'a str,
    url: &'a Url,
    headers: &'a Headers,
    body: &'a [u8],
    #[cfg(feature = "http2")]
    deadline: Option<Instant>,
}

impl Client {
    async fn exchange(
        &self,
        method: &str,
        url: &Url,
        headers: &Headers,
        body: Option<&[u8]>,
        deadline: Option<Instant>,
        addresses: Option<&AddressRule>,
    ) -> Result<Response, Error> {
        let proxy = self.inner.proxies.for_url(url).cloned();
        let request = Exchange {
            method,
            url,
            headers,
            body: body.unwrap_or_default(),
            #[cfg(feature = "http2")]
            deadline,
        };
        // (Which address a proxy connects to is not known here.)
        let addresses = addresses.filter(|_| proxy.is_none());
        let response = (self.exchange_with(&request, proxy.as_ref(), deadline, addresses)).await?;
        #[cfg(feature = "http3")]
        if proxy.is_none() {
            self.learn_alternatives(url, &response);
        }
        Ok(response)
    }

    async fn exchange_with(
        &self,
        request: &Exchange<'_>,
        proxy: Option<&Url>,
        deadline: Option<Instant>,
        addresses: Option<&AddressRule>,
    ) -> Result<Response, Error> {
        let Exchange { method, url, .. } = *request;
        let forward = proxy.is_some() && url.scheme() == Scheme::Http;
        let key = host_key(url, proxy);
        let h2_possible = self.h2_possible(url, proxy);

        #[cfg(feature = "http2")]
        let mut retries = 0;
        loop {
            #[cfg(feature = "http3")]
            let h3_port = self.h3_port(&key, url, proxy);
            #[cfg(not(feature = "http3"))]
            let h3_port = None;
            let acquired = (self.acquire(&key, h2_possible, h3_port.is_some(), addresses)).await;
            #[cfg(feature = "http3")]
            if let Some(port) = h3_port
                && matches!(
                    acquired,
                    Acquired::Idle(..) | Acquired::Shared(Shared::H2(..))
                )
            {
                self.move_to_h3(&key, url, port, addresses);
            }
            let ready = match acquired {
                #[cfg(feature = "http2")]
                Acquired::Shared(shared) => Ready::Shared(shared),
                Acquired::Idle(transport, slot) => Ready::H1(transport, slot, true),
                Acquired::New(slot, probing) => {
                    self.begin(&key, url, proxy, h3_port, addresses, slot, probing)
                        .await?
                }
            };
            let (transport, slot, reused) = match ready {
                Ready::H1(transport, slot, reused) => (transport, slot, reused),
                #[cfg(feature = "http2")]
                Ready::Shared(shared) => match self.shared_exchange(&shared, request).await {
                    Err(Unanswered {
                        may_retry: true, ..
                    }) if retries < 2 => {
                        retries += 1;
                        continue;
                    }
                    result => return result.map_err(|unanswered| unanswered.error),
                },
            };
            let bytes = self.h1_request(request, proxy, forward)?;
            match self
                .round_trip(transport, slot, &bytes, method, &key, deadline)
                .await
            {
                Err(Error::Io(_) | Error::Protocol(switchy_http_wire::Error::IncompleteBody))
                    if reused && idempotent(method) => {}
                result => return result,
            }
        }
    }

    /// HTTP/2 is possible over TLS (ALPN) or with prior knowledge, never through a forwarding
    /// proxy.
    fn h2_possible(&self, url: &Url, proxy: Option<&Url>) -> bool {
        let http2 = &self.inner.http2;
        let is_secure = url.scheme().is_secure();
        !(proxy.is_some() && url.scheme() == Scheme::Http)
            && (http2.alpn && is_secure || http2.prior_knowledge && !is_secure)
    }

    /// Make the connection there is a place for (`slot`) in the pool of `key`.
    #[allow(clippy::too_many_arguments)]
    async fn begin(
        &self,
        key: &str,
        url: &Url,
        proxy: Option<&Url>,
        h3_port: Option<u16>,
        addresses: Option<&AddressRule>,
        slot: Slot,
        probing: bool,
    ) -> Result<Ready, Error> {
        let probe = probing.then(|| Probe {
            inner: Arc::downgrade(&self.inner),
            key: key.to_owned(),
        });
        let offer_h2 = self.h2_possible(url, proxy);
        let connected = self
            .connect_any(url, proxy, offer_h2, h3_port, addresses)
            .await?;
        let ready = self.share(key, connected, slot, probing);
        drop(probe);
        Ok(ready)
    }

    /// Connect to the server of `url` ahead of the requests to it, which then need not wait for
    /// that. Nothing happens if there is a connection already, or one is being made. `allowed`
    /// is as for [`RequestBuilder::connect_to`].
    ///
    /// # Errors
    ///
    /// * [`Error::Url`] if `url` is not one
    /// * If connecting fails, which says nothing to later requests: they try again
    pub async fn preconnect(
        &self,
        url: &str,
        allowed: impl Fn(IpAddr) -> bool + Send + Sync + 'static,
    ) -> Result<(), Error> {
        let url = Url::parse(url).map_err(Error::Url)?;
        let proxy = self.inner.proxies.for_url(&url).cloned();
        let proxy = proxy.as_ref();
        let addresses = proxy.is_none().then(|| AddressRule(Arc::new(allowed)));
        let key = host_key(&url, proxy);
        let is_there = |host: &Host| host.open > 0;
        if self.inner.lock_pool().hosts.get(&key).is_some_and(is_there) {
            return Ok(());
        }
        #[cfg(feature = "http3")]
        let h3_port = self.h3_port(&key, &url, proxy);
        #[cfg(not(feature = "http3"))]
        let h3_port = None;
        let addresses = addresses.as_ref();
        let h2_possible = self.h2_possible(&url, proxy);
        let acquired = (self.acquire(&key, h2_possible, h3_port.is_some(), addresses)).await;
        let ready = match acquired {
            #[cfg(feature = "http2")]
            Acquired::Shared(_) => return Ok(()),
            Acquired::Idle(transport, slot) => Ready::H1(transport, slot, true),
            Acquired::New(slot, probing) => {
                let connecting = self.begin(&key, &url, proxy, h3_port, addresses, slot, probing);
                connecting.await?
            }
        };
        match ready {
            Ready::H1(transport, slot, _) => self.put_idle(&key, transport, slot),
            #[cfg(feature = "http2")]
            Ready::Shared(_) => {}
        }
        Ok(())
    }

    /// Share a new connection to `key` if it can carry many requests. If it was `probing` and
    /// cannot, others do not wait to find out again.
    fn share(&self, key: &str, connected: Connected, mut slot: Slot, probing: bool) -> Ready {
        let inner = &self.inner;
        let (transport, h2, remote) = match connected {
            Connected::Tcp(transport, h2, remote) => (transport, h2, remote),
            #[cfg(feature = "http3")]
            Connected::H3(connection, remote) => {
                connection.start(slot, inner.pool_config.idle_timeout);
                if let Some(host) = inner.lock_pool().hosts.get_mut(key) {
                    host.h3 = Some((connection.clone(), remote));
                }
                return Ready::Shared(Shared::H3(connection, remote));
            }
        };
        slot.remote = remote;
        #[cfg(feature = "http2")]
        if h2 {
            let connection = crate::h2_client::H2Connection::start(
                transport,
                slot,
                inner.pool_config.idle_timeout,
            );
            if let Some(host) = inner.lock_pool().hosts.get_mut(key) {
                host.h2 = Some((connection.clone(), remote));
            }
            return Ready::Shared(Shared::H2(connection, remote));
        }
        #[cfg(not(feature = "http2"))]
        let _ = h2;
        if probing && let Some(host) = inner.lock_pool().hosts.get_mut(key) {
            host.h1_only = true;
        }
        Ready::H1(transport, slot, false)
    }

    #[cfg(feature = "http2")]
    async fn shared_exchange(
        &self,
        shared: &Shared,
        request: &Exchange<'_>,
    ) -> Result<Response, Unanswered> {
        match shared {
            Shared::H2(connection, remote) => self
                .h2_exchange(connection, *remote, request)
                .await
                .map_err(|error| Unanswered {
                    may_retry: error.is_none(),
                    error: error.unwrap_or_else(|| {
                        Error::Http2("request refused by the server".to_owned())
                    }),
                }),
            #[cfg(feature = "http3")]
            Shared::H3(connection, remote) => self.h3_exchange(connection, *remote, request).await,
        }
    }

    /// Connect over HTTP/3 if there is a port for it, or as else. Whichever is there first is
    /// used, but HTTP/3 has a head start.
    async fn connect_any(
        &self,
        url: &Url,
        proxy: Option<&Url>,
        offer_h2: bool,
        h3_port: Option<u16>,
        addresses: Option<&AddressRule>,
    ) -> Result<Connected, Error> {
        #[cfg(feature = "http3")]
        if let Some(port) = h3_port {
            return self.race(url, port, offer_h2, addresses).await;
        }
        #[cfg(not(feature = "http3"))]
        let _ = h3_port;
        let (transport, h2, remote) = self.connect(url, proxy, offer_h2, addresses).await?;
        Ok(Connected::Tcp(transport, h2, remote))
    }

    fn h1_request(
        &self,
        request: &Exchange<'_>,
        proxy: Option<&Url>,
        forward: bool,
    ) -> Result<Vec<u8>, Error> {
        let inner = &self.inner;
        let Exchange {
            method,
            url,
            headers,
            body,
            ..
        } = *request;
        let target = if forward {
            let mut absolute = url.clone();
            absolute.clear_fragment();
            absolute.to_string()
        } else {
            url.request_target()
        };
        let mut head = Request::new(method, &target).map_err(Error::Protocol)?;
        let fields = &mut head.headers;
        fields
            .append("Host", url.authority())
            .map_err(Error::Protocol)?;
        if let Some(agent) = &inner.user_agent
            && !headers.contains("user-agent")
        {
            fields
                .append("User-Agent", agent)
                .map_err(Error::Protocol)?;
        }
        if !headers.contains("accept") {
            fields.append("Accept", "*/*").map_err(Error::Protocol)?;
        }
        if forward && let Some(authorization) = proxy.and_then(proxy_authorization) {
            fields
                .append("Proxy-Authorization", authorization)
                .map_err(Error::Protocol)?;
        }
        for (name, value) in headers.iter() {
            if !name.eq_ignore_ascii_case("host")
                && !name.eq_ignore_ascii_case("content-length")
                && !name.eq_ignore_ascii_case("transfer-encoding")
            {
                fields.append(name, value).map_err(Error::Protocol)?;
            }
        }
        if !body.is_empty() || matches!(method, "POST" | "PUT" | "PATCH") {
            fields
                .append("Content-Length", body.len().to_string())
                .map_err(Error::Protocol)?;
        }
        let mut bytes = Vec::new();
        head.encode(&mut bytes);
        bytes.extend_from_slice(body);
        Ok(bytes)
    }

    /// The fields of a request over HTTP/2 or HTTP/3.
    #[cfg(feature = "http2")]
    fn request_fields(
        &self,
        request: &Exchange<'_>,
    ) -> Result<Vec<switchy_http_wire::h2::Field>, Error> {
        let Exchange {
            method,
            url,
            headers,
            body,
            ..
        } = *request;
        let mut extra = headers.clone();
        if let Some(agent) = &self.inner.user_agent
            && !extra.contains("user-agent")
        {
            extra.append("User-Agent", agent).map_err(Error::Protocol)?;
        }
        if !extra.contains("accept") {
            extra.append("Accept", "*/*").map_err(Error::Protocol)?;
        }
        extra.remove("content-length");
        if !body.is_empty() || matches!(method, "POST" | "PUT" | "PATCH") {
            extra
                .append("content-length", body.len().to_string())
                .map_err(Error::Protocol)?;
        }
        Ok(switchy_http_wire::h2::request_fields(
            method,
            url.scheme().as_str(),
            &url.authority(),
            &url.request_target(),
            &extra,
        ))
    }

    /// Send a request on an HTTP/2 connection. `Err(None)` means the request was not
    /// processed (the connection was full or the server refused the stream) and may be
    /// retried.
    #[cfg(feature = "http2")]
    async fn h2_exchange(
        &self,
        connection: &crate::h2_client::H2Connection,
        remote: Option<SocketAddr>,
        request: &Exchange<'_>,
    ) -> Result<Response, Option<Error>> {
        use crate::h2_client::OpenError;

        let Exchange {
            method,
            body,
            deadline,
            ..
        } = *request;
        let fields = self.request_fields(request).map_err(Some)?;
        let stream = match connection.send(&fields, body) {
            Ok(stream) => stream,
            Err(OpenError::Unavailable) => return Err(None),
            Err(OpenError::Failed(error)) => return Err(Some(error)),
        };
        let mut guard = H2Stream {
            connection: connection.clone(),
            stream,
            done: false,
        };
        let (status, headers) = connection.head(stream).await?;
        let mut head = Head::new(status);
        head.headers = headers;
        let empty = method == "HEAD" || status == 204 || status == 304;
        if empty {
            guard.done = true;
            connection.cancel(stream);
        }
        Ok(Response {
            head,
            body: Body::H2 {
                stream: guard,
                empty,
            },
            deadline,
            remote,
            client: self.clone(),
            #[cfg(any(
                feature = "gzip",
                feature = "deflate",
                feature = "brotli",
                feature = "zstd"
            ))]
            decoding: None,
            #[cfg(feature = "cache")]
            cache_fill: None,
        })
    }

    /// An idle HTTP/1.1 connection, a usable HTTP/2 connection, or a place for a new
    /// connection, waiting while the host is at its connection limit. Connections to
    /// addresses that the request may not use are passed over.
    async fn acquire(
        &self,
        key: &str,
        h2_possible: bool,
        h3_possible: bool,
        addresses: Option<&AddressRule>,
    ) -> Acquired {
        let inner = &self.inner;
        #[cfg(not(feature = "http2"))]
        let _ = h2_possible;
        poll_fn(|cx| {
            // Expired idle connections are dropped outside the lock: their slots lock
            // the pool to give their place back.
            let expired: Vec<IdleEntry> =
                inner.pool_config.idle_timeout.map_or_default(|timeout| {
                    let now = Instant::now();
                    let mut pool = inner.lock_pool();
                    let host = pool.hosts.entry(key.to_owned()).or_default();
                    let (old, fresh) = std::mem::take(&mut host.idle)
                        .into_iter()
                        .partition(|entry: &IdleEntry| now.duration_since(entry.2) >= timeout);
                    host.idle = fresh;
                    drop(pool);
                    old
                });
            drop(expired);
            let mut pool = inner.lock_pool();
            let host = pool.hosts.entry(key.to_owned()).or_default();
            #[cfg(feature = "http3")]
            if let Some((connection, remote)) = &host.h3 {
                if !connection.is_usable() {
                    host.h3 = None;
                } else if may_use(addresses, Some(*remote)) {
                    return Poll::Ready(Acquired::Shared(Shared::H3(connection.clone(), *remote)));
                }
            }
            #[cfg(feature = "http2")]
            if h2_possible && let Some((connection, remote)) = &host.h2 {
                if !connection.is_usable() {
                    host.h2 = None;
                } else if may_use(addresses, *remote) {
                    return Poll::Ready(Acquired::Shared(Shared::H2(connection.clone(), *remote)));
                }
            }
            let usable = (host.idle.iter()).rposition(|entry| may_use(addresses, entry.1.remote));
            if let Some(at) = usable {
                let (transport, slot, _) = host.idle.remove(at);
                return Poll::Ready(Acquired::Idle(transport, slot));
            }
            let probe = h3_possible || h2_possible && !host.h1_only;
            if probe && host.probing {
                // Wait for the probe: it may become an HTTP/2 connection for everyone.
                host.waiters.push(cx.waker().clone());
                return Poll::Pending;
            }
            if host.open < inner.pool_config.max_connections_per_host.max(1) {
                host.open += 1;
                host.probing |= probe;
                return Poll::Ready(Acquired::New(
                    Slot {
                        inner: Arc::downgrade(inner),
                        key: key.to_owned(),
                        remote: None,
                    },
                    probe,
                ));
            }
            if host.idle.is_empty() {
                host.waiters.push(cx.waker().clone());
                drop(pool);
            } else {
                // Those left may not be used here, so one makes place for another.
                let evicted = host.idle.remove(0);
                drop(pool);
                drop(evicted);
                cx.waker().wake_by_ref();
            }
            Poll::Pending
        })
        .await
    }

    fn put_idle(&self, key: &str, transport: Transport, slot: Slot) {
        let mut pool = self.inner.lock_pool();
        let host = pool.hosts.entry(key.to_owned()).or_default();
        let max = self.inner.pool_config.max_idle_per_host;
        if max == 0 {
            drop(pool);
            drop((transport, slot));
            return;
        }
        let evicted = (host.idle.len() >= max).then(|| host.idle.remove(0));
        host.idle.push((transport, slot, Instant::now()));
        // A waiting request may take the idle connection now.
        for waker in host.waiters.drain(..) {
            waker.wake();
        }
        drop(pool);
        drop(evicted);
    }

    /// Connect, tunnelling through `proxy` and negotiating TLS as needed. Returns
    /// whether ALPN (or prior knowledge, for cleartext) selected HTTP/2, and the server's
    /// address if there is no proxy.
    async fn connect(
        &self,
        url: &Url,
        proxy: Option<&Url>,
        offer_h2: bool,
        addresses: Option<&AddressRule>,
    ) -> Result<(Transport, bool, Option<SocketAddr>), Error> {
        let inner = &self.inner;
        let connect_deadline = inner.connect_timeout.map(|t| Instant::now() + t);
        within(connect_deadline, async {
            let (host, port) = proxy.map_or_else(
                || (url.host_str(), url.port_or_default()),
                |proxy| (proxy.host_str(), proxy.port_or_default()),
            );
            let tcp = match addresses {
                None => crate::net::connect(&host, port)
                    .await
                    .map_err(Error::Connect)?,
                Some(rule) => crate::net::connect_to(&host, port, |address| (rule.0)(address))
                    .await
                    .map_err(|error| match error {
                        ConnectError::Address(address) => Error::Address(address),
                        ConnectError::Io(error) => Error::Connect(error),
                    })?,
            };
            let remote = (proxy.is_none())
                .then(|| crate::net::peer_addr(&tcp).ok())
                .flatten();
            if let Some(keepalive) = inner.tcp_keepalive {
                // (Only an aid: the connection works without it.)
                let _ = crate::net::set_keepalive(&tcp, keepalive);
            }
            let mut tcp = Transport::Plain(tcp);
            if let Some(proxy) = proxy
                && (url.scheme().is_secure() || url.scheme() == Scheme::Ws)
            {
                tunnel(&mut tcp, url, proxy, inner.limits).await?;
            }
            if !url.scheme().is_secure() {
                return Ok((tcp, offer_h2, remote));
            }
            let Some(tls) = &inner.tls else {
                return Ok((tcp, false, remote));
            };
            let Transport::Plain(tcp) = tcp else {
                unreachable!("TLS is only layered on a plain connection")
            };
            let name = rustls::pki_types::ServerName::try_from(url.host_str())
                .map_err(|_| Error::Url(switchy_http_wire::Error::InvalidHost))?;
            let config = if offer_h2 {
                Arc::clone(&tls.h2)
            } else {
                Arc::clone(&tls.h1)
            };
            let tls = switchy_rustls::connect(config, name, tcp)
                .await
                .map_err(Error::io)?;
            let h2 = tls.get_ref().1.alpn_protocol() == Some(b"h2");
            Ok((Transport::Tls(Box::new(tls)), h2, remote))
        })
        .await?
    }

    async fn round_trip(
        &self,
        mut transport: Transport,
        slot: Slot,
        request: &[u8],
        method: &str,
        key: &str,
        deadline: Option<Instant>,
    ) -> Result<Response, Error> {
        transport.write_all(request).await.map_err(Error::io)?;
        transport.flush().await.map_err(Error::io)?;
        let limits = self.inner.limits;
        let mut buffer = Vec::new();
        let mut reader = HeadReader::new(limits);
        loop {
            match reader.response(&buffer).map_err(Error::Protocol)? {
                Parsed::Complete(head, used) => {
                    buffer.drain(..used);
                    if (100..200).contains(&head.status) && head.status != 101 {
                        continue;
                    }
                    let kind =
                        switchy_http_wire::response_body(method, &head).map_err(Error::Protocol)?;
                    let reusable = switchy_http_wire::keep_alive(head.version, &head.headers)
                        && kind != BodyKind::CloseDelimited
                        && head.status != 101;
                    let decoder = BodyDecoder::new(kind, limits, None).map_err(Error::Protocol)?;
                    let remote = slot.remote;
                    let mut response = Response {
                        head,
                        body: Body::H1 {
                            decoder,
                            pending: buffer,
                            transport: Some(Box::new((transport, slot))),
                            reusable,
                            key: key.to_owned(),
                        },
                        deadline,
                        remote,
                        client: self.clone(),
                        #[cfg(any(
                            feature = "gzip",
                            feature = "deflate",
                            feature = "brotli",
                            feature = "zstd"
                        ))]
                        decoding: None,
                        #[cfg(feature = "cache")]
                        cache_fill: None,
                    };
                    response.release_if_done();
                    return Ok(response);
                }
                Parsed::Partial => {
                    let mut chunk = vec![0; READ_CHUNK];
                    let read = transport.read(&mut chunk).await.map_err(Error::io)?;
                    if read == 0 {
                        return Err(Error::Protocol(switchy_http_wire::Error::IncompleteBody));
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
            }
        }
    }
}

/// Why a WebSocket could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum WsConnectError {
    /// Connecting or the HTTP exchange failed.
    #[error(transparent)]
    Http(#[from] Error),
    /// The server answered the upgrade with this status instead of 101.
    #[error("websocket upgrade rejected with status {0}")]
    Rejected(u16),
    /// As [`Self::Rejected`], with the head of the answer: what [`WebSocketBuilder::open`] gives.
    #[error("websocket upgrade rejected with status {}", .0.status)]
    Refused(Box<Head>),
    /// The server's 101 answer was invalid.
    #[error(transparent)]
    Handshake(switchy_http_wire::ws::HandshakeError),
}

impl Client {
    /// Open a WebSocket to a `ws`/`wss` URL, offering `protocols`, with extra request
    /// `headers` (such as `Authorization`). Proxies are not used, and the client's
    /// deadline does not apply to the open connection; bound the handshake with a timeout
    /// if needed. Frames over `max_frame` and messages over `max_message` bytes are refused.
    ///
    /// # Errors
    ///
    /// * [`WsConnectError::Rejected`] for any status but 101
    /// * [`WsConnectError::Handshake`] for a malformed 101 answer
    /// * [`WsConnectError::Http`] for connection, TLS or protocol failures
    pub async fn websocket(
        &self,
        url: &Url,
        protocols: &[&str],
        headers: &Headers,
        max_frame: usize,
        max_message: usize,
    ) -> Result<(crate::ws::WebSocket<Transport>, Head), WsConnectError> {
        let mut builder = self.websocket_builder(url).limits(max_frame, max_message);
        builder.protocols = protocols.iter().map(ToString::to_string).collect();
        builder.headers = headers.clone();
        builder.no_proxy = true;
        builder.timeout = None;
        match builder.open().await {
            Ok(opened) => Ok((opened.socket, opened.head)),
            Err(WsConnectError::Refused(head)) => Err(WsConnectError::Rejected(head.status)),
            Err(error) => Err(error),
        }
    }

    /// Prepare a WebSocket to a `ws`/`wss` URL.
    #[must_use]
    pub fn websocket_builder(&self, url: &Url) -> WebSocketBuilder {
        WebSocketBuilder {
            client: self.clone(),
            url: url.clone(),
            protocols: Vec::new(),
            headers: Headers::new(),
            max_frame: DEFAULT_WS_LIMIT,
            max_message: DEFAULT_WS_LIMIT,
            timeout: self.inner.timeout,
            addresses: None,
            no_proxy: false,
        }
    }
}

/// How long a WebSocket's frames and messages may be unless [`WebSocketBuilder::limits`] says
/// something else.
const DEFAULT_WS_LIMIT: usize = 16 * 1024 * 1024;

/// A WebSocket being prepared. Its connection goes through the client's proxy, if there is one
/// for the URL, and is never one of the pool.
#[derive(Debug)]
pub struct WebSocketBuilder {
    client: Client,
    url: Url,
    protocols: Vec<String>,
    headers: Headers,
    max_frame: usize,
    max_message: usize,
    timeout: Option<Duration>,
    addresses: Option<AddressRule>,
    no_proxy: bool,
}

/// An open WebSocket.
#[derive(Debug)]
pub struct Opened {
    /// The connection.
    pub socket: crate::ws::WebSocket<Transport>,
    /// The server's answer.
    pub head: Head,
    /// The server's address, if there is no proxy.
    pub remote: Option<SocketAddr>,
}

impl WebSocketBuilder {
    /// Offer a subprotocol, after those offered before.
    #[must_use]
    pub fn protocol(mut self, protocol: impl Into<String>) -> Self {
        self.protocols.push(protocol.into());
        self
    }

    /// Send these fields with the handshake (those of the handshake itself are left out).
    #[must_use]
    pub fn headers(mut self, headers: Headers) -> Self {
        self.headers = headers;
        self
    }

    /// Refuse frames and messages over these sizes (16 MiB by default) with close code 1009.
    #[must_use]
    pub const fn limits(mut self, max_frame: usize, max_message: usize) -> Self {
        self.max_frame = max_frame;
        self.max_message = max_message;
        self
    }

    /// How long opening may take: connecting, a proxy's tunnel, TLS and the handshake (the
    /// client's deadline by default). It does not hold for the open connection.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Connect only to addresses that are `allowed`, as [`RequestBuilder::connect_to`].
    #[must_use]
    pub fn connect_to(mut self, allowed: impl Fn(IpAddr) -> bool + Send + Sync + 'static) -> Self {
        self.addresses = Some(AddressRule(Arc::new(allowed)));
        self
    }

    /// Open the connection.
    ///
    /// # Errors
    ///
    /// * [`WsConnectError::Refused`] for any status but 101
    /// * [`WsConnectError::Handshake`] for a malformed 101 answer
    /// * [`WsConnectError::Http`] for connection, TLS or protocol failures, an address that is
    ///   not allowed, and when the deadline passed
    pub async fn open(self) -> Result<Opened, WsConnectError> {
        let deadline = self.timeout.map(|timeout| Instant::now() + timeout);
        // (Large, and gone once the connection is open.)
        within(deadline, Box::pin(self.handshake())).await?
    }

    async fn handshake(self) -> Result<Opened, WsConnectError> {
        use switchy_http_wire::ws;
        let Self { client, url, .. } = &self;
        let inner = &client.inner;
        if !matches!(url.scheme(), Scheme::Ws | Scheme::Wss) {
            return Err(Error::Url(switchy_http_wire::Error::UnsupportedScheme).into());
        }
        if inner.https_only && url.scheme() != Scheme::Wss {
            return Err(Error::Refused("https_only").into());
        }
        let proxy = (inner.proxies.for_url(url)).filter(|_| !self.no_proxy);
        // (Which address a proxy connects to is not known here.)
        let addresses = self.addresses.as_ref().filter(|_| proxy.is_none());
        let (mut transport, _, remote) = client.connect(url, proxy, false, addresses).await?;
        let key = ws::client_key(crate::ws::nonce());
        let mut extra = self.headers.clone();
        if let Some(agent) = &inner.user_agent
            && !extra.contains("user-agent")
        {
            extra.append("User-Agent", agent).map_err(Error::Protocol)?;
        }
        let protocols: Vec<&str> = self.protocols.iter().map(String::as_str).collect();
        let request =
            ws::client_request(url, &key, &protocols, &extra).map_err(WsConnectError::Handshake)?;
        let mut bytes = Vec::new();
        request.encode(&mut bytes);
        transport.write_all(&bytes).await.map_err(Error::io)?;
        transport.flush().await.map_err(Error::io)?;
        let mut buffer = Vec::new();
        let mut reader = HeadReader::new(inner.limits);
        let mut chunk = vec![0; READ_CHUNK];
        let head = loop {
            if let Parsed::Complete(head, used) =
                reader.response(&buffer).map_err(Error::Protocol)?
            {
                buffer.drain(..used);
                break head;
            }
            let read = transport.read(&mut chunk).await.map_err(Error::io)?;
            if read == 0 {
                return Err(Error::Protocol(switchy_http_wire::Error::IncompleteBody).into());
            }
            buffer.extend_from_slice(&chunk[..read]);
        };
        if head.status != 101 {
            return Err(WsConnectError::Refused(Box::new(head)));
        }
        let protocol = ws::check_client_response(&head, &key, &protocols)
            .map_err(WsConnectError::Handshake)?;
        let socket = crate::ws::WebSocket::new(
            transport,
            ws::Role::Client,
            buffer,
            protocol,
            self.max_frame,
            self.max_message,
        );
        Ok(Opened {
            socket,
            head,
            remote,
        })
    }
}

async fn tunnel(
    transport: &mut Transport,
    url: &Url,
    proxy: &Url,
    limits: Limits,
) -> Result<(), Error> {
    let authority = format!("{}:{}", url.host(), url.port_or_default());
    let mut head = Request::new("CONNECT", &authority).map_err(Error::Protocol)?;
    head.headers
        .append("Host", &authority)
        .map_err(Error::Protocol)?;
    if let Some(authorization) = proxy_authorization(proxy) {
        head.headers
            .append("Proxy-Authorization", authorization)
            .map_err(Error::Protocol)?;
    }
    let mut bytes = Vec::new();
    head.encode(&mut bytes);
    transport.write_all(&bytes).await.map_err(Error::io)?;
    let mut buffer = Vec::new();
    let mut reader = HeadReader::new(limits);
    loop {
        let mut byte = [0; 1];
        if transport.read(&mut byte).await.map_err(Error::io)? == 0 {
            return Err(Error::Connect(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "proxy closed the tunnel",
            )));
        }
        buffer.push(byte[0]);
        if let Parsed::Complete(response, _) = reader.response(&buffer).map_err(Error::Protocol)? {
            if !(200..300).contains(&response.status) {
                return Err(Error::Connect(io::Error::other(format!(
                    "proxy refused the tunnel with status {}",
                    response.status
                ))));
            }
            return Ok(());
        }
    }
}

/// A connection, plain or TLS. It is a byte stream, so it can carry an upgraded protocol
/// (see [`Response::upgrade`]).
// The simulator's sockets are large; it is a test backend, so they stay unboxed.
#[cfg_attr(feature = "net-simulator", allow(clippy::large_enum_variant))]
pub enum Transport {
    /// Plain TCP.
    Plain(Tcp),
    /// TLS over TCP.
    Tls(Box<ClientTlsStream<Tcp>>),
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Plain(_) => "Transport::Plain",
            Self::Tls(_) => "Transport::Tls",
        })
    }
}

impl AsyncRead for Transport {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_read(cx, buf),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Transport {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_write(cx, buf),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_flush(cx),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_shutdown(cx),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_shutdown(cx),
        }
    }
}

/// An HTTP/2 stream a response reads; dropping it early cancels the stream.
#[cfg(feature = "http2")]
#[derive(Debug)]
struct H2Stream {
    connection: crate::h2_client::H2Connection,
    stream: u32,
    done: bool,
}

#[cfg(feature = "http2")]
impl Drop for H2Stream {
    fn drop(&mut self) {
        if !self.done {
            self.connection.cancel(self.stream);
        }
    }
}

#[derive(Debug)]
enum Body {
    H1 {
        decoder: BodyDecoder,
        pending: Vec<u8>,
        transport: Option<Box<(Transport, Slot)>>,
        reusable: bool,
        key: String,
    },
    #[cfg(feature = "http2")]
    H2 { stream: H2Stream, empty: bool },
    /// None if there is no body.
    #[cfg(feature = "http3")]
    H3(Option<Box<crate::h3_client::H3Stream>>),
    /// A body already in memory (served from the cache), taken on the first read.
    #[cfg(feature = "cache")]
    Memory(Option<Vec<u8>>),
}

/// A response: the head now, the body on demand, bounded by the request's deadline.
/// Reading an HTTP/1.1 body to its end returns the connection for reuse.
#[derive(Debug)]
pub struct Response {
    head: Head,
    body: Body,
    deadline: Option<Instant>,
    remote: Option<SocketAddr>,
    client: Client,
    #[cfg(any(
        feature = "gzip",
        feature = "deflate",
        feature = "brotli",
        feature = "zstd"
    ))]
    decoding: Option<Decoding>,
    /// The response being read for the cache.
    #[cfg(feature = "cache")]
    cache_fill: Option<Box<cache::Fill>>,
}

#[cfg(feature = "http2")]
fn declared_length(headers: &Headers) -> Option<u64> {
    headers.get("content-length")?.parse().ok()
}

/// A response body being content-decoded.
#[cfg(any(
    feature = "gzip",
    feature = "deflate",
    feature = "brotli",
    feature = "zstd"
))]
#[derive(Debug)]
struct Decoding {
    decoder: crate::decoding::ContentDecoder,
    /// Encoded bytes not yet decoded.
    raw: Vec<u8>,
    /// The encoded body has ended.
    raw_done: bool,
    /// Any encoded bytes arrived (an empty body is not a truncated stream).
    received: bool,
}

impl Response {
    /// The status code.
    #[must_use]
    pub const fn status(&self) -> u16 {
        self.head.status
    }

    /// The address of the server that the response came from. There is none if it came through
    /// a proxy or from the client's cache.
    #[must_use]
    pub const fn remote_addr(&self) -> Option<SocketAddr> {
        self.remote
    }

    /// The header fields.
    #[must_use]
    pub const fn headers(&self) -> &Headers {
        &self.head.headers
    }

    /// The protocol the response came over: `"HTTP/1.1"`, `"HTTP/1.0"`, `"HTTP/2"` or
    /// `"HTTP/3"`.
    #[must_use]
    pub const fn http_version(&self) -> &'static str {
        match &self.body {
            Body::H1 { .. } => self.head.version.as_str(),
            #[cfg(feature = "http2")]
            Body::H2 { .. } => "HTTP/2",
            #[cfg(feature = "http3")]
            Body::H3(_) => "HTTP/3",
            #[cfg(feature = "cache")]
            Body::Memory(_) => self.head.version.as_str(),
        }
    }

    /// The declared body length, if the body is length-delimited.
    #[must_use]
    pub fn content_length(&self) -> Option<u64> {
        match &self.body {
            Body::H1 { .. } => match switchy_http_wire::response_body("GET", &self.head) {
                Ok(BodyKind::Length(length)) => Some(length),
                Ok(BodyKind::Empty) => Some(0),
                _ => None,
            },
            #[cfg(feature = "http2")]
            Body::H2 { empty: true, .. } => Some(0),
            #[cfg(feature = "http2")]
            Body::H2 { .. } => declared_length(&self.head.headers),
            #[cfg(feature = "http3")]
            Body::H3(None) => Some(0),
            #[cfg(feature = "http3")]
            Body::H3(Some(_)) => declared_length(&self.head.headers),
            #[cfg(feature = "cache")]
            Body::Memory(body) => Some(body.as_ref().map_or(0, |body| body.len() as u64)),
        }
    }

    /// Turn a 4xx or 5xx status into [`Error::Status`].
    ///
    /// # Errors
    ///
    /// * [`Error::Status`] for a client or server error status
    pub fn error_for_status(self) -> Result<Self, Error> {
        if (400..600).contains(&self.head.status) {
            Err(Error::Status(self.head.status))
        } else {
            Ok(self)
        }
    }

    /// The next piece of the body, or `None` at its end.
    ///
    /// # Errors
    ///
    /// * [`Error::Timeout`] past the request's deadline, or any read or protocol error
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>, Error> {
        within(self.deadline, self.next_decoded()).await?
    }

    /// Start decoding the body if `decode` and its `Content-Encoding` is supported.
    #[cfg_attr(
        not(any(
            feature = "gzip",
            feature = "deflate",
            feature = "brotli",
            feature = "zstd"
        )),
        allow(unused_mut, clippy::missing_const_for_fn)
    )]
    fn decoded(mut self, decode: bool) -> Self {
        #[cfg(any(
            feature = "gzip",
            feature = "deflate",
            feature = "brotli",
            feature = "zstd"
        ))]
        if decode {
            self.decoding = crate::decoding::ContentDecoder::for_headers(&mut self.head.headers)
                .map(|decoder| Decoding {
                    decoder,
                    raw: Vec::new(),
                    raw_done: false,
                    received: false,
                });
        }
        #[cfg(not(any(
            feature = "gzip",
            feature = "deflate",
            feature = "brotli",
            feature = "zstd"
        )))]
        let _ = decode;
        #[cfg(feature = "cache")]
        if let Some(fill) = &mut self.cache_fill {
            // Store what the caller reads: the decoded body under the decoded head.
            fill.response.headers = self.head.headers.clone();
        }
        self
    }

    /// The next piece of the (decoded) body, kept for the cache if it is being filled.
    async fn next_decoded(&mut self) -> Result<Option<Vec<u8>>, Error> {
        let chunk = self.next_content().await?;
        #[cfg(feature = "cache")]
        self.fill_cache(chunk.as_deref());
        Ok(chunk)
    }

    async fn next_content(&mut self) -> Result<Option<Vec<u8>>, Error> {
        #[cfg(any(
            feature = "gzip",
            feature = "deflate",
            feature = "brotli",
            feature = "zstd"
        ))]
        if let Some(mut decoding) = self.decoding.take() {
            loop {
                if !decoding.raw.is_empty() {
                    let out = decoding
                        .decoder
                        .push(&mut decoding.raw)
                        .map_err(Error::ContentDecoding)?;
                    if !out.is_empty() {
                        self.decoding = Some(decoding);
                        return Ok(Some(out));
                    }
                }
                if decoding.raw_done {
                    if !decoding.received {
                        return Ok(None);
                    }
                    let out = decoding.decoder.finish().map_err(Error::ContentDecoding)?;
                    return Ok((!out.is_empty()).then_some(out));
                }
                match self.next_chunk().await? {
                    Some(chunk) => {
                        decoding.received = true;
                        decoding.raw.extend_from_slice(&chunk);
                    }
                    None => decoding.raw_done = true,
                }
            }
        }
        self.next_chunk().await
    }

    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Error> {
        match &mut self.body {
            Body::H1 { .. } => self.next_h1_chunk().await,
            #[cfg(feature = "http2")]
            Body::H2 { stream, empty } => {
                if *empty || stream.done {
                    return Ok(None);
                }
                let chunk = stream.connection.data(stream.stream).await;
                if !matches!(chunk, Ok(Some(_))) {
                    stream.done = true;
                }
                chunk
            }
            #[cfg(feature = "http3")]
            Body::H3(None) => Ok(None),
            #[cfg(feature = "http3")]
            Body::H3(Some(stream)) => stream.data().await,
            #[cfg(feature = "cache")]
            Body::Memory(body) => Ok(body.take().filter(|body| !body.is_empty())),
        }
    }

    async fn next_h1_chunk(&mut self) -> Result<Option<Vec<u8>>, Error> {
        #[allow(irrefutable_let_patterns)]
        let Body::H1 {
            decoder,
            pending,
            transport,
            ..
        } = &mut self.body
        else {
            return Ok(None);
        };
        let mut out = Vec::new();
        while out.is_empty() && !decoder.is_done() {
            if !pending.is_empty() {
                let used = decoder.decode(pending, &mut out).map_err(Error::Protocol)?;
                pending.drain(..used);
                if !out.is_empty() || decoder.is_done() {
                    break;
                }
            }
            let Some((connection, _)) = transport.as_deref_mut() else {
                return Err(Error::Protocol(switchy_http_wire::Error::IncompleteBody));
            };
            let mut chunk = vec![0; READ_CHUNK];
            let read = match connection.read(&mut chunk).await {
                Ok(read) => read,
                Err(error) => {
                    *transport = None;
                    return Err(Error::io(error));
                }
            };
            if read == 0 {
                *transport = None;
                decoder.finish().map_err(Error::Protocol)?;
                break;
            }
            pending.extend_from_slice(&chunk[..read]);
        }
        self.release_if_done();
        Ok((!out.is_empty()).then_some(out))
    }

    /// Read the whole body, failing once it passes `limit` bytes.
    ///
    /// # Errors
    ///
    /// * [`Error::Protocol`] with `BodyTooLarge` past the limit, or as [`Response::chunk`]
    pub async fn bytes_limited(mut self, limit: u64) -> Result<Vec<u8>, Error> {
        if self.content_length().is_some_and(|length| length > limit) {
            return Err(Error::Protocol(switchy_http_wire::Error::BodyTooLarge));
        }
        let mut out = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            if (out.len() + chunk.len()) as u64 > limit {
                return Err(Error::Protocol(switchy_http_wire::Error::BodyTooLarge));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// The connection after a `101 Switching Protocols` response, with any bytes already
    /// read past the head, for the upgraded protocol to take over. The connection leaves
    /// the pool.
    ///
    /// # Errors
    ///
    /// * [`Error::Status`] if the status is not 101 (only HTTP/1.1 upgrades)
    pub fn upgrade(mut self) -> Result<(Head, Transport, Vec<u8>), Error> {
        if self.head.status != 101 {
            return Err(Error::Status(self.head.status));
        }
        #[allow(irrefutable_let_patterns)]
        let Body::H1 {
            transport, pending, ..
        } = &mut self.body
        else {
            return Err(Error::Status(self.head.status));
        };
        let (transport, slot) = *transport
            .take()
            .ok_or(Error::Protocol(switchy_http_wire::Error::IncompleteBody))?;
        let pending = std::mem::take(pending);
        drop(slot);
        Ok((self.head, transport, pending))
    }

    async fn discard(mut self) {
        if self
            .content_length()
            .is_some_and(|length| length <= MAX_DRAIN)
        {
            while let Ok(Some(_)) = self.chunk().await {}
        }
    }

    fn release_if_done(&mut self) {
        if let Body::H1 {
            decoder,
            pending,
            transport,
            reusable,
            key,
        } = &mut self.body
            && decoder.is_done()
            && *reusable
            && pending.is_empty()
            && let Some(connection) = transport.take()
        {
            let (connection, slot) = *connection;
            self.client.put_idle(key, connection, slot);
        }
    }
}
