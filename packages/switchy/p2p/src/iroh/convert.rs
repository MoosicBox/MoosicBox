//! Conversions between `switchy_p2p`'s types and iroh's.

use std::io;

use ::iroh::endpoint::{
    ClosedStream, ConnectingError, ConnectionError, QuicTransportConfig, ReadError,
    SendDatagramError, StoppedError, VarInt, WriteError,
};
use ::iroh::{EndpointAddr, RelayUrl, TransportAddr};

use crate::addr::{AddrHint, IncomingAddr, PeerAddr};
use crate::endpoint::TransportLimits;
use crate::error::{CloseReason, ConnectError, DatagramError, StreamError};
use crate::identity::{PeerId, SecretKey};
use crate::route::{RouteInfo, RouteKind, RouteStats};

/// The scheme of [`AddrHint::Other`] hints for iroh's custom transports.
pub const CUSTOM_SCHEME: &str = "iroh-custom";

/// The peer id of an iroh public key.
pub fn peer_id(key: &::iroh::PublicKey) -> PeerId {
    PeerId::from_valid_bytes(*key.as_bytes())
}

/// The iroh public key of a peer id.
pub fn public_key(id: &PeerId) -> Result<::iroh::PublicKey, ConnectError> {
    ::iroh::PublicKey::from_bytes(id.as_bytes()).map_err(ConnectError::dial)
}

/// The iroh secret key of a secret key.
pub fn secret_key(secret: &SecretKey) -> ::iroh::SecretKey {
    let mut bytes = secret.to_bytes();
    let key = ::iroh::SecretKey::from_bytes(&bytes);
    bytes.fill(0);
    key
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
/// unset ones). Peers may open no unidirectional streams: the contract has
/// none, so nothing would ever read them.
pub fn transport_config(limits: &TransportLimits) -> QuicTransportConfig {
    let mut builder =
        QuicTransportConfig::builder().max_concurrent_uni_streams(VarInt::from_u32(0));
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
            let (kind, remote) = match path.remote_addr() {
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
            };
            let stats = path.stats();
            RouteInfo {
                kind,
                remote,
                rtt: Some(stats.rtt),
                selected: path.is_selected(),
                stats: Some(RouteStats {
                    bytes_sent: stats.udp_tx.bytes,
                    bytes_received: stats.udp_rx.bytes,
                    lost: Some(stats.lost_packets),
                    congestion_events: Some(stats.congestion_events),
                    congestion_window: Some(stats.cwnd),
                    // iroh estimates bits per second.
                    bandwidth_estimate: stats.bandwidth_estimate.map(|bits| bits / 8),
                }),
            }
        })
        .collect()
}
