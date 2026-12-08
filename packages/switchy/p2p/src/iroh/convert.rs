//! Conversions between `switchy_p2p`'s types and iroh's.

use std::io;

use ::iroh::endpoint::{
    ClosedStream, ConnectingError, ConnectionError, FrameStats, LocalTransportAddr, PathId,
    PathStats, QuicTransportConfig, ReadError, SendDatagramError, StoppedError, VarInt, WriteError,
};
use ::iroh::{EndpointAddr, RelayUrl, TransportAddr};

use crate::addr::{AddrHint, IncomingAddr, PeerAddr};
use crate::endpoint::TransportLimits;
use crate::error::{CloseReason, ConnectError, DatagramError, StreamError};
use crate::identity::{KeyError, PeerId, SecretKey};
use crate::observe::{Detail, Details};
use crate::route::{RouteInfo, RouteKind, RouteStats};

/// The scheme of [`AddrHint::Other`] hints for iroh's custom transports.
pub const CUSTOM_SCHEME: &str = "iroh-custom";

/// The peer id of an iroh public key.
pub fn peer_id(key: &::iroh::PublicKey) -> PeerId {
    PeerId::from(key)
}

/// The iroh public key of a peer id.
pub fn public_key(id: &PeerId) -> Result<::iroh::PublicKey, ConnectError> {
    ::iroh::PublicKey::try_from(id).map_err(ConnectError::dial)
}

/// The iroh secret key of a secret key.
pub fn secret_key(secret: &SecretKey) -> ::iroh::SecretKey {
    ::iroh::SecretKey::from(secret)
}

/// An iroh public key (an iroh `EndpointId`) is a valid Ed25519 key, so it
/// is always a peer id.
impl From<&::iroh::PublicKey> for PeerId {
    fn from(key: &::iroh::PublicKey) -> Self {
        Self::from_valid_bytes(*key.as_bytes())
    }
}

impl From<::iroh::PublicKey> for PeerId {
    fn from(key: ::iroh::PublicKey) -> Self {
        Self::from(&key)
    }
}

/// The iroh public key (an iroh `EndpointId`) of a peer id. Every
/// [`PeerId`] is a valid Ed25519 key, so this fails only if iroh validated
/// keys more strictly than `switchy_p2p` does.
impl TryFrom<&PeerId> for ::iroh::PublicKey {
    type Error = KeyError;

    fn try_from(id: &PeerId) -> Result<Self, Self::Error> {
        Self::from_bytes(id.as_bytes()).map_err(|_| KeyError::InvalidPublicKey)
    }
}

impl TryFrom<PeerId> for ::iroh::PublicKey {
    type Error = KeyError;

    fn try_from(id: PeerId) -> Result<Self, Self::Error> {
        Self::try_from(&id)
    }
}

/// The iroh secret key with the same bytes (the key bytes are wiped from
/// the stack after the copy).
impl From<&SecretKey> for ::iroh::SecretKey {
    fn from(secret: &SecretKey) -> Self {
        let mut bytes = secret.to_bytes();
        let key = Self::from_bytes(&bytes);
        bytes.fill(0);
        key
    }
}

impl From<SecretKey> for ::iroh::SecretKey {
    fn from(secret: SecretKey) -> Self {
        Self::from(&secret)
    }
}

/// The secret key with the same bytes as an iroh secret key.
impl From<&::iroh::SecretKey> for SecretKey {
    fn from(secret: &::iroh::SecretKey) -> Self {
        let mut bytes = secret.to_bytes();
        let key = Self::from_bytes(&bytes);
        bytes.fill(0);
        key
    }
}

impl From<::iroh::SecretKey> for SecretKey {
    fn from(secret: ::iroh::SecretKey) -> Self {
        Self::from(&secret)
    }
}

/// A QUIC code, saturated to QUIC's largest.
pub fn varint(code: u64) -> VarInt {
    VarInt::from_u64(code).unwrap_or(VarInt::MAX)
}

/// Parse relay URLs.
///
/// # Errors
///
/// * [`io::ErrorKind::InvalidInput`] for a URL that does not parse
pub fn relay_urls(urls: &[String]) -> io::Result<Vec<RelayUrl>> {
    urls.iter().map(|url| relay_url(url)).collect()
}

/// Parse one relay URL.
///
/// # Errors
///
/// * [`io::ErrorKind::InvalidInput`] for a URL that does not parse
pub fn relay_url(url: &str) -> io::Result<RelayUrl> {
    url.parse::<RelayUrl>()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, format!("{url}: {error}")))
}

/// The iroh address for `addr`: its id, direct addresses and relays (other
/// hints are not iroh's and are skipped).
pub fn endpoint_addr(addr: &PeerAddr) -> Result<EndpointAddr, ConnectError> {
    let mut out = EndpointAddr::new(public_key(&addr.id)?);
    for hint in &addr.hints {
        match hint {
            AddrHint::Direct(ip) => out = out.with_ip_addr(*ip),
            AddrHint::Relay(url) => {
                out = out.with_relay_url(relay_url(url).map_err(ConnectError::dial)?);
            }
            AddrHint::Other { .. } => {}
        }
    }
    Ok(out)
}

/// The peer address for an iroh address.
pub fn peer_addr(addr: &EndpointAddr) -> PeerAddr {
    let mut out = PeerAddr::new(peer_id(&addr.id));
    for transport in &addr.addrs {
        out = out.with_hint(match transport {
            TransportAddr::Ip(ip) => AddrHint::Direct(*ip),
            TransportAddr::Relay(url) => AddrHint::Relay(url.to_string()),
            other => AddrHint::Other {
                scheme: CUSTOM_SCHEME.to_owned(),
                value: format!("{other:?}"),
            },
        });
    }
    out
}

/// Where an incoming connection arrives from.
pub fn incoming_addr(incoming: &::iroh::endpoint::Incoming) -> IncomingAddr {
    match incoming.remote_addr() {
        ::iroh::endpoint::IncomingAddr::Ip(addr) => IncomingAddr::Direct(addr),
        ::iroh::endpoint::IncomingAddr::Relay { endpoint_id, .. } => IncomingAddr::Relayed {
            peer: peer_id(&endpoint_id),
        },
        other => IncomingAddr::Other {
            description: format!("{other:?}"),
        },
    }
}

/// Why a connection closed.
pub fn close_reason(error: &ConnectionError) -> CloseReason {
    match error {
        ConnectionError::ApplicationClosed(close) => CloseReason::ApplicationClosed {
            code: close.error_code.into_inner(),
            reason: close.reason.to_vec(),
        },
        ConnectionError::ConnectionClosed(close) => CloseReason::ConnectionClosed {
            code: u64::from(close.error_code),
            reason: close.reason.to_vec(),
        },
        ConnectionError::TransportError(error) => CloseReason::TransportError {
            code: u64::from(error.code),
            reason: error.reason.clone(),
        },
        ConnectionError::LocallyClosed => CloseReason::LocallyClosed,
        ConnectionError::TimedOut => CloseReason::TimedOut,
        ConnectionError::Reset => CloseReason::Reset,
        ConnectionError::VersionMismatch => CloseReason::VersionMismatch,
        other @ ConnectionError::CidsExhausted => CloseReason::Other {
            message: other.to_string(),
        },
    }
}

/// A failed handshake.
pub fn connecting_error(error: &ConnectingError) -> ConnectError {
    let closed = match error {
        ConnectingError::ConnectionError { source, .. } => Some(close_reason(source)),
        _ => None,
    };
    ConnectError::handshake(format_args!("{error:#}"), closed)
}

/// A stream I/O error with a [`StreamError`] inside, when iroh's error
/// (a `ReadError` or `WriteError` in the `io::Error`) maps to one; others
/// pass through unchanged.
pub fn stream_io_error(error: io::Error) -> io::Error {
    let mapped = error.get_ref().and_then(|inner| {
        if let Some(read) = inner.downcast_ref::<ReadError>() {
            Some(match read {
                ReadError::Reset(code) => StreamError::Reset {
                    code: code.into_inner(),
                },
                ReadError::ConnectionLost(error) => {
                    StreamError::ConnectionLost(close_reason(error))
                }
                ReadError::ClosedStream => StreamError::ClosedStream,
                ReadError::ZeroRttRejected => return None,
            })
        } else if let Some(write) = inner.downcast_ref::<WriteError>() {
            Some(match write {
                WriteError::Stopped(code) => StreamError::Stopped {
                    code: code.into_inner(),
                },
                WriteError::ConnectionLost(error) => {
                    StreamError::ConnectionLost(close_reason(error))
                }
                WriteError::ClosedStream => StreamError::ClosedStream,
                WriteError::ZeroRttRejected => return None,
            })
        } else {
            None
        }
    });
    mapped.map_or(error, io::Error::from)
}

/// A finish, reset or stop on a stream this side already closed.
pub fn closed_stream(_: ClosedStream) -> io::Error {
    StreamError::ClosedStream.into()
}

/// A send stream's `stopped` outcome.
pub fn stopped_outcome(
    outcome: Result<Option<VarInt>, StoppedError>,
) -> Result<Option<u64>, CloseReason> {
    match outcome {
        Ok(code) => Ok(code.map(VarInt::into_inner)),
        Err(StoppedError::ConnectionLost(error)) => Err(close_reason(&error)),
        Err(error) => Err(CloseReason::Other {
            message: error.to_string(),
        }),
    }
}

/// A datagram send failure; `limit` is the connection's current limit.
pub fn datagram_error(
    error: SendDatagramError,
    size: usize,
    limit: Option<usize>,
) -> DatagramError {
    match error {
        SendDatagramError::UnsupportedByPeer | SendDatagramError::Disabled => {
            DatagramError::Unsupported
        }
        SendDatagramError::TooLarge => DatagramError::TooLarge {
            size,
            limit: limit.unwrap_or(0),
        },
        SendDatagramError::ConnectionLost(error) => DatagramError::Closed(close_reason(&error)),
    }
}

/// The QUIC transport configuration for `limits` (iroh's defaults for the
/// unset ones). Unless [`TransportLimits::max_concurrent_uni_streams`] says
/// otherwise, peers may open no unidirectional streams: the contract has
/// none, so nothing would ever read them.
pub fn transport_config(limits: &TransportLimits) -> QuicTransportConfig {
    let uni = limits.max_concurrent_uni_streams.unwrap_or(0);
    let mut builder =
        QuicTransportConfig::builder().max_concurrent_uni_streams(VarInt::from_u32(uni));
    if let Some(timeout) = limits.max_idle_timeout {
        builder = builder.max_idle_timeout(timeout.try_into().ok());
    }
    if let Some(count) = limits.max_concurrent_bidi_streams {
        builder = builder.max_concurrent_bidi_streams(VarInt::from_u32(count));
    }
    if let Some(window) = limits.receive_window {
        builder = builder.receive_window(VarInt::from_u32(window));
    }
    if let Some(window) = limits.stream_receive_window {
        let window = limits
            .receive_window
            .map_or(window, |connection| window.min(connection));
        builder = builder.stream_receive_window(VarInt::from_u32(window));
    }
    builder.build()
}

/// The routes of an iroh connection: one per open path.
pub fn routes(connection: &::iroh::endpoint::Connection) -> Vec<RouteInfo> {
    connection
        .paths()
        .iter()
        .map(|path| {
            route_info(
                path.id(),
                path.remote_addr(),
                path.local_addr(),
                Some(&path.stats()),
                path.is_selected(),
            )
        })
        .collect()
}

/// The kind of route and its remote end, for display.
fn route_kind(remote: &TransportAddr) -> (RouteKind, String) {
    match remote {
        TransportAddr::Ip(addr) => (RouteKind::Direct, addr.to_string()),
        TransportAddr::Relay(url) => (
            RouteKind::Relayed {
                relay: url.to_string(),
            },
            url.to_string(),
        ),
        other => (
            RouteKind::Other {
                kind: CUSTOM_SCHEME.to_owned(),
            },
            format!("{other:?}"),
        ),
    }
}

/// A path id as a detail: its number.
pub fn path_id(id: PathId) -> Detail {
    let text = id.to_string();
    text.parse::<u64>()
        .map_or(Detail::Text(text), Detail::Count)
}

/// The route of one iroh path; `stats` when the path still has them (a
/// path known only from an event has none). Its details are listed in the
/// module docs of [`super`] (Observing).
pub fn route_info(
    id: PathId,
    remote: &TransportAddr,
    local: &LocalTransportAddr,
    stats: Option<&PathStats>,
    selected: bool,
) -> RouteInfo {
    let (kind, remote_text) = route_kind(remote);
    let mut details = Details::new();
    details.insert("path_id".to_owned(), path_id(id));
    details.insert("remote_addr".to_owned(), Detail::Text(remote_text.clone()));
    let local = match local {
        LocalTransportAddr::Ip(Some(ip)) => Some(ip.to_string()),
        LocalTransportAddr::Ip(None) => None,
        LocalTransportAddr::Relay(url) => Some(url.to_string()),
        other => Some(format!("{other:?}")),
    };
    if let Some(local) = local {
        details.insert("local_addr".to_owned(), Detail::Text(local));
    }
    if let Some(stats) = stats {
        path_details(stats, &mut details);
    }
    RouteInfo {
        kind,
        remote: remote_text,
        rtt: stats.map(|stats| stats.rtt),
        selected,
        stats: stats.map(|stats| RouteStats {
            bytes_sent: stats.udp_tx.bytes,
            bytes_received: stats.udp_rx.bytes,
            lost: Some(stats.lost_packets),
            congestion_events: Some(stats.congestion_events),
            congestion_window: Some(stats.cwnd),
            // iroh estimates bits per second.
            bandwidth_estimate: stats.bandwidth_estimate.map(|bits| bits / 8),
        }),
        details,
    }
}

fn path_details(stats: &PathStats, details: &mut Details) {
    let mut set = |name: &str, value: Detail| {
        details.insert(name.to_owned(), value);
    };
    set("current_mtu", Detail::Bytes(u64::from(stats.current_mtu)));
    set("sent_packets", Detail::Count(stats.sent_packets));
    set("sent_bytes", Detail::Bytes(stats.sent_bytes));
    set("lost_bytes", Detail::Bytes(stats.lost_bytes));
    set("udp_tx_datagrams", Detail::Count(stats.udp_tx.datagrams));
    set("udp_rx_datagrams", Detail::Count(stats.udp_rx.datagrams));
    set(
        "spurious_congestion_events",
        Detail::Count(stats.spurious_congestion_events),
    );
    set(
        "black_holes_detected",
        Detail::Count(stats.black_holes_detected),
    );
    set(
        "sent_plpmtud_probes",
        Detail::Count(stats.sent_plpmtud_probes),
    );
    set(
        "lost_plpmtud_probes",
        Detail::Count(stats.lost_plpmtud_probes),
    );
    set("frames_sent", frames(&stats.frame_tx));
    set("frames_received", frames(&stats.frame_rx));
}

/// Frame counts by frame type (those seen at least once).
pub fn frames(stats: &FrameStats) -> Detail {
    let counts = [
        ("ack", stats.acks),
        ("path_ack", stats.path_acks),
        ("ack_frequency", stats.ack_frequency),
        ("crypto", stats.crypto),
        ("connection_close", stats.connection_close),
        ("data_blocked", stats.data_blocked),
        ("datagram", stats.datagram),
        ("handshake_done", u64::from(stats.handshake_done)),
        ("immediate_ack", stats.immediate_ack),
        ("max_data", stats.max_data),
        ("max_stream_data", stats.max_stream_data),
        ("max_streams_bidi", stats.max_streams_bidi),
        ("max_streams_uni", stats.max_streams_uni),
        ("new_connection_id", stats.new_connection_id),
        ("path_new_connection_id", stats.path_new_connection_id),
        ("new_token", stats.new_token),
        ("path_challenge", stats.path_challenge),
        ("path_response", stats.path_response),
        ("ping", stats.ping),
        ("reset_stream", stats.reset_stream),
        ("retire_connection_id", stats.retire_connection_id),
        ("path_retire_connection_id", stats.path_retire_connection_id),
        ("stream_data_blocked", stats.stream_data_blocked),
        ("streams_blocked_bidi", stats.streams_blocked_bidi),
        ("streams_blocked_uni", stats.streams_blocked_uni),
        ("stop_sending", stats.stop_sending),
        ("stream", stats.stream),
        ("observed_addr", stats.observed_addr),
        ("path_abandon", stats.path_abandon),
        ("path_status_available", stats.path_status_available),
        ("path_status_backup", stats.path_status_backup),
        ("max_path_id", stats.max_path_id),
        ("paths_blocked", stats.paths_blocked),
        ("path_cids_blocked", stats.path_cids_blocked),
        ("add_address", stats.add_address),
        ("reach_out", stats.reach_out),
        ("remove_address", stats.remove_address),
    ];
    Detail::Map(
        counts
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .map(|(name, count)| (name.to_owned(), Detail::Count(count)))
            .collect(),
    )
}
