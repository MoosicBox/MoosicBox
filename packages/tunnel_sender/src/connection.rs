//! The WebSocket connection to the tunnel server.

use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use moosicbox_tunnel::{
    LEGACY_MAX_MESSAGE_SIZE, MAX_MESSAGE_SIZE, PROTOCOL_HEADER, protocol_version,
};
use rustls::{
    ClientConfig,
    pki_types::{CertificateDer, pem::PemObject as _},
};
use rustls_platform_verifier::Verifier;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{Error, error::UrlError, handshake::client::Request, protocol::WebSocketConfig},
};

/// When something last came in over a connection.
///
/// Counts every byte rather than whole messages, so a large message on a
/// slow connection isn't taken for silence.
#[derive(Debug, Clone)]
pub struct LastSeen(Arc<Mutex<Instant>>);

impl LastSeen {
    /// Starts out as seen just now.
    pub fn now() -> Self {
        Self(Arc::new(Mutex::new(switchy_time::instant_now())))
    }

    /// Notes that the connection showed a sign of life.
    pub fn touch(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = switchy_time::instant_now();
    }

    /// How long ago the last sign of life was.
    pub fn elapsed(&self) -> Duration {
        let last = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        switchy_time::instant_now().duration_since(last)
    }
}

/// A stream that notes when something comes in.
#[derive(Debug)]
pub struct Watched<S> {
    inner: S,
    last_seen: LastSeen,
}

impl<S: AsyncRead + Unpin> AsyncRead for Watched<S> {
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

impl<S: AsyncWrite + Unpin> AsyncWrite for Watched<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A connection to a tunnel server.
pub struct Connection {
    /// The WebSocket.
    pub stream: WebSocketStream<MaybeTlsStream<Watched<TcpStream>>>,
    /// When something last came in.
    pub last_seen: LastSeen,
    /// The largest message the tunnel server can take.
    pub max_message_size: usize,
}

/// Connects to the tunnel server that `request` is for.
///
/// # Errors
///
/// * If the URL has no host, or a scheme other than `ws` and `wss`
/// * If the tunnel server can't be reached, or its certificate isn't trusted
/// * If the tunnel server refuses the connection
pub async fn connect(request: Request) -> Result<Connection, Error> {
    let uri = request.uri();
    let (connector, default_port) = match uri.scheme_str() {
        Some("wss") => {
            let config = tls_config().map_err(io::Error::other)?;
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
    let last_seen = LastSeen::now();
    let socket = Watched {
        inner: socket,
        last_seen: last_seen.clone(),
    };

    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_SIZE))
        .max_frame_size(Some(MAX_MESSAGE_SIZE));
    let (stream, response) =
        client_async_tls_with_config(request, socket, Some(config), Some(connector)).await?;

    let protocol = protocol_version(
        response
            .headers()
            .get(PROTOCOL_HEADER)
            .and_then(|version| version.to_str().ok()),
    );
    log::debug!("The tunnel server speaks protocol version {protocol}");

    Ok(Connection {
        stream,
        last_seen,
        max_message_size: if protocol < 2 {
            LEGACY_MAX_MESSAGE_SIZE
        } else {
            MAX_MESSAGE_SIZE
        },
    })
}

/// The reasons there is no TLS configuration.
#[derive(Debug, thiserror::Error)]
enum TlsConfigError {
    #[error(transparent)]
    CaFile(#[from] io::Error),
    #[error("Can't read the certificates in TUNNEL_CA_FILE: {0}")]
    Certificates(#[from] rustls::pki_types::pem::Error),
    #[error("TUNNEL_CA_FILE holds no certificates")]
    NoCertificates,
    #[error(transparent)]
    Tls(#[from] rustls::Error),
}

/// Trusts whom the operating system trusts, as the HTTP client does, and the
/// certificate authorities in `TUNNEL_CA_FILE`.
fn tls_config() -> Result<ClientConfig, TlsConfigError> {
    let extra_roots = match moosicbox_auth::tunnel_ca_certificates()? {
        Some(pem) => {
            let certificates =
                CertificateDer::pem_slice_iter(&pem).collect::<Result<Vec<_>, _>>()?;
            if certificates.is_empty() {
                return Err(TlsConfigError::NoCertificates);
            }
            certificates
        }
        None => vec![],
    };

    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));

    #[cfg(not(target_os = "android"))]
    let verifier = Verifier::new_with_extra_roots(extra_roots, provider.clone())?;
    #[cfg(target_os = "android")]
    let verifier = {
        if !extra_roots.is_empty() {
            log::warn!("TUNNEL_CA_FILE has no effect on Android; add the CA to the system");
        }
        Verifier::new(provider.clone())?
    };

    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}
