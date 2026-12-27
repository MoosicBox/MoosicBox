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
//!
//! [`IrohConfig::check`] validates a configuration (relay URLs, bind
//! address) without binding sockets. [`PeerId`] converts from iroh's
//! `PublicKey` (iroh's `EndpointId`) with `From` and back with `TryFrom`,
//! and [`SecretKey`](crate::SecretKey) to and from iroh's `SecretKey` with
//! `From`, so callers that also use iroh directly need no byte round trips.
//! Stream I/O errors carry a [`StreamError`](crate::StreamError) and its
//! [`io_kind`](crate::StreamError::io_kind), as every backend's do.
//! [`TransportLimits::max_concurrent_uni_streams`] sets QUIC's
//! unidirectional stream credit (zero unless set).
//!
//! # Observing
//!
//! An endpoint records every [`EndpointEvent`] (see
//! [`IrohEndpoint::observer`]): its sockets when bound, its address as it
//! changes, its home relays connecting, disconnecting, refusing it and
//! changing, the relays it adds and drops (the application's, and the
//! fallback ones of [`RelayMode::Fallback`], with why), each dial and
//! incoming connection with its attempt number, network reports and port
//! mapping changes as [`EndpointEvent::Note`]s, and its close. A connection
//! records every [`ConnectionEvent`] (see [`IrohConnection::observer`]): the
//! paths it opens and closes, the one it sends on (relayed to direct is a
//! hole punch, with how long after the connection was established it
//! happened), and its close with the reason. A dial's route
//! ([`EndpointEvent::DialSucceeded`]) is the path its handshake ran on; a
//! connection that moved off that path before it was established records
//! the move as happening at establishment. Both name iroh's internals in
//! their [`Details`] ([`IrohEndpoint::details`],
//! [`IrohConnection::details`], and per path [`RouteInfo::details`]).
//!
//! Each route's [`RouteInfo::details`] are:
//!
//! * `path_id` (count): iroh's id for the path within the connection (the
//!   handshake's path is 0)
//! * `remote_addr` (text): the peer's socket address or relay URL
//! * `local_addr` (text): the local IP the path leaves from, or the relay
//!   it goes through
//!
//! and, while iroh measures the path, what it measures beyond
//! [`RouteStats`](crate::route::RouteStats):
//!
//! * `current_mtu` (bytes): the largest UDP payload the path carries now
//! * `sent_packets` (count), `sent_bytes` and `lost_bytes` (bytes): QUIC
//!   packets and their payload bytes, not counting UDP/IP headers
//! * `udp_tx_datagrams`, `udp_rx_datagrams` (counts)
//! * `spurious_congestion_events`, `black_holes_detected`,
//!   `sent_plpmtud_probes`, `lost_plpmtud_probes` (counts)
//! * `frames_sent`, `frames_received` (maps of frame type to count, for
//!   types seen at least once)

#[cfg(all(test, feature = "test-utils", not(feature = "simulator")))]
mod conformance_tests;
mod convert;
mod fallback;
mod observe;
#[cfg(test)]
mod observe_tests;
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
use self::observe::{ConnectionLog, EndpointLog};
use crate::addr::{AddrHint, IncomingAddr, PeerAddr};
use crate::endpoint::{
    Connection, DialOptions, Endpoint, EndpointConfig, EndpointStatus, Incoming, RecvStream,
    SendStream, Stopped, TransportLimits,
};
use crate::error::{CloseReason, ConnectError, DatagramError};
use crate::identity::PeerId;
use crate::observe::{ConnectionEvent, Detail, Details, EndpointEvent, Observer};
use crate::route::{RelayStatus, RouteInfo};

/// How long an endpoint may go without a connected home relay before its
/// fallback relays join ([`RelayMode::Fallback`]), by default.
pub const DEFAULT_FALLBACK_AFTER: Duration = Duration::from_secs(30);

/// Which relays an endpoint may use. Each mode implies whether the endpoint
/// uses iroh's address lookup too, unless [`IrohConfig::lookup`] says.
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
    /// Whether it publishes its address and looks peers up by id through
    /// iroh's address lookup (n0's); `None` as its relay mode says:
    /// with [`RelayMode::Default`] and [`RelayMode::Fallback`], not
    /// otherwise ([`Self::looks_up`]).
    pub lookup: Option<bool>,
    /// Whether it asks the router to open a port to the internet for it, with
    /// `UPnP`, PCP or NAT-PMP, as iroh does by default. It asks whatever its
    /// relays and bind address are, even on loopback.
    pub port_mapping: bool,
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
            lookup: None,
            port_mapping: true,
        }
    }

    /// This configuration asking the router to open a port to the internet,
    /// or not ([`Self::port_mapping`]).
    #[must_use]
    pub const fn with_port_mapping(mut self, port_mapping: bool) -> Self {
        self.port_mapping = port_mapping;
        self
    }

    /// This configuration publishing and looking up addresses through
    /// iroh's address lookup, or not, whatever its relays.
    #[must_use]
    pub const fn with_lookup(mut self, lookup: bool) -> Self {
        self.lookup = Some(lookup);
        self
    }

    /// Whether the endpoint publishes its address and looks peers up by id:
    /// [`Self::lookup`] when set, else whether its relays are iroh's
    /// default ones.
    #[must_use]
    pub fn looks_up(&self) -> bool {
        self.lookup.unwrap_or(matches!(
            self.relay,
            RelayMode::Default | RelayMode::Fallback { .. }
        ))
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

    /// Check the configuration as [`IrohEndpoint::bind`] would, without
    /// binding anything: it parses every relay URL (of
    /// [`RelayMode::Custom`] and [`RelayMode::Fallback`]) and checks the
    /// bind address, so a bind of a configuration that passes fails only
    /// on its sockets (an address in use, say).
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::InvalidInput`] for a relay URL or bind address iroh does not accept
    pub fn check(&self) -> io::Result<()> {
        self.relay_map()?;
        self.builder().map(drop)
    }

    /// The relays it is configured to use, by URL.
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::InvalidInput`] for a relay URL iroh does not accept
    fn relay_map(&self) -> io::Result<Vec<String>> {
        let urls = match &self.relay {
            RelayMode::Default | RelayMode::Fallback { .. } => {
                ::iroh::endpoint::default_relay_mode()
                    .relay_map()
                    .urls::<Vec<_>>()
            }
            RelayMode::Disabled => Vec::new(),
            RelayMode::Custom { urls } => convert::relay_urls(urls)?,
        };
        Ok(urls.iter().map(ToString::to_string).collect())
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
            RelayMode::Disabled => builder.clear_relay_transports(),
            RelayMode::Custom { urls } => builder.relay_mode(::iroh::RelayMode::Custom(
                ::iroh::RelayMap::from_iter(convert::relay_urls(urls)?),
            )),
        };
        if !self.looks_up() {
            builder = builder.clear_address_lookup();
        }
        if !self.port_mapping {
            builder = builder.portmapper_config(::iroh::endpoint::PortmapperConfig::Disabled);
        }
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
    /// Whether it asks the router to open a port.
    port_mapping: bool,
    /// Which relays it was bound with, for its details.
    relay_mode: &'static str,
    log: Arc<EndpointLog>,
    /// The bidirectional streams a peer may have open on an accepted
    /// connection (the bound limits), when set.
    incoming_streams: Option<u32>,
    /// The endpoint's watcher and, with fallback relays, the fallback
    /// watcher: both end when the endpoint closes, or with the last clone.
    watchers: Vec<AbortHandle>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        for watcher in &self.watchers {
            watcher.abort();
        }
        self.log.close();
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
        config.check()?;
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
        let relay_map = config.relay_map()?;
        // Boxed because iroh's future is so large that every caller's would be as well.
        let endpoint = Box::pin(config.builder()?.bind())
            .await
            .map_err(|error| io::Error::other(format!("{error:#}")))?;
        let id = convert::peer_id(&endpoint.id());
        let log = Arc::new(EndpointLog::new(relay_map));
        let addrs = endpoint.bound_sockets();
        switchy_log::info!(endpoint = %id, ?addrs, port_mapping = config.port_mapping, "p2p.iroh.bound");
        log.record(EndpointEvent::Bound { addrs });
        let mut watchers = Vec::new();
        {
            let watched = endpoint.clone();
            let closed = endpoint.closed();
            let log = Arc::clone(&log);
            watchers.push(
                switchy_async::tokio::task::spawn(async move {
                    closed
                        .run_until(observe::watch_endpoint(watched, Arc::clone(&log)))
                        .await;
                    log.close();
                })
                .abort_handle(),
            );
        }
        if !fallback.is_empty() {
            let watched = endpoint.clone();
            watchers.push(
                switchy_async::tokio::task::spawn(endpoint.closed().run_until(
                    fallback::fall_back(watched, fallback, config.fallback_after, Arc::clone(&log)),
                ))
                .abort_handle(),
            );
        }
        Ok(Self {
            shared: Arc::new(Shared {
                id,
                relays: config.relay != RelayMode::Disabled,
                lookup: config.looks_up(),
                port_mapping: config.port_mapping,
                relay_mode: match config.relay {
                    RelayMode::Default => "default",
                    RelayMode::Disabled => "disabled",
                    RelayMode::Custom { .. } => "custom",
                    RelayMode::Fallback { .. } => "fallback",
                },
                endpoint,
                log,
                incoming_streams: config.base.limits.max_concurrent_bidi_streams,
                watchers,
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
        let replaced = self
            .shared
            .endpoint
            .insert_relay(url.clone(), config)
            .await
            .is_some();
        if !replaced {
            self.shared
                .log
                .relays_added(vec![url.to_string()], "added by the application".to_owned());
        }
        Ok(replaced)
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
        let removed = self.shared.endpoint.remove_relay(&url).await.is_some();
        if removed {
            self.shared.log.relays_removed(
                vec![url.to_string()],
                "removed by the application".to_owned(),
            );
        }
        Ok(removed)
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
        let log = Arc::clone(&self.shared.log);
        let mut snapshot = move |status: &[::iroh::endpoint::RelayStatus]| {
            relay_statuses(status, report.get().as_ref(), &log.refusals())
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
            &self.shared.log.refusals(),
        )
    }

    /// What happens to it: see [`Endpoint::observer`] and the module docs
    /// (Observing).
    #[must_use]
    pub fn observer(&self) -> Observer<EndpointEvent> {
        self.shared.log.observer()
    }

    /// What iroh knows about the endpoint, by name:
    ///
    /// * `relay_mode` (text): `default`, `disabled`, `custom` or `fallback`
    /// * `relay_map` (list of text): the relays it may use now
    /// * `home_relays` (list of text): the relays peers are told to reach it
    ///   through
    /// * `relays_refused` (map of relay URL to text): relays that refused
    ///   it, and why
    /// * `bound_sockets` (list of addresses)
    /// * `attempts` (count): dials and incoming connections so far
    /// * `net_report` (map), once a network report ran: `udp_v4`,
    ///   `udp_v6`, `mapping_varies_by_dest_ipv4`,
    ///   `mapping_varies_by_dest_ipv6`, `global_v4`, `global_v6`,
    ///   `preferred_relay`, `captive_portal`, `relay_latency`
    /// * `portmapper` (text): `enabled` (iroh maps a port with `UPnP`, PCP or
    ///   NAT-PMP when the router offers one; iroh does not expose the
    ///   mapping itself, only how often it changed: `portmap_changes` below)
    ///   or `disabled` ([`IrohConfig::port_mapping`])
    /// * `metrics` (map of counts, since bind): `holepunch_attempts`,
    ///   `relay_home_changes`, `relay_conns_success`, `relay_conns_failed`,
    ///   `relay_conns_closed`, `conns_opened`, `conns_closed`,
    ///   `conns_direct`, `paths_direct`, `paths_relay`, `send_ipv4`,
    ///   `send_ipv6`, `send_relay`, `recv_data_ipv4`, `recv_data_ipv6`,
    ///   `recv_data_relay`, `portmap_changes`
    #[must_use]
    pub fn details(&self) -> Details {
        let endpoint = &self.shared.endpoint;
        let mut details = Details::new();
        let text_list =
            |items: Vec<String>| Detail::List(items.into_iter().map(Detail::Text).collect());
        details.insert(
            "relay_mode".to_owned(),
            Detail::from(self.shared.relay_mode),
        );
        details.insert(
            "relay_map".to_owned(),
            text_list(self.shared.log.relay_map()),
        );
        details.insert(
            "home_relays".to_owned(),
            text_list(
                endpoint
                    .home_relay_status()
                    .get()
                    .iter()
                    .map(|relay| relay.url().to_string())
                    .collect(),
            ),
        );
        details.insert(
            "relays_refused".to_owned(),
            Detail::Map(
                self.shared
                    .log
                    .refusals()
                    .into_iter()
                    .map(|(url, reason)| (url, Detail::Text(reason)))
                    .collect(),
            ),
        );
        details.insert(
            "bound_sockets".to_owned(),
            Detail::List(self.bound_sockets().into_iter().map(Detail::Addr).collect()),
        );
        details.insert(
            "attempts".to_owned(),
            Detail::Count(self.shared.log.attempts()),
        );
        if let Some(report) = endpoint.net_report().get() {
            details.insert(
                "net_report".to_owned(),
                Detail::Map(observe::report_details(&report)),
            );
        }
        let portmapper = if self.shared.port_mapping {
            "enabled"
        } else {
            "disabled"
        };
        details.insert("portmapper".to_owned(), Detail::from(portmapper));
        details.insert(
            "metrics".to_owned(),
            observe::metrics_details(&endpoint.metrics().socket),
        );
        details
    }

    /// Dial, without recording.
    async fn dial(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
        started: switchy_time::Instant,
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
        Ok(IrohConnection::new(
            connection,
            started.elapsed(),
            limits.max_concurrent_bidi_streams,
        ))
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

    fn observer(&self) -> Observer<EndpointEvent> {
        Self::observer(self)
    }

    /// See [`IrohEndpoint::details`].
    fn details(&self) -> Details {
        Self::details(self)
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

    async fn connect_with(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        limits: &TransportLimits,
        options: DialOptions,
    ) -> Result<IrohConnection, ConnectError> {
        let log = &self.shared.log;
        let attempt = log.next_attempt();
        let tag = options.tag;
        let started = observe::now();
        switchy_log::info!(endpoint_attempt = attempt, tag = ?tag, peer = %addr.id, hints = ?addr.hints, "p2p.iroh.dial.started");
        log.record(EndpointEvent::DialStarted {
            attempt,
            tag,
            peer: addr.id,
            protocol: protocol.to_vec(),
            hints: addr.hints.clone(),
        });
        let mut unfinished = Unfinished {
            log,
            attempt,
            tag,
            started,
            incoming: false,
            armed: true,
        };
        let dialed = self.dial(addr, protocol, limits, started).await;
        unfinished.armed = false;
        let elapsed = started.elapsed();
        match &dialed {
            Ok(connection) => {
                let route = observe::first_route(&connection.inner);
                let id = connection.stable_id();
                switchy_log::info!(
                    endpoint_attempt = attempt,
                    connection = id,
                    route = ?route.as_ref().map(|route| &route.kind),
                    ?elapsed,
                    "p2p.iroh.dial.succeeded"
                );
                log.record(EndpointEvent::DialSucceeded {
                    attempt,
                    tag,
                    connection: id,
                    route,
                    elapsed,
                });
            }
            Err(error) => {
                switchy_log::info!(endpoint_attempt = attempt, error = %error, ?elapsed, "p2p.iroh.dial.failed");
                log.record(EndpointEvent::DialFailed {
                    attempt,
                    tag,
                    error: error.clone(),
                    elapsed,
                });
            }
        }
        dialed
    }

    async fn accept(&self) -> Option<IrohIncoming> {
        let incoming = self.shared.endpoint.accept().await?;
        let log = Arc::clone(&self.shared.log);
        let attempt = log.next_attempt();
        let remote = convert::incoming_addr(&incoming);
        switchy_log::info!(endpoint_attempt = attempt, from = ?remote, "p2p.iroh.incoming.started");
        log.record(EndpointEvent::IncomingStarted {
            attempt,
            from: remote.clone(),
        });
        Some(IrohIncoming {
            remote,
            inner: Some(Box::new(incoming)),
            log,
            incoming_streams: self.shared.incoming_streams,
            attempt,
            started: observe::now(),
        })
    }

    async fn close(&self) {
        self.shared.endpoint.close().await;
        self.shared.log.close();
    }

    fn is_closed(&self) -> bool {
        self.shared.endpoint.is_closed()
    }
}

/// Records a dial or an incoming connection's handshake whose future was
/// dropped before it finished (a caller's timeout, say) as failed, so every
/// start has an end in the endpoint's events. Disarmed once it finished.
struct Unfinished<'a> {
    log: &'a EndpointLog,
    attempt: u64,
    /// The dial's tag (a dial only).
    tag: Option<u64>,
    started: switchy_time::Instant,
    incoming: bool,
    armed: bool,
}

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let elapsed = self.started.elapsed();
        let attempt = self.attempt;
        if self.incoming {
            let error = ConnectError::handshake(
                "abandoned before the handshake finished",
                Some(CloseReason::LocallyClosed),
            );
            switchy_log::info!(endpoint_attempt = attempt, error = %error, ?elapsed, "p2p.iroh.incoming.failed");
            self.log.record(EndpointEvent::IncomingFailed {
                attempt,
                error,
                elapsed,
            });
        } else {
            let error = ConnectError::dial("the dial was abandoned");
            switchy_log::info!(endpoint_attempt = attempt, error = %error, ?elapsed, "p2p.iroh.dial.failed");
            self.log.record(EndpointEvent::DialFailed {
                attempt,
                tag: self.tag,
                error,
                elapsed,
            });
        }
    }
}

/// An incoming iroh connection, before its handshake. Dropping it ignores
/// it (recorded as refused); dropping its [`Incoming::accept`] before the
/// handshake finished is recorded as failed.
pub struct IrohIncoming {
    remote: IncomingAddr,
    /// `None` once answered.
    inner: Option<Box<::iroh::endpoint::Incoming>>,
    log: Arc<EndpointLog>,
    /// [`Shared::incoming_streams`].
    incoming_streams: Option<u32>,
    attempt: u64,
    started: switchy_time::Instant,
}

impl IrohIncoming {
    fn refused(&self, reason: &str) {
        switchy_log::info!(
            endpoint_attempt = self.attempt,
            reason,
            "p2p.iroh.incoming.refused"
        );
        self.log.record(EndpointEvent::IncomingRefused {
            attempt: self.attempt,
            reason: reason.to_owned(),
        });
    }

    async fn handshake(
        inner: Box<::iroh::endpoint::Incoming>,
        started: switchy_time::Instant,
        incoming_streams: Option<u32>,
    ) -> Result<IrohConnection, ConnectError> {
        let accepting = inner.accept().map_err(|error| {
            ConnectError::handshake(&error, Some(convert::close_reason(&error)))
        })?;
        let connection = accepting
            .await
            .map_err(|error| convert::connecting_error(&error))?;
        Ok(IrohConnection::new(
            connection,
            started.elapsed(),
            incoming_streams,
        ))
    }
}

impl Drop for IrohIncoming {
    fn drop(&mut self) {
        if self.inner.is_some() {
            self.refused("dropped without an answer (ignored)");
        }
    }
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

    async fn accept(mut self) -> Result<IrohConnection, ConnectError> {
        let Some(inner) = self.inner.take() else {
            return Err(ConnectError::handshake("already answered", None));
        };
        let mut unfinished = Unfinished {
            log: &self.log,
            attempt: self.attempt,
            tag: None,
            started: self.started,
            incoming: true,
            armed: true,
        };
        let accepted = Self::handshake(inner, self.started, self.incoming_streams).await;
        unfinished.armed = false;
        let elapsed = self.started.elapsed();
        let attempt = self.attempt;
        match &accepted {
            Ok(connection) => {
                let id = connection.stable_id();
                switchy_log::info!(
                    endpoint_attempt = attempt,
                    connection = id,
                    peer = %connection.remote,
                    ?elapsed,
                    "p2p.iroh.incoming.accepted"
                );
                self.log.record(EndpointEvent::IncomingAccepted {
                    attempt,
                    connection: id,
                    peer: connection.remote,
                    protocol: connection.protocol(),
                    elapsed,
                });
            }
            Err(error) => {
                switchy_log::info!(endpoint_attempt = attempt, error = %error, ?elapsed, "p2p.iroh.incoming.failed");
                self.log.record(EndpointEvent::IncomingFailed {
                    attempt,
                    error: error.clone(),
                    elapsed,
                });
            }
        }
        accepted
    }

    fn refuse(self) {
        self.refuse_with("refused by the application");
    }

    fn refuse_with(mut self, reason: &str) {
        if let Some(inner) = self.inner.take() {
            inner.refuse();
            self.refused(reason);
        }
    }

    fn ignore(mut self) {
        if let Some(inner) = self.inner.take() {
            inner.ignore();
            self.refused("ignored by the application");
        }
    }
}

/// An iroh connection. Clones share it.
#[derive(Clone)]
pub struct IrohConnection {
    remote: PeerId,
    inner: ::iroh::endpoint::Connection,
    log: Arc<ConnectionLog>,
    /// The bidirectional streams the peer may have open on it, when set.
    incoming_streams: Option<u32>,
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
    /// The connection `inner`, established now after a `handshake` that
    /// long, recording its paths from now on; the peer may have
    /// `incoming_streams` bidirectional streams open on it (when set).
    fn new(
        inner: ::iroh::endpoint::Connection,
        handshake: Duration,
        incoming_streams: Option<u32>,
    ) -> Self {
        let log = observe::watch_connection(&inner, observe::now(), handshake);
        Self {
            remote: convert::peer_id(&inner.remote_id()),
            inner,
            log,
            incoming_streams,
        }
    }

    /// What happens to it: see [`Connection::observer`] and the module
    /// docs (Observing).
    #[must_use]
    pub fn observer(&self) -> Observer<ConnectionEvent> {
        self.log.observer()
    }

    /// What iroh knows about the connection, by name (per path, see each
    /// route's [`RouteInfo::details`]):
    ///
    /// * `handshake` (duration): from the dial, or the incoming connection
    ///   arriving, to its establishment
    /// * `age` (duration): since it was established
    /// * `alpn` (text): the protocol agreed on
    /// * `side` (text): `client` (it dialed) or `server`
    /// * `stable_id` (count)
    /// * `congestion_controller` (text): `cubic`, the controller this
    ///   backend's transport configuration uses (iroh's default)
    /// * `path_count` (count): open paths
    /// * `selected_path` (count), `rtt` (duration), `current_mtu` (bytes),
    ///   `congestion` (map: `window`, `ssthresh`, `pacing_rate` (rate),
    ///   `send_quantum`, `bandwidth_estimate` (rate)): of the path it sends
    ///   on, when it has one
    /// * `max_datagram_size` (bytes), when it carries datagrams
    /// * `sent_packets`, `lost_packets`, `udp_tx_datagrams`,
    ///   `udp_rx_datagrams` (counts) and `sent_bytes`, `lost_bytes`,
    ///   `udp_tx_bytes`, `udp_rx_bytes` (bytes): over all its paths
    /// * `frames_sent`, `frames_received` (maps of frame type to count)
    #[must_use]
    pub fn details(&self) -> Details {
        let mut details = Details::new();
        details.insert("handshake".to_owned(), Detail::Duration(self.log.handshake));
        details.insert(
            "age".to_owned(),
            Detail::Duration(self.log.established.elapsed()),
        );
        details.insert(
            "alpn".to_owned(),
            Detail::Text(String::from_utf8_lossy(self.inner.alpn()).into_owned()),
        );
        details.insert(
            "side".to_owned(),
            Detail::from(if self.inner.side().is_client() {
                "client"
            } else {
                "server"
            }),
        );
        details.insert("stable_id".to_owned(), Detail::Count(self.stable_id()));
        details.insert("congestion_controller".to_owned(), Detail::from("cubic"));
        let paths = self.inner.paths();
        details.insert("path_count".to_owned(), Detail::Count(paths.len() as u64));
        if let Some(path) = paths.iter().find(::iroh::endpoint::Path::is_selected) {
            let stats = path.stats();
            details.insert("selected_path".to_owned(), convert::path_id(path.id()));
            details.insert("rtt".to_owned(), Detail::Duration(stats.rtt));
            details.insert(
                "current_mtu".to_owned(),
                Detail::Bytes(u64::from(stats.current_mtu)),
            );
            if let Some(controller) = self.inner.congestion_state(path.id()) {
                let metrics = controller.metrics();
                let mut congestion = BTreeMap::new();
                congestion.insert(
                    "window".to_owned(),
                    Detail::Bytes(metrics.congestion_window),
                );
                for (name, value) in [
                    ("ssthresh", metrics.ssthresh.map(Detail::Bytes)),
                    ("pacing_rate", metrics.pacing_rate.map(Detail::Rate)),
                    ("send_quantum", metrics.send_quantum.map(Detail::Bytes)),
                    (
                        "bandwidth_estimate",
                        metrics
                            .bandwidth_estimate
                            .map(|bits| Detail::Rate(bits / 8)),
                    ),
                ] {
                    if let Some(value) = value {
                        congestion.insert(name.to_owned(), value);
                    }
                }
                details.insert("congestion".to_owned(), Detail::Map(congestion));
            }
        }
        drop(paths);
        if let Some(size) = self.inner.max_datagram_size() {
            details.insert("max_datagram_size".to_owned(), Detail::Bytes(size as u64));
        }
        observe::connection_stats(&self.inner.stats(), &mut details);
        details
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

    fn observer(&self) -> Observer<ConnectionEvent> {
        Self::observer(self)
    }

    /// See [`IrohConnection::details`].
    fn details(&self) -> Details {
        Self::details(self)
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

    fn incoming_stream_limit(&self) -> Option<u32> {
        self.incoming_streams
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
