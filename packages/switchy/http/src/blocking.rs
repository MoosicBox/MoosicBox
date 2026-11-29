//! Blocking HTTP/1.1 client over std sockets and rustls.
//!
//! The protocol itself is [`switchy_http_wire`]; this module supplies the transport:
//! DNS through the system resolver, TCP through `std::net`, TLS through `rustls` with the
//! operating system's trust store (`rustls-platform-verifier`), and proxies from the
//! standard environment variables.
//!
//! Every request runs under explicit policy: an optional deadline covering connect,
//! request and the whole response body; an optional connect timeout; a redirect limit;
//! and `https_only`. Idle keep-alive connections are reused per origin.
//!
//! ```rust,no_run
//! use std::io::Read as _;
//!
//! # fn main() -> Result<(), switchy_http::blocking::Error> {
//! let client = switchy_http::blocking::Client::builder()
//!     .timeout(std::time::Duration::from_secs(30))
//!     .https_only(true)
//!     .build()?;
//! let mut response = client.get("https://example.com/").send()?.error_for_status()?;
//! let mut body = Vec::new();
//! response
//!     .by_ref()
//!     .take(1024 * 1024)
//!     .read_to_end(&mut body)
//!     .map_err(switchy_http::blocking::Error::Io)?;
//! # Ok(())
//! # }
//! ```

use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs as _},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use switchy_http_wire::{
    BodyDecoder, BodyKind, Headers, Limits, Parsed, Request, Response as Head, Scheme, Url,
    redirect,
};

pub use crate::common::{Error, platform_tls};
use crate::common::{Proxies, proxy_authorization};

/// Bytes read from the socket at a time.
const READ_CHUNK: usize = 16 * 1024;
/// Idle connections kept for reuse.
const MAX_IDLE: usize = 8;
/// Most body bytes read to drain a redirect response so its connection can be reused.
const MAX_DRAIN: u64 = 64 * 1024;

/// Configures a [`Client`].
#[derive(Debug, Clone)]
pub struct ClientBuilder {
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    redirect_limit: usize,
    https_only: bool,
    user_agent: Option<String>,
    proxies: Option<Proxies>,
    limits: Limits,
    tls: Option<Arc<rustls::ClientConfig>>,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self {
            timeout: None,
            connect_timeout: None,
            redirect_limit: 10,
            https_only: false,
            user_agent: None,
            proxies: None,
            limits: Limits::DEFAULT,
            tls: None,
        }
    }
}

impl ClientBuilder {
    /// A deadline for each request: from connecting until the body has been read. Unset by
    /// default (no deadline).
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// A limit on connecting to each address (and on a proxy tunnel and TLS handshake).
    #[must_use]
    pub const fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    /// The most redirects one request follows; 0 returns redirects as responses. 10 by
    /// default.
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

    /// Send every request through this HTTP proxy (`http://[user:password@]host:port`)
    /// instead of the proxies named by the environment: plain HTTP in absolute form, HTTPS
    /// through a `CONNECT` tunnel.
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

    /// Use this TLS configuration instead of the platform verifier (for example to trust
    /// a private test root). Its ALPN protocols are replaced with `http/1.1`.
    #[must_use]
    pub fn tls_config(mut self, config: Arc<rustls::ClientConfig>) -> Self {
        self.tls = Some(config);
        self
    }

    /// Build the client.
    ///
    /// # Errors
    ///
    /// * [`Error::Tls`] if the platform certificate verifier cannot be set up
    pub fn build(self) -> Result<Client, Error> {
        let tls = match self.tls {
            Some(config) => {
                let mut config = (*config).clone();
                config.alpn_protocols = vec![b"http/1.1".to_vec()];
                Arc::new(config)
            }
            None => Arc::new(platform_tls()?),
        };
        Ok(Client {
            inner: Arc::new(Inner {
                timeout: self.timeout,
                connect_timeout: self.connect_timeout,
                redirect_limit: self.redirect_limit,
                https_only: self.https_only,
                user_agent: self.user_agent,
                proxies: self.proxies.unwrap_or_else(Proxies::from_env),
                limits: self.limits,
                tls,
                idle: Mutex::new(Vec::new()),
            }),
        })
    }
}

#[derive(Debug)]
struct Inner {
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    redirect_limit: usize,
    https_only: bool,
    user_agent: Option<String>,
    proxies: Proxies,
    limits: Limits,
    tls: Arc<rustls::ClientConfig>,
    idle: Mutex<Vec<(String, Transport)>>,
}

/// A blocking HTTP/1.1 client. Cloning shares configuration and idle connections.
#[derive(Debug, Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl Client {
    /// A builder with the defaults: no timeouts, 10 redirects, proxies from the
    /// environment, the platform trust store.
    #[must_use]
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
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
        RequestBuilder {
            client: self.clone(),
            method: method.to_owned(),
            url: Url::parse(url).map_err(Error::Url),
            headers: Headers::new(),
            body: Vec::new(),
            timeout: self.inner.timeout,
            error: None,
        }
    }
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

    /// Set the body; `Content-Length` is sent with it.
    #[must_use]
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// Override the client's deadline for this request.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Send the request and read the response head, following redirects. The body is
    /// read through the returned [`Response`].
    ///
    /// # Errors
    ///
    /// * Any [`Error`]; see its variants
    pub fn send(self) -> Result<Response, Error> {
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
        let mut method = self.method;
        let mut headers = self.headers;
        let mut body = Some(self.body);
        let mut followed = 0;
        loop {
            let response =
                self.client
                    .exchange(&method, &url, &headers, body.as_deref(), deadline)?;
            let location = response.head.headers.get("location").map(str::to_owned);
            let hop = redirect::next_hop(
                &url,
                &method,
                response.head.status,
                location.as_deref(),
                followed,
                inner.redirect_limit,
                inner.https_only,
            );
            let hop = match hop {
                Ok(Some(hop)) => hop,
                Ok(None) => return Ok(response),
                // With redirects disabled the redirect itself is the response.
                Err(redirect::Refusal::TooManyRedirects) if inner.redirect_limit == 0 => {
                    return Ok(response);
                }
                Err(refusal) => return Err(Error::Redirect(refusal)),
            };
            response.discard();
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

impl Client {
    /// One request and response head, on a reused or new connection.
    fn exchange(
        &self,
        method: &str,
        url: &Url,
        headers: &Headers,
        body: Option<&[u8]>,
        deadline: Option<Instant>,
    ) -> Result<Response, Error> {
        let inner = &self.inner;
        let proxy = inner.proxies.for_url(url).cloned();
        // Plain HTTP through a proxy uses the absolute form; everything else is tunnelled.
        let forward = proxy.is_some() && url.scheme() == Scheme::Http;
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
        if forward && let Some(authorization) = proxy.as_ref().and_then(proxy_authorization) {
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
        let body = body.unwrap_or_default();
        if !body.is_empty() || matches!(method, "POST" | "PUT" | "PATCH") {
            fields
                .append("Content-Length", body.len().to_string())
                .map_err(Error::Protocol)?;
        }
        let mut bytes = Vec::new();
        head.encode(&mut bytes);
        bytes.extend_from_slice(body);

        let key = format!(
            "{}://{}|{}",
            url.scheme().as_str(),
            url.authority(),
            proxy.as_ref().map(Url::authority).unwrap_or_default()
        );
        // A reused connection may have been closed by the server while idle. Retry once on
        // a fresh connection if nothing of the response arrived and the method is safe to
        // repeat.
        if let Some(transport) = self.take_idle(&key) {
            match self.round_trip(transport, &bytes, method, &key, deadline) {
                Err(Error::Io(_) | Error::Protocol(switchy_http_wire::Error::IncompleteBody))
                    if matches!(method, "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE") => {}
                result => return result,
            }
        }
        let transport = connect(inner, url, proxy.as_ref(), deadline)?;
        self.round_trip(transport, &bytes, method, &key, deadline)
    }

    fn take_idle(&self, key: &str) -> Option<Transport> {
        let mut idle = self.inner.idle.lock().ok()?;
        let index = idle.iter().position(|(origin, _)| origin == key)?;
        Some(idle.swap_remove(index).1)
    }

    fn put_idle(&self, key: String, transport: Transport) {
        if let Ok(mut idle) = self.inner.idle.lock() {
            if idle.len() >= MAX_IDLE {
                idle.remove(0);
            }
            idle.push((key, transport));
        }
    }

    fn round_trip(
        &self,
        mut transport: Transport,
        request: &[u8],
        method: &str,
        key: &str,
        deadline: Option<Instant>,
    ) -> Result<Response, Error> {
        transport.deadline(deadline)?;
        transport.write_all(request).map_err(Error::io)?;
        transport.flush().map_err(Error::io)?;
        let limits = self.inner.limits;
        let mut buffer = Vec::new();
        loop {
            let head = match switchy_http_wire::parse_response(&buffer, &limits)
                .map_err(Error::Protocol)?
            {
                Parsed::Complete(head, used) => {
                    buffer.drain(..used);
                    Some(head)
                }
                Parsed::Partial => None,
            };
            match head {
                // Informational responses (other than 101) precede the real one.
                Some(head) if (100..200).contains(&head.status) && head.status != 101 => {}
                Some(head) => {
                    let kind =
                        switchy_http_wire::response_body(method, &head).map_err(Error::Protocol)?;
                    let reusable = switchy_http_wire::keep_alive(head.version, &head.headers)
                        && kind != BodyKind::CloseDelimited
                        && head.status != 101;
                    let decoder = BodyDecoder::new(kind, limits, None).map_err(Error::Protocol)?;
                    let mut response = Response {
                        head,
                        decoder,
                        pending: buffer,
                        decoded: Vec::new(),
                        offset: 0,
                        transport: Some(transport),
                        reusable,
                        deadline,
                        client: self.clone(),
                        key: key.to_owned(),
                    };
                    response.release_if_done();
                    return Ok(response);
                }
                None => {
                    let mut chunk = [0; READ_CHUNK];
                    let read = transport.read(&mut chunk).map_err(Error::io)?;
                    if read == 0 {
                        return Err(Error::Protocol(switchy_http_wire::Error::IncompleteBody));
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
            }
        }
    }
}

fn remaining(deadline: Option<Instant>) -> Result<Option<Duration>, Error> {
    deadline
        .map(|deadline| {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
                .ok_or(Error::Timeout)
        })
        .transpose()
}

fn connect_tcp(
    host: &str,
    port: u16,
    connect_timeout: Option<Duration>,
    deadline: Option<Instant>,
) -> Result<TcpStream, Error> {
    let addresses: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(Error::Connect)?
        .collect();
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no addresses resolved");
    for address in addresses {
        let limit = match (remaining(deadline)?, connect_timeout) {
            (Some(left), Some(connect)) => Some(left.min(connect)),
            (left, connect) => left.or(connect),
        };
        let attempt = limit.map_or_else(
            || TcpStream::connect(address),
            |limit| TcpStream::connect_timeout(&address, limit),
        );
        match attempt {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(error) => last = error,
        }
    }
    if last.kind() == io::ErrorKind::TimedOut {
        return Err(Error::Timeout);
    }
    Err(Error::Connect(last))
}

fn connect(
    inner: &Inner,
    url: &Url,
    proxy: Option<&Url>,
    deadline: Option<Instant>,
) -> Result<Transport, Error> {
    // The connect timeout also bounds a proxy tunnel and the TLS handshake.
    let connect_deadline = match (deadline, inner.connect_timeout) {
        (Some(deadline), Some(timeout)) => Some(deadline.min(Instant::now() + timeout)),
        (deadline, timeout) => deadline.or_else(|| timeout.map(|t| Instant::now() + t)),
    };
    let (host, port) = proxy.map_or_else(
        || (url.host_str(), url.port_or_default()),
        |proxy| (proxy.host_str(), proxy.port_or_default()),
    );
    let tcp = connect_tcp(&host, port, inner.connect_timeout, deadline)?;
    let mut transport = Transport::Plain(tcp);
    if let Some(proxy) = proxy
        && url.scheme().is_secure()
    {
        transport.deadline(connect_deadline)?;
        tunnel(&mut transport, url, proxy, inner.limits)?;
    }
    if url.scheme().is_secure() {
        let Transport::Plain(tcp) = transport else {
            unreachable!("TLS is only layered on a plain connection")
        };
        let name = rustls::pki_types::ServerName::try_from(url.host_str())
            .map_err(|_| Error::Url(switchy_http_wire::Error::InvalidHost))?;
        let connection =
            rustls::ClientConnection::new(Arc::clone(&inner.tls), name).map_err(Error::Tls)?;
        let mut tls = Transport::Tls(Box::new(rustls::StreamOwned::new(connection, tcp)));
        tls.deadline(connect_deadline)?;
        tls.handshake()?;
        transport = tls;
    }
    Ok(transport)
}

/// Open a CONNECT tunnel through an HTTP proxy.
fn tunnel(transport: &mut Transport, url: &Url, proxy: &Url, limits: Limits) -> Result<(), Error> {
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
    transport.write_all(&bytes).map_err(Error::io)?;
    // Read byte by byte: nothing after the proxy's head may be consumed, since it belongs
    // to the tunnelled TLS stream.
    let mut buffer = Vec::new();
    loop {
        let mut byte = [0; 1];
        if transport.read(&mut byte).map_err(Error::io)? == 0 {
            return Err(Error::Connect(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "proxy closed the tunnel",
            )));
        }
        buffer.push(byte[0]);
        if let Parsed::Complete(response, _) =
            switchy_http_wire::parse_response(&buffer, &limits).map_err(Error::Protocol)?
        {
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

/// A connection, plain or TLS.
enum Transport {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Plain(_) => "Transport::Plain",
            Self::Tls(_) => "Transport::Tls",
        })
    }
}

impl Transport {
    const fn tcp(&self) -> &TcpStream {
        match self {
            Self::Plain(tcp) => tcp,
            Self::Tls(stream) => &stream.sock,
        }
    }

    /// Bound the next socket operations by `deadline`.
    fn deadline(&self, deadline: Option<Instant>) -> Result<(), Error> {
        let left = remaining(deadline)?;
        let tcp = self.tcp();
        tcp.set_read_timeout(left).map_err(Error::Io)?;
        tcp.set_write_timeout(left).map_err(Error::Io)
    }

    fn handshake(&mut self) -> Result<(), Error> {
        if let Self::Tls(stream) = self {
            while stream.conn.is_handshaking() {
                stream
                    .conn
                    .complete_io(&mut stream.sock)
                    .map_err(Error::io)?;
            }
        }
        Ok(())
    }
}

impl Read for Transport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.read(buf),
            Self::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Transport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.write(buf),
            Self::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(tcp) => tcp.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

/// A response: the head, and the body as a [`Read`] stream bounded by the request's
/// deadline. Reading the body to its end returns the connection for reuse.
#[derive(Debug)]
pub struct Response {
    head: Head,
    decoder: BodyDecoder,
    /// Bytes read from the connection but not yet decoded.
    pending: Vec<u8>,
    /// Decoded body bytes not yet returned, from `offset`.
    decoded: Vec<u8>,
    offset: usize,
    transport: Option<Transport>,
    reusable: bool,
    deadline: Option<Instant>,
    client: Client,
    key: String,
}

impl Response {
    /// The status code.
    #[must_use]
    pub const fn status(&self) -> u16 {
        self.head.status
    }

    /// The header fields.
    #[must_use]
    pub const fn headers(&self) -> &Headers {
        &self.head.headers
    }

    /// The declared body length, if the body is length-delimited.
    #[must_use]
    pub fn content_length(&self) -> Option<u64> {
        match switchy_http_wire::response_body("GET", &self.head) {
            Ok(BodyKind::Length(length)) => Some(length),
            Ok(BodyKind::Empty) => Some(0),
            _ => None,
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

    /// Read the whole body, failing once it passes `limit` bytes.
    ///
    /// # Errors
    ///
    /// * [`Error::Protocol`] with `BodyTooLarge` past the limit, or any read error
    pub fn bytes_limited(mut self, limit: u64) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        let read = self
            .by_ref()
            .take(limit.saturating_add(1))
            .read_to_end(&mut out)
            .map_err(Error::io)?;
        if read as u64 > limit {
            return Err(Error::Protocol(switchy_http_wire::Error::BodyTooLarge));
        }
        Ok(out)
    }

    /// Read a little more of a redirect body so the connection can be reused; otherwise
    /// drop the connection.
    fn discard(mut self) {
        if self
            .content_length()
            .is_some_and(|length| length <= MAX_DRAIN)
        {
            let _ = io::copy(&mut self.by_ref().take(MAX_DRAIN), &mut io::sink());
        }
    }

    /// Once the body is complete, return a reusable connection to the pool.
    fn release_if_done(&mut self) {
        if self.decoder.is_done()
            && self.reusable
            && self.pending.is_empty()
            && let Some(transport) = self.transport.take()
        {
            self.client
                .put_idle(std::mem::take(&mut self.key), transport);
        }
    }

    fn fill(&mut self) -> io::Result<()> {
        while self.offset >= self.decoded.len() && !self.decoder.is_done() {
            self.decoded.clear();
            self.offset = 0;
            if !self.pending.is_empty() {
                let used = self.decoder.decode(&self.pending, &mut self.decoded)?;
                self.pending.drain(..used);
                if !self.decoded.is_empty() || self.decoder.is_done() {
                    break;
                }
            }
            let Some(transport) = self.transport.as_mut() else {
                return Err(switchy_http_wire::Error::IncompleteBody.into());
            };
            transport.deadline(self.deadline)?;
            let mut chunk = [0; READ_CHUNK];
            let read = match transport.read(&mut chunk) {
                // A TLS peer that closes without close_notify gives UnexpectedEof: for a
                // close-delimited body that could be a truncation, so it stays an error.
                Ok(read) => read,
                Err(error) => {
                    self.transport = None;
                    return Err(error);
                }
            };
            if read == 0 {
                self.transport = None;
                self.decoder.finish()?;
                break;
            }
            self.pending.extend_from_slice(&chunk[..read]);
        }
        self.release_if_done();
        Ok(())
    }
}

impl Read for Response {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.fill()?;
        let available = &self.decoded[self.offset..];
        let count = available.len().min(buf.len());
        buf[..count].copy_from_slice(&available[..count]);
        self.offset += count;
        Ok(count)
    }
}
