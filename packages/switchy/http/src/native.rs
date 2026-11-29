//! Async HTTP/1.1 client over `switchy_tcp` sockets and rustls (`switchy_rustls`).
//!
//! The protocol is [`switchy_http_wire`]; this module supplies the async transport. Policy
//! is explicit and the same as [`crate::blocking`]: a per-request deadline covering
//! connect, request and the whole body; a connect timeout; a redirect limit; `https_only`;
//! proxies from the environment; the operating system's trust store. Idle keep-alive
//! connections are reused per origin.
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
//!     .json(&serde_json::json!({"publisher_id": 1}))
//!     .send()
//!     .await?;
//! let body = response.bytes_limited(4096).await?;
//! # Ok(())
//! # }
//! ```

use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};

use switchy_async::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf},
    time::Instant,
};
use switchy_http_wire::{
    BodyDecoder, BodyKind, Headers, Limits, Parsed, Request, Response as Head, Scheme, Url,
    redirect,
};
use switchy_rustls::ClientTlsStream;

pub use crate::common::{Error, platform_tls};
use crate::common::{Proxies, proxy_authorization};

const READ_CHUNK: usize = 16 * 1024;
const MAX_IDLE: usize = 8;
const MAX_DRAIN: u64 = 64 * 1024;

// Named explicitly: the `TcpStream` alias turns into the simulator when any crate enables it.
type Tcp = switchy_tcp::TokioTcpStream;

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

    /// Use this TLS configuration instead of the platform verifier.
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

/// An async HTTP/1.1 client. Cloning shares configuration and idle connections.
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

    /// Override the client's deadline for this request.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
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
        let mut method = self.method;
        let mut headers = self.headers;
        let mut body = Some(self.body);
        let mut followed = 0;
        loop {
            let response = within(
                deadline,
                self.client
                    .exchange(&method, &url, &headers, body.as_deref(), deadline),
            )
            .await??;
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
                Ok(None) => return Ok(response),
                Err(redirect::Refusal::TooManyRedirects) if inner.redirect_limit == 0 => {
                    return Ok(response);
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
        Some(deadline) => switchy_async::time::timeout_at(deadline, future)
            .await
            .map_err(|_| Error::Timeout),
        None => Ok(future.await),
    }
}

impl Client {
    async fn exchange(
        &self,
        method: &str,
        url: &Url,
        headers: &Headers,
        body: Option<&[u8]>,
        deadline: Option<Instant>,
    ) -> Result<Response, Error> {
        let inner = &self.inner;
        let proxy = inner.proxies.for_url(url).cloned();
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
        if let Some(transport) = self.take_idle(&key) {
            match self
                .round_trip(transport, &bytes, method, &key, deadline)
                .await
            {
                Err(Error::Io(_) | Error::Protocol(switchy_http_wire::Error::IncompleteBody))
                    if matches!(method, "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE") => {}
                result => return result,
            }
        }
        let transport = self.connect(url, proxy.as_ref()).await?;
        self.round_trip(transport, &bytes, method, &key, deadline)
            .await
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

    async fn connect(&self, url: &Url, proxy: Option<&Url>) -> Result<Transport, Error> {
        let inner = &self.inner;
        let connect_deadline = inner.connect_timeout.map(|t| Instant::now() + t);
        within(connect_deadline, async {
            let (host, port) = proxy.map_or_else(
                || (url.host_str(), url.port_or_default()),
                |proxy| (proxy.host_str(), proxy.port_or_default()),
            );
            let address = if host.contains(':') {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            };
            let tcp = Tcp::connect(&address).await.map_err(Error::Connect)?;
            let mut tcp = Transport::Plain(tcp);
            if let Some(proxy) = proxy
                && url.scheme().is_secure()
            {
                tunnel(&mut tcp, url, proxy, inner.limits).await?;
            }
            if !url.scheme().is_secure() {
                return Ok(tcp);
            }
            let Transport::Plain(tcp) = tcp else {
                unreachable!("TLS is only layered on a plain connection")
            };
            let name = rustls::pki_types::ServerName::try_from(url.host_str())
                .map_err(|_| Error::Url(switchy_http_wire::Error::InvalidHost))?;
            let tls = switchy_rustls::connect(Arc::clone(&inner.tls), name, tcp)
                .await
                .map_err(Error::io)?;
            Ok(Transport::Tls(Box::new(tls)))
        })
        .await?
    }

    async fn round_trip(
        &self,
        mut transport: Transport,
        request: &[u8],
        method: &str,
        key: &str,
        deadline: Option<Instant>,
    ) -> Result<Response, Error> {
        transport.write_all(request).await.map_err(Error::io)?;
        transport.flush().await.map_err(Error::io)?;
        let limits = self.inner.limits;
        let mut buffer = Vec::new();
        loop {
            match switchy_http_wire::parse_response(&buffer, &limits).map_err(Error::Protocol)? {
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
                    let mut response = Response {
                        head,
                        decoder,
                        pending: buffer,
                        transport: Some(transport),
                        reusable,
                        deadline,
                        client: self.clone(),
                        key: key.to_owned(),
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
        use switchy_http_wire::ws;
        if !matches!(url.scheme(), Scheme::Ws | Scheme::Wss) {
            return Err(Error::Url(switchy_http_wire::Error::UnsupportedScheme).into());
        }
        if self.inner.https_only && url.scheme() != Scheme::Wss {
            return Err(Error::Refused("https_only").into());
        }
        let mut transport = self.connect(url, None).await?;
        let key = ws::client_key(crate::ws::nonce());
        let mut extra = headers.clone();
        if let Some(agent) = &self.inner.user_agent
            && !extra.contains("user-agent")
        {
            extra.append("User-Agent", agent).map_err(Error::Protocol)?;
        }
        let request =
            ws::client_request(url, &key, protocols, &extra).map_err(WsConnectError::Handshake)?;
        let mut bytes = Vec::new();
        request.encode(&mut bytes);
        transport.write_all(&bytes).await.map_err(Error::io)?;
        transport.flush().await.map_err(Error::io)?;
        let mut buffer = Vec::new();
        let head = loop {
            if let Parsed::Complete(head, used) =
                switchy_http_wire::parse_response(&buffer, &self.inner.limits)
                    .map_err(Error::Protocol)?
            {
                buffer.drain(..used);
                break head;
            }
            let mut chunk = vec![0; READ_CHUNK];
            let read = transport.read(&mut chunk).await.map_err(Error::io)?;
            if read == 0 {
                return Err(Error::Protocol(switchy_http_wire::Error::IncompleteBody).into());
            }
            buffer.extend_from_slice(&chunk[..read]);
        };
        if head.status != 101 {
            return Err(WsConnectError::Rejected(head.status));
        }
        let protocol =
            ws::check_client_response(&head, &key, protocols).map_err(WsConnectError::Handshake)?;
        let socket = crate::ws::WebSocket::new(
            transport,
            ws::Role::Client,
            buffer,
            protocol,
            max_frame,
            max_message,
        );
        Ok((socket, head))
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
    loop {
        let mut byte = [0; 1];
        if transport.read(&mut byte).await.map_err(Error::io)? == 0 {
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

/// A connection, plain or TLS. It is a byte stream, so it can carry an upgraded protocol
/// (see [`Response::upgrade`]).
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

/// A response: the head now, the body on demand, bounded by the request's deadline.
/// Reading the body to its end returns the connection for reuse.
#[derive(Debug)]
pub struct Response {
    head: Head,
    decoder: BodyDecoder,
    pending: Vec<u8>,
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

    /// The next piece of the body, or `None` at its end.
    ///
    /// # Errors
    ///
    /// * [`Error::Timeout`] past the request's deadline, or any read or protocol error
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>, Error> {
        within(self.deadline, self.next_chunk()).await?
    }

    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Error> {
        let mut out = Vec::new();
        while out.is_empty() && !self.decoder.is_done() {
            if !self.pending.is_empty() {
                let used = self
                    .decoder
                    .decode(&self.pending, &mut out)
                    .map_err(Error::Protocol)?;
                self.pending.drain(..used);
                if !out.is_empty() || self.decoder.is_done() {
                    break;
                }
            }
            let Some(transport) = self.transport.as_mut() else {
                return Err(Error::Protocol(switchy_http_wire::Error::IncompleteBody));
            };
            let mut chunk = vec![0; READ_CHUNK];
            let read = match transport.read(&mut chunk).await {
                Ok(read) => read,
                Err(error) => {
                    self.transport = None;
                    return Err(Error::io(error));
                }
            };
            if read == 0 {
                self.transport = None;
                self.decoder.finish().map_err(Error::Protocol)?;
                break;
            }
            self.pending.extend_from_slice(&chunk[..read]);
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
    /// read past the head, for the upgraded protocol to take over.
    ///
    /// # Errors
    ///
    /// * [`Error::Status`] if the status is not 101
    pub fn upgrade(mut self) -> Result<(Head, Transport, Vec<u8>), Error> {
        if self.head.status != 101 {
            return Err(Error::Status(self.head.status));
        }
        let transport = self
            .transport
            .take()
            .ok_or(Error::Protocol(switchy_http_wire::Error::IncompleteBody))?;
        Ok((self.head, transport, std::mem::take(&mut self.pending)))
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
        if self.decoder.is_done()
            && self.reusable
            && self.pending.is_empty()
            && let Some(transport) = self.transport.take()
        {
            self.client
                .put_idle(std::mem::take(&mut self.key), transport);
        }
    }
}
