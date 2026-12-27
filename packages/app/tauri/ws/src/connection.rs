//! The connection to the server.

use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll},
    time::Duration,
};

use rustls::{ClientConfig, pki_types::CertificateDer};
use rustls_platform_verifier::Verifier;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{Error, error::UrlError, handshake::client::Request, protocol::WebSocketConfig},
};

use crate::clock::Moment;

/// The largest message taken from a server, whether in one frame or several.
///
/// More than a client may send, since the server sends all its sessions at once, each
/// with its queue.
pub const MAX_INCOMING_MESSAGE_SIZE: usize = 64 * 1024 * 1024;

/// The header with which a server says that it answers pings while it's busy with a
/// command (`moosicbox_server`'s `/ws` sets it). An older one is silent until it's done.
const PROMPT_HEADER: &str = "moosicbox-prompt-pongs";

/// When something last came in over a connection.
#[derive(Debug, Clone)]
pub struct LastSeen(Arc<Mutex<Moment>>);

impl LastSeen {
    fn now() -> Self {
        Self(Arc::new(Mutex::new(Moment::now())))
    }

    fn touch(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Moment::now();
    }

    /// As if nothing had come in for `time`.
    #[cfg(test)]
    pub fn forget(&self, time: Duration) {
        let mut last = self.0.lock().unwrap();
        *last = last.before(time);
    }

    pub fn elapsed(&self) -> Duration {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed()
    }
}

/// A socket that notes when the server shows a sign of life.
///
/// That's every byte rather than whole messages, so a long message on a slow connection
/// isn't taken for silence. It's also room to write after there was none, which the
/// server makes by taking what was sent.
#[derive(Debug)]
pub struct Watched {
    inner: TcpStream,
    last_seen: LastSeen,
    full: bool,
}

impl AsyncRead for Watched {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.last_seen.touch();
        }
        result
    }
}

impl AsyncWrite for Watched {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, buf);
        if self.full && matches!(result, Poll::Ready(Ok(_))) {
            self.last_seen.touch();
        }
        self.full = result.is_pending();
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// An open WebSocket.
pub type WebSocket = WebSocketStream<MaybeTlsStream<Watched>>;

/// Opens the WebSocket that `request` is for, trusting the certificate authorities that
/// the operating system trusts, and those in `extra_roots` (DER).
///
/// # Errors
///
/// * If the URL has no host, or a scheme other than `ws` and `wss`
/// * If the server can't be reached, or its certificate isn't trusted
/// * If the server refuses the connection
pub async fn open(request: Request, extra_roots: &[Vec<u8>]) -> Result<WebSocket, Error> {
    Ok(connect(request, extra_roots).await?.stream)
}

/// An open connection.
pub struct Connection {
    pub stream: WebSocket,
    pub last_seen: LastSeen,
    pub server: SocketAddr,
    /// Whether the server answers pings while it's busy.
    pub prompt: bool,
}

/// Connects as [`open`] does.
pub async fn connect(request: Request, extra_roots: &[Vec<u8>]) -> Result<Connection, Error> {
    let uri = request.uri();
    let (connector, default_port) = match uri.scheme_str() {
        Some("wss") => {
            let config = tls_config(extra_roots).map_err(io::Error::other)?;
            (Connector::Rustls(Arc::new(config)), 443)
        }
        Some("ws") => (Connector::Plain, 80),
        _ => return Err(Error::Url(UrlError::UnsupportedUrlScheme)),
    };
    let host = uri.host().ok_or(Error::Url(UrlError::NoHostName))?;
    // An IPv6 address is in brackets here
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = uri.port_u16().unwrap_or(default_port);

    let socket = TcpStream::connect((host, port)).await?;
    socket.set_nodelay(true)?;
    let server = socket.peer_addr()?;
    let last_seen = LastSeen::now();
    let socket = Watched {
        inner: socket,
        last_seen: last_seen.clone(),
        full: false,
    };

    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_INCOMING_MESSAGE_SIZE))
        .max_frame_size(Some(MAX_INCOMING_MESSAGE_SIZE));
    let (stream, response) =
        client_async_tls_with_config(request, socket, Some(config), Some(connector)).await?;

    Ok(Connection {
        stream,
        last_seen,
        server,
        prompt: response.headers().contains_key(PROMPT_HEADER),
    })
}

fn tls_config(extra_roots: &[Vec<u8>]) -> Result<ClientConfig, rustls::Error> {
    let extra_roots = extra_roots.iter().cloned().map(CertificateDer::from);

    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));

    #[cfg(not(target_os = "android"))]
    let verifier = Verifier::new_with_extra_roots(extra_roots, provider.clone())?;
    #[cfg(target_os = "android")]
    let verifier = {
        if extra_roots.len() > 0 {
            log::warn!("Extra CA certificates have no effect on Android; add them to the system");
        }
        Verifier::new(provider.clone())?
    };

    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}
