//! The iroh backend: peer-to-peer QUIC with hole punching and relays.
//!
//! An [`IrohEndpoint`] is bound from an [`IrohConfig`]: the shared
//! [`EndpointConfig`] (identity, accepted protocols, limits), which relays it
//! may use ([`RelayMode`]), and its sockets. Peers are dialed by [`PeerAddr`]:
//! the [`PeerId`] is the iroh endpoint id, [`AddrHint::Direct`] hints are its
//! IP addresses and [`AddrHint::Relay`] hints its relays. iroh may find a peer
//! without hints through its address lookup (with the default relays).
//!
//! Each connection reports one [`RouteInfo`] per iroh path (direct or through
//! a relay), with iroh's per-path measurements, and carries QUIC datagrams.
//! The endpoint reports its relays in [`Endpoint::status`] and lets callers
//! add and drop relays at runtime ([`IrohEndpoint::insert_relay`],
//! [`IrohEndpoint::remove_relay`], [`IrohEndpoint::watch_home_relays`]).
//!
//! Iroh runs on Tokio: bind and drive endpoints inside a Tokio runtime. It
//! never runs in a simulation.

#[cfg(all(test, feature = "test-utils", not(feature = "simulator")))]
mod conformance_tests;
mod convert;
mod fallback;
#[cfg(any(test, feature = "test-utils"))]
pub mod test_utils;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use ::iroh::Watcher as _;
use async_trait::async_trait;
use switchy_async::io::{AsyncRead, AsyncWrite, ReadBuf};
use switchy_async::tokio::io::{
    AsyncRead as TokioAsyncRead, AsyncWrite as TokioAsyncWrite, ReadBuf as TokioReadBuf,
};
use switchy_async::tokio::sync::watch;
use switchy_async::tokio::task::AbortHandle;

pub use self::convert::CUSTOM_SCHEME;
use self::fallback::Refusals;
use crate::addr::{AddrHint, IncomingAddr, PeerAddr};
use crate::endpoint::{
    Connection, Endpoint, EndpointConfig, EndpointStatus, Incoming, RecvStream, SendStream,
    Stopped, TransportLimits,
};
use crate::error::{CloseReason, ConnectError, DatagramError};
use crate::identity::PeerId;
use crate::route::{RelayStatus, RouteInfo};

/// How long an endpoint may go without a connected home relay before its
/// fallback relays join ([`RelayMode::Fallback`]), by default.
pub const DEFAULT_FALLBACK_AFTER: Duration = Duration::from_secs(30);

/// Which relays an endpoint may use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RelayMode {
    /// iroh's default relays and address lookup.
    #[default]
    Default,
    /// Direct paths only: no relays, no address lookup.
    Disabled,
    /// Only these relays, without address lookup.
    Custom {
        /// The relays' URLs.
        urls: Vec<String>,
    },
    /// iroh's default relays and address lookup, adding these relays when
    /// the default ones fail the endpoint: when it has had no connected home
    /// relay for [`IrohConfig::fallback_after`], or a relay refuses it (which
    /// drops that relay).
    Fallback {
        /// The fallback relays' URLs.
        urls: Vec<String>,
    },
}

/// What an [`IrohEndpoint`] binds.
#[derive(Clone, Debug)]
pub struct IrohConfig {
    /// Identity, accepted protocols and limits for accepted connections.
    pub base: EndpointConfig,
    /// Which relays it may use.
    pub relay: RelayMode,
    /// The one socket address to bind; `None` binds iroh's defaults (every
    /// interface, IPv4 and IPv6, on a random port).
    pub bind_addr: Option<SocketAddr>,
    /// Addresses it is reachable on that it cannot discover itself (a port
    /// forward, say), told to peers along with the ones it finds.
    pub external_addrs: Vec<SocketAddr>,
    /// With [`RelayMode::Fallback`], how long the endpoint may go without a
    /// connected home relay before the fallback relays join.
    pub fallback_after: Duration,
}

impl IrohConfig {
    /// The configuration for `base` with iroh's default relays and sockets.
    #[must_use]
    pub const fn new(base: EndpointConfig) -> Self {
        Self {
            base,
            relay: RelayMode::Default,
            bind_addr: None,
            external_addrs: Vec::new(),
            fallback_after: DEFAULT_FALLBACK_AFTER,
        }
    }

    /// This configuration with `relay`.
    #[must_use]
    pub fn with_relay(mut self, relay: RelayMode) -> Self {
        self.relay = relay;
        self
    }

    /// This configuration bound to `addr` only.
    #[must_use]
    pub const fn with_bind_addr(mut self, addr: SocketAddr) -> Self {
        self.bind_addr = Some(addr);
        self
    }

    fn builder(&self) -> io::Result<::iroh::endpoint::Builder> {
        let mut builder = ::iroh::Endpoint::builder(::iroh::endpoint::presets::N0)
            .secret_key(convert::secret_key(&self.base.secret));
        builder = match &self.relay {
            RelayMode::Default => builder,
            // The fallback relays join only once the default ones fail;
            // parsed here so a bad URL fails the bind.
            RelayMode::Fallback { urls } => {
                convert::relay_urls(urls)?;
                builder
            }
            RelayMode::Disabled => builder.clear_address_lookup().clear_relay_transports(),
            RelayMode::Custom { urls } => {
                builder
                    .clear_address_lookup()
                    .relay_mode(::iroh::RelayMode::Custom(::iroh::RelayMap::from_iter(
                        convert::relay_urls(urls)?,
                    )))
            }
        };
        if let Some(addr) = self.bind_addr {
            builder = builder
                .clear_ip_transports()
                .bind_addr(addr)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
        }
        for addr in &self.external_addrs {
            builder = builder.external_addr(*addr);
        }
        if !self.base.protocols.is_empty() {
            builder = builder.alpns(self.base.protocols.clone());
        }
        builder = builder.transport_config(convert::transport_config(&self.base.limits));
        Ok(builder)
    }
}

struct Shared {
    endpoint: ::iroh::Endpoint,
    id: PeerId,
    /// Whether it may dial through relays.
    relays: bool,
    /// Whether it looks peers up by id (iroh's address lookup).
    lookup: bool,
    refusals: Refusals,
    /// The fallback watcher, stopped with the last clone.
    watcher: Option<AbortHandle>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(watcher) = &self.watcher {
            watcher.abort();
        }
    }
}

/// An iroh endpoint. Clones share it.
#[derive(Clone)]
pub struct IrohEndpoint {
    shared: Arc<Shared>,
}

impl fmt::Debug for IrohEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IrohEndpoint")
            .field("id", &self.shared.id)
            .finish_non_exhaustive()
    }
}

impl IrohEndpoint {
    /// Bind an endpoint as `config` says, watching its relays when it has
    /// fallback ones ([`RelayMode::Fallback`]).
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::InvalidInput`] for a relay URL or bind address iroh does not accept
    /// * The sockets could not be bound
    pub async fn bind(config: &IrohConfig) -> io::Result<Self> {
        let fallback = match &config.relay {
            RelayMode::Fallback { urls } => convert::relay_urls(urls)?,
            _ => Vec::new(),
        };
        Self::bind_with_fallback(config, fallback).await
    }

    /// Bind an endpoint as `config` says, adding `fallback` relays once its
    /// own fail it (none: no watcher).
    async fn bind_with_fallback(
        config: &IrohConfig,
        fallback: Vec<::iroh::RelayUrl>,
    ) -> io::Result<Self> {
        let endpoint = config
            .builder()?
            .bind()
            .await
            .map_err(|error| io::Error::other(format!("{error:#}")))?;
        let refusals = Refusals::default();
        let watcher = (!fallback.is_empty()).then(|| {
            let watched = endpoint.clone();
            switchy_async::tokio::task::spawn(endpoint.closed().run_until(fallback::fall_back(
                watched,
                fallback,
                config.fallback_after,
                refusals.clone(),
            )))
            .abort_handle()
        });
        Ok(Self {
            shared: Arc::new(Shared {
                id: convert::peer_id(&endpoint.id()),
                relays: config.relay != RelayMode::Disabled,
                lookup: matches!(
                    config.relay,
                    RelayMode::Default | RelayMode::Fallback { .. }
                ),
                endpoint,
                refusals,
                watcher,
            }),
        })
    }

    /// The iroh endpoint, for what this API does not cover.
    #[must_use]
    pub fn as_iroh(&self) -> &::iroh::Endpoint {
        &self.shared.endpoint
    }

    /// The local sockets it is bound to.
    #[must_use]
    pub fn bound_sockets(&self) -> Vec<SocketAddr> {
        self.shared.endpoint.bound_sockets()
    }

    /// Add the relay at `url` to the relays it may use (as fallback relays
    /// join: without QUIC address discovery). iroh makes the relay it
    /// measures as nearest its home relay.
    ///
    /// Returns whether the relay was already there (its configuration is
    /// replaced).
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::InvalidInput`] when `url` is not a relay URL
    /// * [`io::ErrorKind::NotConnected`] when the endpoint is closed
    pub async fn insert_relay(&self, url: &str) -> io::Result<bool> {
        let url = convert::relay_url(url)?;
        self.open()?;
        let config = fallback::fallback_config(&url);
        Ok(self
            .shared
            .endpoint
            .insert_relay(url, config)
            .await
            .is_some())
    }

    /// Drop the relay at `url` from the relays it may use.
    ///
    /// Returns whether it was there.
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::InvalidInput`] when `url` is not a relay URL
    /// * [`io::ErrorKind::NotConnected`] when the endpoint is closed
    pub async fn remove_relay(&self, url: &str) -> io::Result<bool> {
        let url = convert::relay_url(url)?;
        self.open()?;
        Ok(self.shared.endpoint.remove_relay(&url).await.is_some())
    }

    /// Its home relays now: the relays peers are told to reach it through.
    #[must_use]
    pub fn home_relays(&self) -> Vec<RelayStatus> {
        self.relays()
            .into_iter()
            .filter(|relay| relay.home)
            .collect()
    }

    /// A watch over its home relays, updated whenever one connects,
    /// disconnects, is refused or is replaced.
    #[must_use]
    pub fn watch_home_relays(&self) -> HomeRelayWatch {
        let mut status = self.shared.endpoint.home_relay_status();
        let mut report = self.shared.endpoint.net_report();
        let refusals = self.shared.refusals.clone();
        let mut snapshot = move |status: &[::iroh::endpoint::RelayStatus]| {
            relay_statuses(status, report.get().as_ref(), &fallback::refused(&refusals))
                .into_iter()
                .filter(|relay| relay.home)
                .collect::<Vec<_>>()
        };
        let (sender, receiver) = watch::channel(snapshot(&status.get()));
        drop(switchy_async::tokio::task::spawn(async move {
            loop {
                switchy_async::tokio::select! {
                    updated = status.updated() => {
                        let Ok(relays) = updated else {
                            // The endpoint is gone.
                            return;
                        };
                        if sender.send(snapshot(&relays)).is_err() {
                            return;
                        }
                    }
                    () = sender.closed() => return,
                }
            }
        }));
        HomeRelayWatch { receiver }
    }

    /// Every relay it uses or has measured: its home relays, the relays its
    /// latest network report measured, and relays that refused it.
    fn relays(&self) -> Vec<RelayStatus> {
        relay_statuses(
            &self.shared.endpoint.home_relay_status().get(),
            self.shared.endpoint.net_report().get().as_ref(),
            &fallback::refused(&self.shared.refusals),
        )
    }

    fn open(&self) -> io::Result<()> {
        if self.shared.endpoint.is_closed() {
            Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "the endpoint is closed",
            ))
        } else {
            Ok(())
        }
    }
}

/// The relays of `home` (iroh's home relay status), `report` (latencies)
/// and `refused`, one entry per URL.
fn relay_statuses(
    home: &[::iroh::endpoint::RelayStatus],
    report: Option<&::iroh::unstable_net_report::NetReport>,
    refused: &BTreeMap<String, String>,
) -> Vec<RelayStatus> {
    fn entry(relays: &mut BTreeMap<String, RelayStatus>, url: String) -> &mut RelayStatus {
        relays.entry(url.clone()).or_insert_with(|| RelayStatus {
            url,
            home: false,
            connected: false,
            latency: None,
            preferred: false,
            refused: None,
        })
    }
    let mut relays = BTreeMap::new();
    for relay in home {
        let status = entry(&mut relays, relay.url().to_string());
        status.home = true;
        status.connected = relay.is_connected();
        status.refused = relay.auth_denied_reason().map(ToOwned::to_owned);
    }
    if let Some(report) = report {
        for (_, url, latency) in report.relay_latency.iter() {
            let status = entry(&mut relays, url.to_string());
            status.latency = Some(status.latency.map_or(latency, |known| known.min(latency)));
        }
        if let Some(preferred) = &report.preferred_relay {
            entry(&mut relays, preferred.to_string()).preferred = true;
        }
    }
    for (url, reason) in refused {
        let status = entry(&mut relays, url.clone());
        if status.refused.is_none() {
            status.refused = Some(reason.clone());
        }
    }
    relays.into_values().collect()
}

/// A watch over an endpoint's home relays
/// ([`IrohEndpoint::watch_home_relays`]).
#[derive(Debug)]
pub struct HomeRelayWatch {
    receiver: watch::Receiver<Vec<RelayStatus>>,
}

impl HomeRelayWatch {
    /// The home relays now.
    #[must_use]
    pub fn current(&self) -> Vec<RelayStatus> {
        self.receiver.borrow().clone()
    }

    /// Wait for the next change and return the home relays then; `None` once
    /// the endpoint is gone.
    pub async fn changed(&mut self) -> Option<Vec<RelayStatus>> {
        self.receiver.changed().await.ok()?;
        Some(self.receiver.borrow_and_update().clone())
    }
}

#[async_trait]
impl Endpoint for IrohEndpoint {
    type Connection = IrohConnection;
    type Incoming = IrohIncoming;

    fn id(&self) -> PeerId {
        self.shared.id
    }

    fn addr(&self) -> PeerAddr {
        convert::peer_addr(&self.shared.endpoint.addr())
    }

    fn status(&self) -> EndpointStatus {
        EndpointStatus {
            addr: self.addr(),
            bound: self.bound_sockets(),
            relays: self.relays(),
        }
    }

    fn set_protocols(&self, protocols: Vec<Vec<u8>>) -> io::Result<()> {
        self.open()?;
        self.shared.endpoint.set_alpns(protocols);
        Ok(())
    }

    /// Direct sockets always; relays unless the endpoint was bound without
    /// any ([`RelayMode::Disabled`]): iroh dials any relay a hint names,
    /// home relay or not.
    fn can_dial(&self, hint: &AddrHint) -> bool {
        match hint {
            AddrHint::Direct(_) => true,
            AddrHint::Relay(_) => self.shared.relays,
            AddrHint::Other { scheme, .. } => scheme == CUSTOM_SCHEME,
        }
    }

    fn can_look_up(&self) -> bool {
        self.shared.lookup
    }

    async fn online(&self) {
        self.shared.endpoint.online().await;
    }

    async fn connect(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
    ) -> Result<IrohConnection, ConnectError> {
        let target = convert::endpoint_addr(addr)?;
        let options = ::iroh::endpoint::ConnectOptions::new()
            .with_transport_config(convert::transport_config(limits));
        let connecting = self
            .shared
            .endpoint
            .connect_with_opts(target, protocol, options)
            .await
            .map_err(|error| ConnectError::dial(format_args!("{error:#}")))?;
        let connection = connecting
            .await
            .map_err(|error| convert::connecting_error(&error))?;
        Ok(IrohConnection::new(connection))
    }

    async fn accept(&self) -> Option<IrohIncoming> {
        let incoming = self.shared.endpoint.accept().await?;
        Some(IrohIncoming {
            remote: convert::incoming_addr(&incoming),
            inner: Box::new(incoming),
        })
    }

    async fn close(&self) {
        self.shared.endpoint.close().await;
    }

    fn is_closed(&self) -> bool {
        self.shared.endpoint.is_closed()
    }
}

/// An incoming iroh connection, before its handshake.
pub struct IrohIncoming {
    remote: IncomingAddr,
    inner: Box<::iroh::endpoint::Incoming>,
}

impl fmt::Debug for IrohIncoming {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IrohIncoming")
            .field("remote", &self.remote)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl Incoming for IrohIncoming {
    type Connection = IrohConnection;

    fn remote(&self) -> IncomingAddr {
        self.remote.clone()
    }

    async fn accept(self) -> Result<IrohConnection, ConnectError> {
        let accepting = self.inner.accept().map_err(|error| {
            ConnectError::handshake(&error, Some(convert::close_reason(&error)))
        })?;
        let connection = accepting
            .await
            .map_err(|error| convert::connecting_error(&error))?;
        Ok(IrohConnection::new(connection))
    }

    fn refuse(self) {
        self.inner.refuse();
    }

    fn ignore(self) {
        self.inner.ignore();
    }
}

/// An iroh connection. Clones share it.
#[derive(Clone)]
pub struct IrohConnection {
    remote: PeerId,
    inner: ::iroh::endpoint::Connection,
}

impl fmt::Debug for IrohConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IrohConnection")
            .field("remote", &self.remote)
            .field("protocol", &String::from_utf8_lossy(self.inner.alpn()))
            .finish_non_exhaustive()
    }
}

impl IrohConnection {
    fn new(inner: ::iroh::endpoint::Connection) -> Self {
        Self {
            remote: convert::peer_id(&inner.remote_id()),
            inner,
        }
    }

    /// The iroh connection, for what this API does not cover.
    #[must_use]
    pub const fn as_iroh(&self) -> &::iroh::endpoint::Connection {
        &self.inner
    }
}

#[async_trait]
impl Connection for IrohConnection {
    type SendStream = IrohSendStream;
    type RecvStream = IrohRecvStream;

    fn remote_id(&self) -> PeerId {
        self.remote
    }

    fn protocol(&self) -> Vec<u8> {
        self.inner.alpn().to_vec()
    }

    fn stable_id(&self) -> u64 {
        self.inner.stable_id() as u64
    }

    fn routes(&self) -> Vec<RouteInfo> {
        convert::routes(&self.inner)
    }

    async fn open_bi(&self) -> Result<(IrohSendStream, IrohRecvStream), CloseReason> {
        let (send, recv) = self
            .inner
            .open_bi()
            .await
            .map_err(|error| convert::close_reason(&error))?;
        Ok((
            IrohSendStream { inner: send },
            IrohRecvStream { inner: recv },
        ))
    }

    async fn accept_bi(&self) -> Result<(IrohSendStream, IrohRecvStream), CloseReason> {
        let (send, recv) = self
            .inner
            .accept_bi()
            .await
            .map_err(|error| convert::close_reason(&error))?;
        Ok((
            IrohSendStream { inner: send },
            IrohRecvStream { inner: recv },
        ))
    }

    fn max_datagram_size(&self) -> Option<usize> {
        self.inner.max_datagram_size()
    }

    fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError> {
        let size = data.len();
        self.inner
            .send_datagram(bytes::Bytes::from(data))
            .map_err(|error| convert::datagram_error(error, size, self.inner.max_datagram_size()))
    }

    async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError> {
        self.inner
            .read_datagram()
            .await
            .map(|data| data.to_vec())
            .map_err(|error| DatagramError::Closed(convert::close_reason(&error)))
    }

    fn close(&self, code: u64, reason: &[u8]) {
        self.inner.close(convert::varint(code), reason);
    }

    fn close_reason(&self) -> Option<CloseReason> {
        self.inner
            .close_reason()
            .map(|error| convert::close_reason(&error))
    }

    async fn closed(&self) -> CloseReason {
        convert::close_reason(&self.inner.closed().await)
    }
}

/// The sending half of an iroh stream. Shutting down writing finishes it.
#[derive(Debug)]
pub struct IrohSendStream {
    inner: ::iroh::endpoint::SendStream,
}

impl AsyncWrite for IrohSendStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        TokioAsyncWrite::poll_write(Pin::new(&mut self.inner), cx, buf)
            .map_err(convert::stream_io_error)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        TokioAsyncWrite::poll_flush(Pin::new(&mut self.inner), cx).map_err(convert::stream_io_error)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        TokioAsyncWrite::poll_shutdown(Pin::new(&mut self.inner), cx)
            .map_err(convert::stream_io_error)
    }
}

impl SendStream for IrohSendStream {
    fn finish(&mut self) -> io::Result<()> {
        self.inner.finish().map_err(convert::closed_stream)
    }

    fn reset(&mut self, code: u64) -> io::Result<()> {
        self.inner
            .reset(convert::varint(code))
            .map_err(convert::closed_stream)
    }

    fn stopped(&self) -> Stopped {
        let stopped = self.inner.stopped();
        Box::pin(async move { convert::stopped_outcome(stopped.await) })
    }
}

/// The receiving half of an iroh stream.
#[derive(Debug)]
pub struct IrohRecvStream {
    inner: ::iroh::endpoint::RecvStream,
}

impl AsyncRead for IrohRecvStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        // `switchy_async`'s buffer is Tokio's, or (under the simulator) its
        // own of the same shape: read into its unfilled part through Tokio's.
        let read = {
            let mut tokio_buf = TokioReadBuf::new(buf.initialize_unfilled());
            ready!(TokioAsyncRead::poll_read(
                Pin::new(&mut self.inner),
                cx,
                &mut tokio_buf
            ))
            .map_err(convert::stream_io_error)?;
            tokio_buf.filled().len()
        };
        buf.advance(read);
        Poll::Ready(Ok(()))
    }
}

impl RecvStream for IrohRecvStream {
    fn stop(&mut self, code: u64) -> io::Result<()> {
        self.inner
            .stop(convert::varint(code))
            .map_err(convert::closed_stream)
    }
}

/// A [`PeerAddr`] with only direct hints, for dialing over a local network.
#[must_use]
pub fn direct_addr(id: PeerId, addrs: impl IntoIterator<Item = SocketAddr>) -> PeerAddr {
    addrs.into_iter().fold(PeerAddr::new(id), |addr, ip| {
        addr.with_hint(AddrHint::Direct(ip))
    })
}
