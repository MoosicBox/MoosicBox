//! A pipe backend over TCP: the least a [`Backend`] can be.
//!
//! [`TcpBackend`] listens on a socket and dials peers' direct addresses. It
//! hands out plain, unencrypted [`Channel::Pipe`]s; the connector (or
//! [`crate::upgrade`]) proves identities, encrypts and multiplexes them.

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use switchy_async::util::CancellationToken;
use switchy_p2p::{AddrHint, ConnectError, PeerAddr, RouteInfo, RouteKind, TransportLimits};
use switchy_tcp::{GenericTcpListener as _, TcpListener, TcpStream};

use crate::backend::{Backend, Channel, PipeSecurity};

/// How long a TCP connect may take, per address.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Reaches peers over TCP, at their direct addresses.
pub struct TcpBackend {
    /// Taken on close; an accept in flight holds its own handle until the
    /// close cancels it.
    listener: Mutex<Option<Arc<TcpListener>>>,
    local: SocketAddr,
    external: Vec<SocketAddr>,
    connect_timeout: Duration,
    closing: CancellationToken,
    closed: AtomicBool,
}

impl TcpBackend {
    /// Listen on `addr` (port 0 picks a free port; see
    /// [`TcpBackend::local_addr`]).
    ///
    /// # Errors
    ///
    /// * The socket cannot be bound
    pub async fn bind(addr: SocketAddr) -> io::Result<Self> {
        let listener = TcpListener::bind(addr.to_string())
            .await
            .map_err(|error| match error {
                switchy_tcp::Error::IO(error) => error,
                other => io::Error::other(other),
            })?;
        let local = listener.local_addr()?;
        Ok(Self {
            listener: Mutex::new(Some(Arc::new(listener))),
            local,
            external: Vec::new(),
            connect_timeout: CONNECT_TIMEOUT,
            closing: CancellationToken::new(),
            closed: AtomicBool::new(false),
        })
    }

    /// Also tell peers these addresses (a port forward, a public address the
    /// bound one is reachable at).
    #[must_use]
    pub fn with_external_addrs(mut self, addrs: Vec<SocketAddr>) -> Self {
        self.external = addrs;
        self
    }

    /// Give up on an address after `timeout` (default [`CONNECT_TIMEOUT`]).
    #[must_use]
    pub const fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// The address it listens on.
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local
    }

    fn pipe(stream: TcpStream, remote: SocketAddr) -> Channel {
        if let Err(error) = stream.set_nodelay(true) {
            log::debug!("switchy_connect tcp: TCP_NODELAY refused for {remote}: {error}");
        }
        Channel::Pipe {
            pipe: Box::new(stream),
            security: PipeSecurity::NONE,
            route: RouteInfo {
                kind: RouteKind::Direct,
                remote: remote.to_string(),
                rtt: None,
                selected: true,
                stats: None,
                details: switchy_p2p::Details::new(),
            },
        }
    }
}

#[async_trait]
impl Backend for TcpBackend {
    fn name(&self) -> &'static str {
        "tcp"
    }

    fn can_reach(&self, addr: &PeerAddr) -> bool {
        addr.direct().next().is_some()
    }

    fn local_hints(&self) -> Vec<AddrHint> {
        std::iter::once(self.local)
            .chain(self.external.iter().copied())
            .map(AddrHint::Direct)
            .collect()
    }

    async fn dial(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
    ) -> Result<Channel, ConnectError> {
        let _ = (protocol, limits);
        if self.closed.load(Ordering::Acquire) {
            return Err(ConnectError::dial("the tcp backend is closed"));
        }
        let mut last_error = None;
        for remote in addr.direct() {
            let target = remote.to_string();
            match switchy_async::time::timeout(self.connect_timeout, TcpStream::connect(&target))
                .await
            {
                Ok(Ok(stream)) => return Ok(Self::pipe(stream, remote)),
                Ok(Err(error)) => {
                    log::debug!("switchy_connect tcp: {remote}: {error}");
                    last_error = Some(format!("{remote}: {error}"));
                }
                Err(_) => {
                    log::debug!("switchy_connect tcp: {remote}: timed out");
                    last_error = Some(format!("{remote}: timed out"));
                }
            }
        }
        Err(ConnectError::dial(last_error.map_or_else(
            || format!("{} has no direct address", addr.id.fmt_short()),
            |error| {
                format!(
                    "no direct address of {} answered ({error})",
                    addr.id.fmt_short()
                )
            },
        )))
    }

    async fn accept(&self) -> Option<Channel> {
        let listener = self
            .listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        loop {
            switchy_async::select! {
                () = self.closing.cancelled() => return None,
                accepted = listener.accept() => match accepted {
                    Ok((stream, remote)) => return Some(Self::pipe(stream, remote)),
                    Err(error) => {
                        log::debug!("switchy_connect tcp: accept failed: {error}");
                        if self.closed.load(Ordering::Acquire) {
                            return None;
                        }
                        // Out of descriptors, say: let it pass rather than spin.
                        switchy_async::time::sleep(Duration::from_millis(50)).await;
                    }
                },
            }
        }
    }

    fn set_protocols(&self, protocols: &[Vec<u8>]) -> io::Result<()> {
        let _ = protocols;
        if self.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the tcp backend is closed",
            ));
        }
        Ok(())
    }

    async fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.closing.cancel();
        // Accepts in flight return on the cancellation, dropping their handles.
        self.listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }
}
