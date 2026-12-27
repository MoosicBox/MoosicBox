//! Async HTTP/1.1 server with WebSocket upgrades, over [`crate::net`] sockets.
//!
//! The protocol is [`switchy_http_wire`]: every request head is parsed strictly, and the
//! framings request smuggling relies on (`Content-Length` with `Transfer-Encoding`,
//! differing lengths, obs-fold, bare line endings) are answered with 400 and the
//! connection closed. Policy is explicit in [`ServerConfig`]: head and body size limits
//! and how long a client may take to send a request.
//!
//! Routing is the handler's job: it receives each [`Request`] and returns a [`Reply`],
//! either a [`Response`] or a WebSocket [`Upgrade`](Reply::Upgrade).

use std::{future::Future, io, net::SocketAddr, pin::Pin, sync::Arc, time::Duration};

use switchy_async::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use switchy_http_wire::{
    BodyDecoder, BodyKind, HeadReader, Limits, Parsed, Request as Head, Response as ResponseHead,
    keep_alive,
    ws::{self, Role},
};

use crate::ws::WebSocket;

/// A byte stream a server connection can run over.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// A server-side connection.
pub type Connection = Box<dyn Stream>;

/// A source of connections for [`serve`].
pub trait Acceptor: Send + Sync {
    /// The next connection and its peer's address.
    fn accept(&self) -> impl Future<Output = io::Result<(Connection, SocketAddr)>> + Send;
}

impl Acceptor for crate::net::TcpListener {
    async fn accept(&self) -> io::Result<(Connection, SocketAddr)> {
        let (stream, peer) = crate::net::accept(self).await?;
        Ok((Box::new(stream), peer))
    }
}

/// How long accepting pauses after a failure: at first, and at most (it doubles while they
/// repeat).
const ACCEPT_PAUSE: Duration = Duration::from_millis(10);
const MAX_ACCEPT_PAUSE: Duration = Duration::from_secs(1);

const READ_CHUNK: usize = 16 * 1024;

/// Limits applied to every connection.
#[derive(Debug, Clone, Copy)]
pub struct ServerConfig {
    /// Head and chunked-coding limits.
    pub limits: Limits,
    /// Most bytes a request body may have; larger bodies get 413.
    pub max_body: u64,
    /// How long a client may take to send a complete request (head and body), and how
    /// long an idle keep-alive connection is kept. Bounds slow-client attacks.
    pub request_timeout: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            limits: Limits::DEFAULT,
            max_body: 1024 * 1024,
            request_timeout: Duration::from_secs(30),
        }
    }
}

/// A request: head, complete body, and the peer's address.
#[derive(Debug)]
pub struct Request {
    /// The request head.
    pub head: Head,
    /// The body (already read, within [`ServerConfig::max_body`]).
    pub body: Vec<u8>,
    /// The peer's address.
    pub peer: SocketAddr,
}

impl Request {
    /// The method.
    #[must_use]
    pub fn method(&self) -> &str {
        &self.head.method
    }

    /// The path: the request target up to any `?`.
    #[must_use]
    pub fn path(&self) -> &str {
        self.head
            .target
            .split_once('?')
            .map_or(self.head.target.as_str(), |(path, _)| path)
    }

    /// The first value of a header field, if present and UTF-8.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.headers.get(name)
    }
}

/// A response: head and body. `Content-Length` is set when written.
#[derive(Debug, Clone)]
pub struct Response {
    /// The head.
    pub head: ResponseHead,
    /// The body.
    pub body: Vec<u8>,
}

impl Response {
    /// An empty response with `status`.
    #[must_use]
    pub fn status(status: u16) -> Self {
        Self {
            head: ResponseHead::new(status),
            body: Vec::new(),
        }
    }

    /// A response with a body of `content_type`.
    #[must_use]
    pub fn body(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self::status(status)
            .header("Content-Type", content_type)
            .with_body(body)
    }

    /// A JSON response.
    #[cfg(feature = "json")]
    #[must_use]
    pub fn json(status: u16, value: &serde_json::Value) -> Self {
        Self::body(status, "application/json", value.to_string())
    }

    /// Add a header field.
    ///
    /// # Panics
    ///
    /// * If the name is not a token or the value holds control characters (both are
    ///   programming errors: handler-chosen fields are constants)
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.head
            .headers
            .append(name, value)
            .expect("valid response header field");
        self
    }

    /// Replace the body.
    #[must_use]
    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }
}

/// What runs on an accepted WebSocket.
pub type OnUpgrade =
    Box<dyn FnOnce(WebSocket<Connection>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// The handler's answer.
pub enum Reply {
    /// An HTTP response.
    Response(Response),
    /// Accept a WebSocket upgrade: answer 101 and run `on_upgrade` on the connection.
    Upgrade {
        /// The validated upgrade request.
        upgrade: ws::Upgrade,
        /// The selected subprotocol (one the client offered).
        protocol: Option<String>,
        /// Largest frame accepted.
        max_frame: usize,
        /// Largest message accepted.
        max_message: usize,
        /// The WebSocket session.
        on_upgrade: OnUpgrade,
    },
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Response(response) => f.debug_tuple("Response").field(response).finish(),
            Self::Upgrade { protocol, .. } => f
                .debug_struct("Upgrade")
                .field("protocol", protocol)
                .finish_non_exhaustive(),
        }
    }
}

impl From<Response> for Reply {
    fn from(response: Response) -> Self {
        Self::Response(response)
    }
}

/// Validate a WebSocket upgrade request, for a handler to answer with
/// [`Reply::Upgrade`].
///
/// # Errors
///
/// * The response to send instead: 426 for an unsupported version, 400 otherwise
pub fn websocket_upgrade(request: &Request) -> Result<ws::Upgrade, Response> {
    ws::Upgrade::from_request(&request.head).map_err(|error| match error {
        ws::HandshakeError::Version => Response::status(426).header("Sec-WebSocket-Version", "13"),
        _ => Response::status(400),
    })
}

/// Accept connections from `listener` until `shutdown` completes.
///
/// Each connection runs on its own task, calling `handler` for each request. Connections
/// already open (and upgraded `WebSocket`s) keep running on the runtime after this returns.
///
/// A failed accept concerns one connection, or a shortage that passes (the process is out of
/// file descriptors): it is logged, and accepting resumes after a pause.
///
/// # Errors
///
/// * Never now: kept for what may end a server later
pub async fn serve<H, F>(
    listener: impl Acceptor,
    config: ServerConfig,
    handler: H,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()>
where
    H: Fn(Request) -> F + Send + Sync + 'static,
    F: Future<Output = Reply> + Send + 'static,
{
    let handler = Arc::new(handler);
    let mut shutdown = std::pin::pin!(shutdown);
    let mut pause = ACCEPT_PAUSE;
    loop {
        let accepted = switchy_async::select! {
            () = &mut shutdown => return Ok(()),
            accepted = listener.accept() => accepted,
        };
        let (connection, peer) = match accepted {
            Ok(accepted) => {
                pause = ACCEPT_PAUSE;
                accepted
            }
            Err(error) => {
                switchy_log::warn!("connection not accepted: {error}");
                switchy_async::select! {
                    () = &mut shutdown => return Ok(()),
                    () = crate::net::rt::time::sleep(pause) => {}
                }
                pause = (pause * 2).min(MAX_ACCEPT_PAUSE);
                continue;
            }
        };
        let handler = Arc::clone(&handler);
        crate::net::rt::task::spawn(async move {
            let _ = serve_connection(connection, peer, config, &*handler).await;
        });
    }
}

/// Serve requests on one connection until it closes, fails, or is upgraded.
///
/// # Errors
///
/// * If reading or writing the connection fails
pub async fn serve_connection<H, F>(
    mut connection: Connection,
    peer: SocketAddr,
    config: ServerConfig,
    handler: &H,
) -> io::Result<()>
where
    H: Fn(Request) -> F + Sync,
    F: Future<Output = Reply> + Send,
{
    let mut buffer = Vec::new();
    loop {
        let read = crate::net::rt::time::timeout(
            config.request_timeout,
            read_request(&mut connection, &mut buffer, &config),
        )
        .await;
        let (head, body) = match read {
            Ok(Ok(Some(request))) => request,
            // The client closed, or went quiet: close without a response (an idle close).
            Ok(Ok(None)) | Err(_) => return Ok(()),
            Ok(Err(Failure::Io(error))) => return Err(error),
            Ok(Err(Failure::Status(status))) => {
                let response = Response::status(status).header("Connection", "close");
                write_response(&mut connection, response, false).await?;
                let _ = connection.shutdown().await;
                return Ok(());
            }
        };
        let persistent = keep_alive(head.version, &head.headers);
        let head_method = head.method.clone();
        match handler(Request { head, body, peer }).await {
            Reply::Response(mut response) => {
                if !persistent {
                    response = response.header("Connection", "close");
                }
                write_response(&mut connection, response, head_method == "HEAD").await?;
                if !persistent {
                    let _ = connection.shutdown().await;
                    return Ok(());
                }
            }
            Reply::Upgrade {
                upgrade,
                protocol,
                max_frame,
                max_message,
                on_upgrade,
            } => {
                let mut bytes = Vec::new();
                upgrade.accept(protocol.as_deref()).encode(&mut bytes);
                connection.write_all(&bytes).await?;
                connection.flush().await?;
                let socket = WebSocket::new(
                    connection,
                    Role::Server,
                    buffer,
                    protocol,
                    max_frame,
                    max_message,
                );
                on_upgrade(socket).await;
                return Ok(());
            }
        }
    }
}

enum Failure {
    Io(io::Error),
    Status(u16),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<switchy_http_wire::Error> for Failure {
    fn from(error: switchy_http_wire::Error) -> Self {
        Self::Status(error.status())
    }
}

/// Read one request; `None` if the connection closed cleanly before one began.
async fn read_request(
    connection: &mut Connection,
    buffer: &mut Vec<u8>,
    config: &ServerConfig,
) -> Result<Option<(Head, Vec<u8>)>, Failure> {
    let mut reader = HeadReader::new(config.limits);
    let head = loop {
        if let Parsed::Complete(head, used) = reader.request(buffer)? {
            buffer.drain(..used);
            break head;
        }
        let mut chunk = vec![0; READ_CHUNK];
        let read = connection.read(&mut chunk).await?;
        if read == 0 {
            if buffer.is_empty() {
                return Ok(None);
            }
            return Err(Failure::Status(400));
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let kind = switchy_http_wire::request_body(&head)?;
    if kind != BodyKind::Empty
        && head
            .headers
            .get("expect")
            .is_some_and(|expect| expect.eq_ignore_ascii_case("100-continue"))
    {
        if let BodyKind::Length(length) = kind
            && length > config.max_body
        {
            return Err(Failure::Status(413));
        }
        connection
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .await?;
    }
    let mut decoder = BodyDecoder::new(kind, config.limits, Some(config.max_body))?;
    let mut body = Vec::new();
    loop {
        let used = decoder.decode(buffer, &mut body)?;
        buffer.drain(..used);
        if decoder.is_done() {
            return Ok(Some((head, body)));
        }
        let mut chunk = vec![0; READ_CHUNK];
        let read = connection.read(&mut chunk).await?;
        if read == 0 {
            return Err(Failure::Status(400));
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

async fn write_response(
    connection: &mut Connection,
    mut response: Response,
    head_only: bool,
) -> io::Result<()> {
    let status = response.head.status;
    let headers = &mut response.head.headers;
    headers.remove("content-length");
    headers.remove("transfer-encoding");
    let has_body = status >= 200 && status != 204 && status != 304;
    if has_body {
        headers
            .append("Content-Length", response.body.len().to_string())
            .map_err(io::Error::from)?;
    }
    let mut bytes = Vec::new();
    response.head.encode(&mut bytes);
    if !head_only && has_body {
        bytes.extend_from_slice(&response.body);
    }
    connection.write_all(&bytes).await?;
    connection.flush().await
}
