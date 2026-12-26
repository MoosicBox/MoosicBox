//! Tunneling protocol for HTTP and WebSocket requests over persistent connections.
//!
//! This crate provides types and utilities for tunneling HTTP and WebSocket requests through
//! a persistent connection, enabling bidirectional communication between clients and servers.
//! The tunnel protocol supports request streaming, packet ordering, and multiple encoding formats.
//!
//! # Main Components
//!
//! * [`TunnelRequest`] - Tagged enum for HTTP, WebSocket, or abort requests
//! * [`TunnelHttpRequest`] - HTTP request metadata and payload
//! * [`TunnelWsRequest`] - WebSocket request metadata and payload
//! * [`TunnelResponse`] - Response packets with headers, status, and body bytes
//! * [`TunnelWsBinaryMessage`] - A binary WebSocket message sent through the tunnel
//! * [`TunnelClientCount`] - How many remote WebSocket clients are connected
//! * [`TunnelStream`] - Async stream of response packets for a request
//! * [`TunnelEncoding`] - Encoding format for response data (binary or base64)
//!
//! # Features
//!
//! * `base64` (default) - Enables base64 encoding support for text-safe transmission

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{collections::BTreeMap, task::Poll, time::SystemTime};

use bytes::Bytes;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum_macros::EnumString;
use switchy_async::sync::mpsc::Receiver;
use switchy_async::util::CancellationToken;
use switchy_http::models::Method;
use thiserror::Error;

/// The version of the tunnel protocol this crate speaks.
///
/// Version 2 added [`TunnelHttpRequest::body`], and messages larger than
/// [`LEGACY_MAX_MESSAGE_SIZE`]. Both sides say their version in the
/// [`PROTOCOL_HEADER`] of the WebSocket handshake; a side that says nothing
/// speaks version 1.
pub const PROTOCOL_VERSION: u32 = 2;

/// The header of the WebSocket handshake that holds the [`PROTOCOL_VERSION`].
pub const PROTOCOL_HEADER: &str = "moosicbox-tunnel-protocol";

/// The largest message that may go through the tunnel, in either direction.
/// A larger one ends the connection, so check before sending one.
pub const MAX_MESSAGE_SIZE: usize = 16 * 1024 * 1024;

/// The largest WebSocket message a remote client may send. Smaller than
/// [`MAX_MESSAGE_SIZE`], since it is wrapped before it goes through the tunnel.
pub const MAX_CLIENT_MESSAGE_SIZE: usize = 8 * 1024 * 1024;

/// The largest HTTP request body that may go through the tunnel. It still fits
/// in [`MAX_MESSAGE_SIZE`] once it is encoded as base64.
pub const MAX_BODY_SIZE: usize = 10 * 1024 * 1024;

/// The largest message a version 1 tunnel server can read.
pub const LEGACY_MAX_MESSAGE_SIZE: usize = 64 * 1024;

/// The protocol version in a [`PROTOCOL_HEADER`]: 1 when the other side sent
/// none, or none that can be read.
///
/// # Examples
///
/// ```
/// assert_eq!(moosicbox_tunnel::protocol_version(Some("2")), 2);
/// assert_eq!(moosicbox_tunnel::protocol_version(None), 1);
/// ```
#[must_use]
pub fn protocol_version(header: Option<&str>) -> u32 {
    header
        .and_then(|version| version.trim().parse().ok())
        .unwrap_or(1)
}

/// Prefix used to identify base64-encoded tunnel response strings.
#[cfg(feature = "base64")]
static BASE64_TUNNEL_RESPONSE_PREFIX: &str = "TUNNEL_RESPONSE:";

/// Encoding format for tunnel response data.
#[derive(Debug, Serialize, Deserialize, EnumString, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum TunnelEncoding {
    /// Binary encoding for raw bytes.
    Binary,
    /// Base64 encoding for text-safe transmission.
    #[cfg(feature = "base64")]
    Base64,
}

/// Response for a WebSocket tunnel request.
#[derive(Debug, Serialize, Deserialize)]
pub struct TunnelWsResponse {
    /// Unique identifier for the request.
    pub request_id: u64,
    /// Response body payload.
    pub body: Value,
    /// Connection IDs to exclude from receiving this response.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_connection_ids: Option<Vec<u64>>,
    /// Connection IDs to send this response to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_connection_ids: Option<Vec<u64>>,
}

/// Response packet from a tunnel HTTP request.
#[derive(Debug)]
pub struct TunnelResponse {
    /// Unique identifier for the request.
    pub request_id: u64,
    /// Packet sequence number (1-indexed).
    pub packet_id: u32,
    /// Whether this is the final packet for this request.
    pub last: bool,
    /// Whether the response was cut off here, so what came before isn't all
    /// of it. Nothing follows this packet.
    pub aborted: bool,
    /// Response body bytes.
    pub bytes: Bytes,
    /// HTTP status code (present in first packet only).
    pub status: Option<u16>,
    /// HTTP headers (present in first packet only).
    pub headers: Option<BTreeMap<String, String>>,
}

/// Request sent through the tunnel.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[serde(tag = "type")]
pub enum TunnelRequest {
    /// HTTP request.
    Http(TunnelHttpRequest),
    /// WebSocket request.
    Ws(TunnelWsRequest),
    /// Request to abort an in-progress request.
    Abort(TunnelAbortRequest),
    /// The number of remote WebSocket clients connected to the tunnel server
    /// for this sender changed.
    ///
    /// The tunnel server sends this to senders that connect with
    /// `clientCounts=true`: right after they connect, and again whenever one
    /// of their clients connects or disconnects, so the sender can skip
    /// WebSocket events when nobody would receive them. Senders that don't ask
    /// never get it, since older ones can't read it.
    ClientCount(TunnelClientCount),
}

/// HTTP request sent through the tunnel.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TunnelHttpRequest {
    /// Unique identifier for the request.
    pub request_id: u64,
    /// HTTP method.
    pub method: Method,
    /// Request path.
    pub path: String,
    /// Query parameters, decoded. A repeated parameter only has one value here.
    pub query: Value,
    /// The query exactly as the client sent it, without the `?`. Missing from
    /// tunnel servers that speak protocol version 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_string: Option<String>,
    /// Request body payload, for senders that speak protocol version 1. They
    /// can only take JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    /// The request body exactly as the client sent it. Base64 on the wire.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "base64_bytes"
    )]
    pub body: Option<Bytes>,
    /// HTTP headers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<Value>,
    /// Encoding format for the response.
    pub encoding: TunnelEncoding,
    /// Profile identifier for the request.
    pub profile: Option<String>,
}

/// Bytes as a base64 string, since JSON can't hold them.
mod base64_bytes {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use bytes::Bytes;
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    #[allow(clippy::ref_option)]
    pub fn serialize<S: Serializer>(
        bytes: &Option<Bytes>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(bytes) => serializer.serialize_some(&STANDARD.encode(bytes)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Bytes>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|text| STANDARD.decode(text).map(Bytes::from))
            .transpose()
            .map_err(D::Error::custom)
    }
}

/// WebSocket request sent through the tunnel.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TunnelWsRequest {
    /// WebSocket connection identifier.
    pub conn_id: u64,
    /// Unique identifier for the request.
    pub request_id: u64,
    /// Request body payload.
    pub body: Value,
    /// Connection identifier from the original request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<Value>,
    /// Profile identifier for the request.
    pub profile: Option<String>,
}

/// Request to abort an in-progress tunnel request.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TunnelAbortRequest {
    /// Unique identifier for the request to abort.
    pub request_id: u64,
}

/// The number of remote WebSocket clients connected for a sender.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub struct TunnelClientCount {
    /// How many clients are connected.
    pub count: u64,
}

impl TunnelClientCount {
    /// Reads a client count out of a text message from the tunnel server.
    ///
    /// Returns `None` when the message is anything other than a
    /// [`TunnelRequest::ClientCount`].
    ///
    /// # Examples
    ///
    /// ```
    /// use moosicbox_tunnel::TunnelClientCount;
    ///
    /// let count = TunnelClientCount::from_message(r#"{"type":"CLIENT_COUNT","count":2}"#);
    /// assert_eq!(count, Some(TunnelClientCount { count: 2 }));
    ///
    /// assert_eq!(TunnelClientCount::from_message(r#"{"type":"ABORT","request_id":1}"#), None);
    /// ```
    #[must_use]
    pub fn from_message(text: &str) -> Option<Self> {
        // Cheap check first so ordinary requests aren't parsed twice.
        if !text.contains("CLIENT_COUNT") {
            return None;
        }
        match serde_json::from_str(text) {
            Ok(TunnelRequest::ClientCount(count)) => Some(count),
            _ => None,
        }
    }
}

/// Marks a binary response packet as the last one.
pub const PACKET_LAST: u8 = 1;

/// Marks a binary response packet as the point where the response was cut off.
/// Version 1 tunnel servers take it for a packet that isn't the last one.
pub const PACKET_ABORTED: u8 = 2;

/// Length of the request id that starts every binary tunnel frame.
const BINARY_REQUEST_ID_LEN: usize = std::mem::size_of::<u64>();

/// Request id that marks a binary frame as a WebSocket message rather than an
/// HTTP response packet. Text WebSocket messages use the same id.
pub const WS_MESSAGE_REQUEST_ID: u64 = 0;

/// Who a [`TunnelWsBinaryMessage`] is addressed to.
#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq, Eq)]
struct TunnelWsBinaryHeader {
    #[serde(skip_serializing_if = "Option::is_none")]
    exclude_connection_ids: Option<Vec<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to_connection_ids: Option<Vec<u64>>,
}

/// A binary WebSocket message sent from a sender, through the tunnel server,
/// to the remote WebSocket clients.
///
/// On the wire it is a binary frame laid out as:
///
/// * the request id [`WS_MESSAGE_REQUEST_ID`] (8 bytes, big endian), which
///   tells it apart from HTTP response packets
/// * the length of the routing header (4 bytes, big endian)
/// * the routing header as JSON
/// * the message bytes
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelWsBinaryMessage {
    /// Connection IDs that should not receive this message.
    pub exclude_connection_ids: Option<Vec<u64>>,
    /// Connection IDs that should receive this message. Every client gets it
    /// when this is `None`.
    pub to_connection_ids: Option<Vec<u64>>,
    /// The message bytes.
    pub bytes: Bytes,
}

impl TunnelWsBinaryMessage {
    /// Whether a binary tunnel frame holds a WebSocket message rather than an
    /// HTTP response packet.
    #[must_use]
    pub fn is_ws_message(frame: &[u8]) -> bool {
        frame.len() >= BINARY_REQUEST_ID_LEN
            && frame[..BINARY_REQUEST_ID_LEN] == WS_MESSAGE_REQUEST_ID.to_be_bytes()
    }

    /// Encodes this message as a binary tunnel frame.
    ///
    /// # Errors
    ///
    /// * Returns [`serde_json::Error`] if the routing header fails to serialize
    ///
    /// # Panics
    ///
    /// * Panics if the routing header is larger than `u32::MAX` bytes
    pub fn to_frame(&self) -> Result<Bytes, serde_json::Error> {
        let header = serde_json::to_vec(&TunnelWsBinaryHeader {
            exclude_connection_ids: self.exclude_connection_ids.clone(),
            to_connection_ids: self.to_connection_ids.clone(),
        })?;
        let header_len = u32::try_from(header.len()).expect("routing header too large");

        let mut frame =
            Vec::with_capacity(BINARY_REQUEST_ID_LEN + 4 + header.len() + self.bytes.len());
        frame.extend_from_slice(&WS_MESSAGE_REQUEST_ID.to_be_bytes());
        frame.extend_from_slice(&header_len.to_be_bytes());
        frame.extend_from_slice(&header);
        frame.extend_from_slice(&self.bytes);

        Ok(Bytes::from(frame))
    }
}

/// Errors that can occur when decoding a [`TunnelWsBinaryMessage`].
#[derive(Debug, Error)]
pub enum TunnelWsBinaryMessageError {
    /// The frame doesn't start with [`WS_MESSAGE_REQUEST_ID`].
    #[error("Not a binary WebSocket message")]
    NotWsMessage,
    /// The frame ended before the routing header did.
    #[error("Binary WebSocket message is truncated")]
    Truncated,
    /// The routing header isn't valid JSON.
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
}

impl TryFrom<Bytes> for TunnelWsBinaryMessage {
    type Error = TunnelWsBinaryMessageError;

    /// Decodes a binary tunnel frame made by [`TunnelWsBinaryMessage::to_frame`].
    ///
    /// # Errors
    ///
    /// * Returns [`TunnelWsBinaryMessageError::NotWsMessage`] if the frame is an HTTP response packet
    /// * Returns [`TunnelWsBinaryMessageError::Truncated`] if the frame is cut short
    /// * Returns [`TunnelWsBinaryMessageError::Serde`] if the routing header isn't valid JSON
    fn try_from(frame: Bytes) -> Result<Self, Self::Error> {
        if !Self::is_ws_message(&frame) {
            return Err(TunnelWsBinaryMessageError::NotWsMessage);
        }
        let header_start = BINARY_REQUEST_ID_LEN + 4;
        let len_bytes = frame
            .get(BINARY_REQUEST_ID_LEN..header_start)
            .ok_or(TunnelWsBinaryMessageError::Truncated)?;
        let header_len = u32::from_be_bytes(
            len_bytes
                .try_into()
                .map_err(|_| TunnelWsBinaryMessageError::Truncated)?,
        ) as usize;
        let header_end = header_start
            .checked_add(header_len)
            .filter(|end| *end <= frame.len())
            .ok_or(TunnelWsBinaryMessageError::Truncated)?;
        let header: TunnelWsBinaryHeader =
            serde_json::from_slice(&frame[header_start..header_end])?;

        Ok(Self {
            exclude_connection_ids: header.exclude_connection_ids,
            to_connection_ids: header.to_connection_ids,
            bytes: frame.slice(header_end..),
        })
    }
}

/// Errors that can occur when converting bytes to a tunnel response.
#[derive(Debug, Error)]
pub enum TryFromBytesError {
    /// The frame is shorter than the fixed packet header.
    #[error("Tunnel response is truncated")]
    Truncated,
    /// Failed to convert byte slice to array.
    #[error(transparent)]
    TryFromSlice(#[from] std::array::TryFromSliceError),
    /// Failed to deserialize JSON data.
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
}

impl TryFrom<Bytes> for TunnelResponse {
    type Error = TryFromBytesError;

    /// Converts binary bytes to a tunnel response.
    ///
    /// # Errors
    ///
    /// * Returns [`TryFromBytesError::Truncated`] if the bytes are shorter than the packet header
    /// * Returns [`TryFromBytesError::TryFromSlice`] if byte conversion fails
    /// * Returns [`TryFromBytesError::Serde`] if JSON deserialization fails
    ///
    /// # Examples
    ///
    /// ```
    /// use bytes::Bytes;
    /// use moosicbox_tunnel::TunnelResponse;
    ///
    /// let bytes = Bytes::from(vec![
    ///     0, 0, 0, 0, 0, 0, 0, 1, // request_id = 1
    ///     0, 0, 0, 2, // packet_id = 2
    ///     1, // last = true
    ///     b'o', b'k',
    /// ]);
    ///
    /// let response = TunnelResponse::try_from(bytes).expect("valid tunnel response");
    /// assert_eq!(response.request_id, 1);
    /// assert_eq!(response.packet_id, 2);
    /// assert!(response.last);
    /// assert_eq!(response.bytes.as_ref(), b"ok");
    /// ```
    fn try_from(bytes: Bytes) -> Result<Self, Self::Error> {
        if bytes.len() < 13 {
            return Err(TryFromBytesError::Truncated);
        }
        let mut data = bytes.slice(13..);
        let request_id = u64::from_be_bytes(bytes[..8].try_into()?);
        let packet_id = u32::from_be_bytes(bytes[8..12].try_into()?);
        let last = bytes[12] == PACKET_LAST;
        let aborted = bytes[12] == PACKET_ABORTED;
        let (status, headers) = if packet_id == 1 {
            if data.len() < 6 {
                return Err(TryFromBytesError::Truncated);
            }
            let status = u16::from_be_bytes(data[..2].try_into()?);
            data = data.slice(2..);
            let len = u32::from_be_bytes(data[..4].try_into()?) as usize;
            if data.len() < 4 + len {
                return Err(TryFromBytesError::Truncated);
            }
            let headers_bytes = &data.slice(4..(4 + len));
            data = data.slice((4 + len)..);
            (Some(status), Some(serde_json::from_slice(headers_bytes)?))
        } else {
            (None, None)
        };

        Ok(Self {
            request_id,
            packet_id,
            last,
            aborted,
            bytes: data,
            status,
            headers,
        })
    }
}

/// Errors that can occur when decoding base64-encoded tunnel responses.
#[cfg(feature = "base64")]
#[derive(Debug, Error)]
pub enum Base64DecodeError {
    /// Invalid content format.
    #[error("Invalid Content: {0:?}")]
    InvalidContent(String),
    /// Failed to decode base64 data.
    #[error(transparent)]
    Decode(#[from] base64::DecodeError),
}

#[cfg(feature = "base64")]
impl core::str::FromStr for TunnelResponse {
    type Err = Base64DecodeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.try_into()
    }
}

#[cfg(feature = "base64")]
impl TryFrom<&str> for TunnelResponse {
    type Error = Base64DecodeError;

    /// Converts a base64-encoded string to a tunnel response.
    ///
    /// # Errors
    ///
    /// * Returns [`Base64DecodeError::InvalidContent`] if the string format is invalid
    /// * Returns [`Base64DecodeError::Decode`] if base64 decoding fails
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use moosicbox_tunnel::TunnelResponse;
    ///
    /// let encoded = "TUNNEL_RESPONSE:1|2|1b2s=";
    /// let response = TunnelResponse::try_from(encoded).expect("valid encoded response");
    /// assert_eq!(response.request_id, 1);
    /// assert_eq!(response.packet_id, 2);
    /// assert!(response.last);
    /// assert_eq!(response.bytes.as_ref(), b"ok");
    /// ```
    fn try_from(base64: &str) -> Result<Self, Self::Error> {
        use base64::{Engine, engine::general_purpose};

        let payload = base64
            .strip_prefix(BASE64_TUNNEL_RESPONSE_PREFIX)
            .ok_or_else(|| {
                Base64DecodeError::InvalidContent("Invalid TunnelRequest base64 data string".into())
            })?;

        let (request_id_part, payload) = payload.split_once('|').ok_or_else(|| {
            Base64DecodeError::InvalidContent("Missing request_id. Expected '|' delimiter".into())
        })?;
        let request_id = request_id_part.parse::<u64>().map_err(|error| {
            Base64DecodeError::InvalidContent(format!(
                "Invalid request_id '{request_id_part}': {error}"
            ))
        })?;

        let (packet_id_part, payload) = payload.split_once('|').ok_or_else(|| {
            Base64DecodeError::InvalidContent("Missing packet_id. Expected '|' delimiter".into())
        })?;
        let packet_id = packet_id_part.parse::<u32>().map_err(|error| {
            Base64DecodeError::InvalidContent(format!(
                "Invalid packet_id '{packet_id_part}': {error}"
            ))
        })?;

        let mut chars = payload.chars();
        let Some(last_char) = chars.next() else {
            return Err(Base64DecodeError::InvalidContent(
                "Missing last flag (expected 0 or 1)".into(),
            ));
        };
        let last = match last_char {
            '0' => false,
            '1' => true,
            _ => {
                return Err(Base64DecodeError::InvalidContent(format!(
                    "Invalid last flag '{last_char}' (expected 0 or 1)"
                )));
            }
        };

        let mut payload = chars.as_str();

        let (status, headers) = if packet_id == 1 {
            if payload.len() < 3 {
                return Err(Base64DecodeError::InvalidContent(
                    "Missing status code for packet_id=1".into(),
                ));
            }

            let status = payload[..3].parse::<u16>().map_err(|error| {
                Base64DecodeError::InvalidContent(format!(
                    "Invalid status code '{}' for packet_id=1: {error}",
                    &payload[..3]
                ))
            })?;
            payload = &payload[3..];
            payload = payload.strip_prefix('|').unwrap_or(payload);

            let (headers_json, remaining) = parse_json_object_prefix(payload)?;
            payload = remaining.strip_prefix('|').unwrap_or(remaining);

            let headers = serde_json::from_str(headers_json).map_err(|error| {
                Base64DecodeError::InvalidContent(format!(
                    "Invalid headers JSON for packet_id=1: {error}"
                ))
            })?;
            (Some(status), Some(headers))
        } else {
            (None, None)
        };

        let bytes = Bytes::from(general_purpose::STANDARD.decode(payload)?);

        Ok(Self {
            request_id,
            packet_id,
            last,
            aborted: false,
            bytes,
            status,
            headers,
        })
    }
}

#[cfg(feature = "base64")]
fn parse_json_object_prefix(payload: &str) -> Result<(&str, &str), Base64DecodeError> {
    let payload = payload.trim_start();
    if !payload.starts_with('{') {
        return Err(Base64DecodeError::InvalidContent(
            "Missing headers JSON object for packet_id=1".into(),
        ));
    }

    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (index, ch) in payload.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }

        if ch == '\\' && in_string {
            escaped = true;
            continue;
        }

        if ch == '"' {
            in_string = !in_string;
            continue;
        }

        if in_string {
            continue;
        }

        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                let end = index + ch.len_utf8();
                return Ok((&payload[..end], &payload[end..]));
            }
        }
    }

    Err(Base64DecodeError::InvalidContent(
        "Missing closing brace for headers JSON object".into(),
    ))
}

#[cfg(feature = "base64")]
impl TryFrom<String> for TunnelResponse {
    type Error = Base64DecodeError;

    /// Converts a base64-encoded string to a tunnel response.
    ///
    /// # Errors
    ///
    /// * Returns [`Base64DecodeError::InvalidContent`] if the string format is invalid
    /// * Returns [`Base64DecodeError::Decode`] if base64 decoding fails
    ///
    /// # Examples
    ///
    /// ```
    /// use moosicbox_tunnel::TunnelResponse;
    ///
    /// let encoded = String::from("TUNNEL_RESPONSE:1|2|1b2s=");
    /// let response = TunnelResponse::try_from(encoded).expect("valid encoded response");
    /// assert_eq!(response.request_id, 1);
    /// assert_eq!(response.packet_id, 2);
    /// assert!(response.last);
    /// assert_eq!(response.bytes.as_ref(), b"ok");
    /// ```
    fn try_from(base64: String) -> Result<Self, Self::Error> {
        base64.as_str().try_into()
    }
}

/// Errors that can occur when streaming tunnel responses.
#[derive(Debug, Error)]
pub enum TunnelStreamError {
    /// Stream was aborted before completion.
    #[error("TunnelStream aborted")]
    Aborted,
    /// Stream reached end without completing.
    #[error("TunnelStream end of stream")]
    EndOfStream,
    /// Nothing came for too long.
    #[error("TunnelStream timed out")]
    TimedOut,
}

/// Called with the request ID, and whether the whole response was read.
type OnEnd = Box<dyn FnOnce(u64, bool) + Send>;

/// Stream of tunnel response packets.
///
/// Implements [`Stream`] to provide ordered response packets for a tunnel request.
/// Handles out-of-order packet delivery and tracks performance metrics.
///
/// It only ends without an error after the packet marked as the last one, so
/// a response that was cut off never looks complete.
pub struct TunnelStream {
    start: SystemTime,
    request_id: u64,
    time_to_first_byte: Option<SystemTime>,
    packet_count: u32,
    byte_count: usize,
    done: bool,
    end_of_stream: bool,
    rx: Receiver<TunnelResponse>,
    on_end: Option<OnEnd>,
    /// Packets that came before the ones they follow.
    packet_queue: BTreeMap<u32, TunnelResponse>,
    abort_token: CancellationToken,
}

impl TunnelStream {
    /// Creates a new tunnel stream.
    ///
    /// # Arguments
    ///
    /// * `request_id` - Unique identifier for the request
    /// * `rx` - Channel receiver for incoming response packets
    /// * `abort_token` - Token to signal stream cancellation
    /// * `on_end` - Called once, when the stream completes or is dropped, with
    ///   the request ID and whether the whole response was read
    ///
    /// # Examples
    ///
    /// ```
    /// use moosicbox_tunnel::{TunnelResponse, TunnelStream};
    /// use switchy_async::sync::mpsc;
    /// use switchy_async::util::CancellationToken;
    ///
    /// let (_tx, rx) = mpsc::unbounded::<TunnelResponse>();
    /// let abort_token = CancellationToken::new();
    /// let _stream = TunnelStream::new(42, rx, abort_token, |request_id, completed| {
    ///     println!("Request {request_id} ended, completed={completed}");
    /// });
    /// ```
    #[must_use]
    pub fn new(
        request_id: u64,
        rx: Receiver<TunnelResponse>,
        abort_token: CancellationToken,
        on_end: impl FnOnce(u64, bool) + Send + 'static,
    ) -> Self {
        Self {
            start: switchy_time::now(),
            request_id,
            time_to_first_byte: None,
            packet_count: 0,
            byte_count: 0,
            done: false,
            end_of_stream: false,
            rx,
            on_end: Some(Box::new(on_end)),
            packet_queue: BTreeMap::new(),
            abort_token,
        }
    }

    /// Hands out the packet that comes next, and keeps the metrics.
    fn deliver(&mut self, response: TunnelResponse) -> Result<Bytes, TunnelStreamError> {
        if response.aborted {
            log::debug!(
                "deliver: Response was cut off for request_id={} after {} packets",
                self.request_id,
                self.packet_count,
            );
            self.end_of_stream = true;
            self.end(false);
            return Err(TunnelStreamError::Aborted);
        }

        if self.time_to_first_byte.is_none() {
            self.time_to_first_byte = Some(switchy_time::now());
        }

        self.packet_count += 1;
        self.byte_count += response.bytes.len();

        log::trace!(
            "deliver: request_id={} packet_count={} {} bytes last={}",
            self.request_id,
            self.packet_count,
            response.bytes.len(),
            response.last,
        );

        if response.last {
            self.done = true;
            self.log_metrics();
            self.end(true);
        }

        Ok(response.bytes)
    }

    fn log_metrics(&self) {
        let millis_until = |time: SystemTime| {
            time.duration_since(self.start)
                .unwrap_or_default()
                .as_millis()
        };
        log::debug!(
            "Received {} bytes in {} packet{} for request_id={} (took {}ms total, {}ms to first byte)",
            self.byte_count,
            self.packet_count,
            if self.packet_count == 1 { "" } else { "s" },
            self.request_id,
            millis_until(switchy_time::now()),
            self.time_to_first_byte.map_or(0, millis_until),
        );
    }

    /// Calls `on_end`, unless it was called before.
    fn end(&mut self, completed: bool) {
        if let Some(on_end) = self.on_end.take() {
            on_end(self.request_id, completed);
        }
    }
}

impl Drop for TunnelStream {
    fn drop(&mut self) {
        self.end(false);
    }
}

impl Stream for TunnelStream {
    type Item = Result<Bytes, TunnelStreamError>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Self::Item>> {
        let stream = &mut *self;

        loop {
            if stream.done {
                return Poll::Ready(None);
            }
            if stream.end_of_stream {
                return Poll::Ready(Some(Err(TunnelStreamError::EndOfStream)));
            }
            if stream.abort_token.is_cancelled() {
                log::debug!(
                    "poll_next: Stream is cancelled for request_id={}",
                    stream.request_id
                );
                return Poll::Ready(Some(Err(TunnelStreamError::Aborted)));
            }

            let next = stream.packet_count + 1;
            if let Some(response) = stream.packet_queue.remove(&next) {
                return Poll::Ready(Some(stream.deliver(response)));
            }

            match stream.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    log::debug!(
                        "poll_next: Response ended early for request_id={} after {} packets",
                        stream.request_id,
                        stream.packet_count,
                    );
                    stream.end_of_stream = true;
                    stream.end(false);
                }
                Poll::Ready(Some(response)) if response.packet_id < next => {
                    log::warn!(
                        "poll_next: Ignoring repeated packet_id={} for request_id={}",
                        response.packet_id,
                        stream.request_id,
                    );
                }
                Poll::Ready(Some(response)) => {
                    stream.packet_queue.insert(response.packet_id, response);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt as _;
    use std::collections::BTreeMap;

    /// Helper function to create test binary bytes for `TunnelResponse`
    fn create_binary_response(
        request_id: u64,
        packet_id: u32,
        last: bool,
        status: Option<u16>,
        headers: Option<BTreeMap<String, String>>,
        body: &[u8],
    ) -> Bytes {
        let mut data = Vec::new();

        // Request ID (8 bytes)
        data.extend_from_slice(&request_id.to_be_bytes());

        // Packet ID (4 bytes)
        data.extend_from_slice(&packet_id.to_be_bytes());

        // Last flag (1 byte)
        data.push(u8::from(last));

        // If first packet, add status and headers
        if packet_id == 1 {
            let status = status.expect("First packet must have status");
            data.extend_from_slice(&status.to_be_bytes());

            let headers = headers.expect("First packet must have headers");
            let headers_json = serde_json::to_vec(&headers).unwrap();
            let headers_len = u32::try_from(headers_json.len()).unwrap();
            data.extend_from_slice(&headers_len.to_be_bytes());
            data.extend_from_slice(&headers_json);
        }

        // Body
        data.extend_from_slice(body);

        Bytes::from(data)
    }

    #[test_log::test]
    fn test_tunnel_response_from_bytes_first_packet() {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());
        headers.insert("x-custom".to_string(), "test-value".to_string());

        let body = b"test response body";
        let bytes = create_binary_response(12345, 1, false, Some(200), Some(headers.clone()), body);

        let response = TunnelResponse::try_from(bytes).unwrap();

        assert_eq!(response.request_id, 12345);
        assert_eq!(response.packet_id, 1);
        assert!(!response.last);
        assert_eq!(response.status, Some(200));
        assert_eq!(response.headers, Some(headers));
        assert_eq!(response.bytes.as_ref(), body);
    }

    #[test_log::test]
    fn test_tunnel_response_from_bytes_subsequent_packet() {
        let body = b"more data";
        let bytes = create_binary_response(12345, 2, false, None, None, body);

        let response = TunnelResponse::try_from(bytes).unwrap();

        assert_eq!(response.request_id, 12345);
        assert_eq!(response.packet_id, 2);
        assert!(!response.last);
        assert_eq!(response.status, None);
        assert_eq!(response.headers, None);
        assert_eq!(response.bytes.as_ref(), body);
    }

    #[test_log::test]
    fn test_tunnel_response_from_bytes_final_packet() {
        let body = b"final chunk";
        let bytes = create_binary_response(12345, 3, true, None, None, body);

        let response = TunnelResponse::try_from(bytes).unwrap();

        assert_eq!(response.request_id, 12345);
        assert_eq!(response.packet_id, 3);
        assert!(response.last);
        assert_eq!(response.status, None);
        assert_eq!(response.headers, None);
        assert_eq!(response.bytes.as_ref(), body);
    }

    #[test_log::test]
    fn test_tunnel_response_from_bytes_empty_body() {
        let headers = BTreeMap::new();
        let bytes = create_binary_response(999, 1, true, Some(204), Some(headers.clone()), &[]);

        let response = TunnelResponse::try_from(bytes).unwrap();

        assert_eq!(response.request_id, 999);
        assert_eq!(response.packet_id, 1);
        assert!(response.last);
        assert_eq!(response.status, Some(204));
        assert_eq!(response.headers, Some(headers));
        assert!(response.bytes.is_empty());
    }

    #[test_log::test]
    fn test_tunnel_response_from_bytes_large_headers() {
        let mut headers = BTreeMap::new();
        for i in 0..50 {
            headers.insert(format!("header-{i}"), format!("value-{i}"));
        }

        let body = b"body";
        let bytes = create_binary_response(7777, 1, false, Some(200), Some(headers.clone()), body);

        let response = TunnelResponse::try_from(bytes).unwrap();

        assert_eq!(response.request_id, 7777);
        assert_eq!(response.headers, Some(headers));
        assert_eq!(response.bytes.as_ref(), body);
    }

    #[test_log::test]
    fn test_tunnel_response_from_bytes_too_short() {
        // Less than 13 bytes minimum
        let bytes = Bytes::from(vec![1, 2, 3, 4, 5]);
        assert!(matches!(
            TunnelResponse::try_from(bytes),
            Err(TryFromBytesError::Truncated)
        ));
    }

    #[test_log::test]
    fn test_tunnel_response_from_bytes_error_invalid_json_headers() {
        let mut data = Vec::new();
        data.extend_from_slice(&123_u64.to_be_bytes()); // request_id
        data.extend_from_slice(&1_u32.to_be_bytes()); // packet_id
        data.push(0); // last = false
        data.extend_from_slice(&200_u16.to_be_bytes()); // status
        data.extend_from_slice(&5_u32.to_be_bytes()); // headers length
        data.extend_from_slice(b"{bad}"); // invalid JSON

        let bytes = Bytes::from(data);
        let result = TunnelResponse::try_from(bytes);

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), TryFromBytesError::Serde(_)));
    }

    #[cfg(feature = "base64")]
    #[test_log::test]
    fn test_tunnel_response_from_base64_missing_prefix() {
        let result = TunnelResponse::try_from("12345|1|0200{}|dGVzdA==");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            Base64DecodeError::InvalidContent(_)
        ));
    }

    #[cfg(feature = "base64")]
    #[test_log::test]
    fn test_tunnel_response_from_base64_missing_request_id_delimiter() {
        let invalid = format!("{BASE64_TUNNEL_RESPONSE_PREFIX}12345");
        let result = TunnelResponse::try_from(invalid.as_str());
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            Base64DecodeError::InvalidContent(_)
        ));
    }

    #[cfg(feature = "base64")]
    #[test_log::test]
    fn test_tunnel_response_from_base64_missing_packet_id_delimiter() {
        let invalid = format!("{BASE64_TUNNEL_RESPONSE_PREFIX}12345|1");
        let result = TunnelResponse::try_from(invalid.as_str());
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            Base64DecodeError::InvalidContent(_)
        ));
    }

    #[test_log::test]
    fn test_tunnel_request_http_serialization() {
        let request = TunnelRequest::Http(TunnelHttpRequest {
            request_id: 123,
            method: Method::Get,
            path: "/api/test".to_string(),
            query: serde_json::json!({"foo": "bar"}),
            query_string: None,
            payload: Some(serde_json::json!({"data": "value"})),
            body: None,
            headers: Some(serde_json::json!({"Authorization": "Bearer token"})),
            encoding: TunnelEncoding::Binary,
            profile: Some("test-profile".to_string()),
        });

        let json = serde_json::to_string(&request).unwrap();
        let deserialized: TunnelRequest = serde_json::from_str(&json).unwrap();

        match deserialized {
            TunnelRequest::Http(req) => {
                assert_eq!(req.request_id, 123);
                assert_eq!(req.method, Method::Get);
                assert_eq!(req.path, "/api/test");
                assert_eq!(req.encoding, TunnelEncoding::Binary);
            }
            _ => panic!("Expected HTTP request"),
        }
    }

    #[test_log::test]
    fn test_tunnel_request_ws_serialization() {
        let request = TunnelRequest::Ws(TunnelWsRequest {
            conn_id: 456,
            request_id: 789,
            body: serde_json::json!({"message": "hello"}),
            connection_id: Some(serde_json::json!(42)),
            profile: None,
        });

        let json = serde_json::to_string(&request).unwrap();
        let deserialized: TunnelRequest = serde_json::from_str(&json).unwrap();

        match deserialized {
            TunnelRequest::Ws(req) => {
                assert_eq!(req.conn_id, 456);
                assert_eq!(req.request_id, 789);
                assert_eq!(req.body, serde_json::json!({"message": "hello"}));
            }
            _ => panic!("Expected WS request"),
        }
    }

    #[test_log::test]
    fn test_tunnel_request_abort_serialization() {
        let request = TunnelRequest::Abort(TunnelAbortRequest { request_id: 999 });

        let json = serde_json::to_string(&request).unwrap();
        let deserialized: TunnelRequest = serde_json::from_str(&json).unwrap();

        match deserialized {
            TunnelRequest::Abort(req) => {
                assert_eq!(req.request_id, 999);
            }
            _ => panic!("Expected Abort request"),
        }
    }

    #[test_log::test]
    fn test_tunnel_ws_response_serialization() {
        let response = TunnelWsResponse {
            request_id: 123,
            body: serde_json::json!({"status": "ok"}),
            exclude_connection_ids: Some(vec![1, 2, 3]),
            to_connection_ids: Some(vec![4, 5, 6]),
        };

        let json = serde_json::to_string(&response).unwrap();
        let deserialized: TunnelWsResponse = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.request_id, 123);
        assert_eq!(deserialized.exclude_connection_ids, Some(vec![1, 2, 3]));
        assert_eq!(deserialized.to_connection_ids, Some(vec![4, 5, 6]));
    }

    #[test_log::test]
    fn test_tunnel_ws_response_optional_fields_omitted() {
        let response = TunnelWsResponse {
            request_id: 456,
            body: serde_json::json!({"data": "test"}),
            exclude_connection_ids: None,
            to_connection_ids: None,
        };

        let json = serde_json::to_string(&response).unwrap();

        // Verify that None fields are not serialized
        assert!(!json.contains("exclude_connection_ids"));
        assert!(!json.contains("to_connection_ids"));

        let deserialized: TunnelWsResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.request_id, 456);
        assert_eq!(deserialized.exclude_connection_ids, None);
        assert_eq!(deserialized.to_connection_ids, None);
    }

    #[test_log::test]
    fn test_tunnel_encoding_serialization() {
        let binary = TunnelEncoding::Binary;
        let json = serde_json::to_string(&binary).unwrap();
        assert_eq!(json, "\"BINARY\"");

        let deserialized: TunnelEncoding = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, TunnelEncoding::Binary);
    }

    #[cfg(feature = "base64")]
    #[test_log::test]
    fn test_tunnel_encoding_base64_serialization() {
        let base64 = TunnelEncoding::Base64;
        let json = serde_json::to_string(&base64).unwrap();
        assert_eq!(json, "\"BASE64\"");

        let deserialized: TunnelEncoding = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, TunnelEncoding::Base64);
    }

    #[test_log::test]
    fn test_tunnel_http_request_optional_fields() {
        let request = TunnelHttpRequest {
            request_id: 1,
            method: Method::Post,
            path: "/test".to_string(),
            query: serde_json::json!({}),
            query_string: None,
            payload: None,
            body: None,
            headers: None,
            encoding: TunnelEncoding::Binary,
            profile: None,
        };

        let json = serde_json::to_string(&request).unwrap();

        // Verify optional fields are omitted when None
        assert!(!json.contains("payload"));
        assert!(!json.contains("headers"));

        let deserialized: TunnelHttpRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.payload, None);
        assert_eq!(deserialized.headers, None);
        assert_eq!(deserialized.profile, None);
    }

    #[test_log::test]
    fn test_tunnel_request_tagged_enum_format() {
        let http_request = TunnelRequest::Http(TunnelHttpRequest {
            request_id: 1,
            method: Method::Get,
            path: "/".to_string(),
            query: serde_json::json!({}),
            query_string: None,
            payload: None,
            body: None,
            headers: None,
            encoding: TunnelEncoding::Binary,
            profile: None,
        });

        let json = serde_json::to_string(&http_request).unwrap();

        // Verify SCREAMING_SNAKE_CASE and tag format
        assert!(json.contains("\"type\":\"HTTP\""));

        let ws_request = TunnelRequest::Ws(TunnelWsRequest {
            conn_id: 1,
            request_id: 2,
            body: serde_json::json!({}),
            connection_id: None,
            profile: None,
        });

        let json = serde_json::to_string(&ws_request).unwrap();
        assert!(json.contains("\"type\":\"WS\""));

        let abort_request = TunnelRequest::Abort(TunnelAbortRequest { request_id: 3 });
        let json = serde_json::to_string(&abort_request).unwrap();
        assert!(json.contains("\"type\":\"ABORT\""));
    }

    /// Helper to create a `TunnelResponse` directly for stream tests
    fn create_tunnel_response(
        request_id: u64,
        packet_id: u32,
        last: bool,
        body: &[u8],
    ) -> TunnelResponse {
        TunnelResponse {
            request_id,
            packet_id,
            last,
            aborted: false,
            bytes: Bytes::from(body.to_vec()),
            status: if packet_id == 1 { Some(200) } else { None },
            headers: if packet_id == 1 {
                Some(BTreeMap::new())
            } else {
                None
            },
        }
    }

    /// Dummy `on_end` callback for tests
    const fn noop_on_end(_request_id: u64, _completed: bool) {}

    #[test_log::test(switchy_async::test)]
    async fn test_tunnel_stream_single_packet_first_and_last() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let abort_token = CancellationToken::new();

        let mut stream = TunnelStream::new(123, rx, abort_token, noop_on_end);

        // Send single packet that is both first and last
        tx.send(create_tunnel_response(123, 1, true, b"complete response"))
            .unwrap();

        // Should receive the bytes
        let result = stream.next().await;
        assert!(result.is_some());
        let bytes = result.unwrap().unwrap();
        assert_eq!(bytes.as_ref(), b"complete response");

        // Stream should end after the final packet
        let result = stream.next().await;
        assert!(result.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_tunnel_stream_in_order_packets() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let abort_token = CancellationToken::new();

        let mut stream = TunnelStream::new(456, rx, abort_token, noop_on_end);

        // Send packets in order
        tx.send(create_tunnel_response(456, 1, false, b"packet1"))
            .unwrap();
        tx.send(create_tunnel_response(456, 2, false, b"packet2"))
            .unwrap();
        tx.send(create_tunnel_response(456, 3, true, b"packet3"))
            .unwrap();

        // Receive all packets
        let bytes1 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes1.as_ref(), b"packet1");

        let bytes2 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes2.as_ref(), b"packet2");

        let bytes3 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes3.as_ref(), b"packet3");

        // Stream should end
        let result = stream.next().await;
        assert!(result.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_tunnel_stream_out_of_order_packets() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let abort_token = CancellationToken::new();

        let mut stream = TunnelStream::new(789, rx, abort_token, noop_on_end);

        // Send packet 2 and 3 first (out of order), then packet 1
        tx.send(create_tunnel_response(789, 2, false, b"packet2"))
            .unwrap();
        tx.send(create_tunnel_response(789, 3, true, b"packet3"))
            .unwrap();
        tx.send(create_tunnel_response(789, 1, false, b"packet1"))
            .unwrap();

        // Should receive in correct order: 1, 2, 3
        let bytes1 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes1.as_ref(), b"packet1");

        let bytes2 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes2.as_ref(), b"packet2");

        let bytes3 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes3.as_ref(), b"packet3");

        // Stream should end
        let result = stream.next().await;
        assert!(result.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_tunnel_stream_abort_cancellation() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let abort_token = CancellationToken::new();

        let mut stream = TunnelStream::new(111, rx, abort_token.clone(), noop_on_end);

        // Send first packet
        tx.send(create_tunnel_response(111, 1, false, b"packet1"))
            .unwrap();

        // Receive first packet
        let bytes1 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes1.as_ref(), b"packet1");

        // Cancel the stream
        abort_token.cancel();

        // Next poll should return Aborted error
        let result = stream.next().await;
        assert!(result.is_some());
        let err = result.unwrap().unwrap_err();
        assert!(matches!(err, TunnelStreamError::Aborted));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_tunnel_stream_end_of_stream_before_completion() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let abort_token = CancellationToken::new();

        let mut stream = TunnelStream::new(222, rx, abort_token, noop_on_end);

        // Send first packet (not last)
        tx.send(create_tunnel_response(222, 1, false, b"packet1"))
            .unwrap();

        // Receive first packet
        let bytes1 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes1.as_ref(), b"packet1");

        // Close the channel without sending last packet
        drop(tx);

        // A response without its last packet was cut off
        let err = stream.next().await.unwrap().unwrap_err();
        assert!(matches!(err, TunnelStreamError::EndOfStream));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_tunnel_stream_queue_insertion_maintains_order() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let abort_token = CancellationToken::new();

        let mut stream = TunnelStream::new(333, rx, abort_token, noop_on_end);

        // Send packets in reverse order: 5, 4, 3, 2, 1
        // This tests that the queue maintains sorted order for packet IDs
        tx.send(create_tunnel_response(333, 5, true, b"packet5"))
            .unwrap();
        tx.send(create_tunnel_response(333, 4, false, b"packet4"))
            .unwrap();
        tx.send(create_tunnel_response(333, 3, false, b"packet3"))
            .unwrap();
        tx.send(create_tunnel_response(333, 2, false, b"packet2"))
            .unwrap();
        tx.send(create_tunnel_response(333, 1, false, b"packet1"))
            .unwrap();

        // Should receive in correct order: 1, 2, 3, 4, 5
        for i in 1..=5 {
            let bytes = stream.next().await.unwrap().unwrap();
            assert_eq!(bytes.as_ref(), format!("packet{i}").as_bytes());
        }

        // Stream should end
        let result = stream.next().await;
        assert!(result.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_tunnel_stream_empty_body_packets() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let abort_token = CancellationToken::new();

        let mut stream = TunnelStream::new(444, rx, abort_token, noop_on_end);

        // Send packets with empty bodies
        tx.send(create_tunnel_response(444, 1, false, b"")).unwrap();
        tx.send(create_tunnel_response(444, 2, true, b"")).unwrap();

        let bytes1 = stream.next().await.unwrap().unwrap();
        assert!(bytes1.is_empty());

        let bytes2 = stream.next().await.unwrap().unwrap();
        assert!(bytes2.is_empty());

        // Stream should end
        let result = stream.next().await;
        assert!(result.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_tunnel_stream_end_of_stream_with_queued_packets() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let abort_token = CancellationToken::new();

        let mut stream = TunnelStream::new(555, rx, abort_token, noop_on_end);

        // Send packets out of order: 2, 3, then close channel before sending 1
        tx.send(create_tunnel_response(555, 2, false, b"packet2"))
            .unwrap();
        tx.send(create_tunnel_response(555, 3, true, b"packet3"))
            .unwrap();

        // Close the channel without sending packet 1
        drop(tx);

        // Packet 1 never came, so the others can't be handed out
        let err = stream.next().await.unwrap().unwrap_err();
        assert!(matches!(err, TunnelStreamError::EndOfStream));
    }

    type Calls = std::sync::Arc<std::sync::Mutex<Vec<(u64, bool)>>>;

    /// An `on_end` callback, and what it was called with.
    fn recording_on_end() -> (impl FnOnce(u64, bool) + Send + 'static, Calls) {
        let calls = Calls::default();
        let on_end = {
            let calls = calls.clone();
            move |request_id, completed| calls.lock().unwrap().push((request_id, completed))
        };
        (on_end, calls)
    }

    #[test_log::test(switchy_async::test)]
    async fn stream_calls_on_end_once_when_it_completes() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let (on_end, calls) = recording_on_end();
        let mut stream = TunnelStream::new(1, rx, CancellationToken::new(), on_end);

        tx.send(create_tunnel_response(1, 1, true, b"all")).unwrap();
        assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), b"all");
        assert!(stream.next().await.is_none());
        drop(stream);

        assert_eq!(*calls.lock().unwrap(), vec![(1, true)]);
    }

    #[test_log::test(switchy_async::test)]
    async fn stream_calls_on_end_when_it_is_dropped_early() {
        let (_tx, rx) = switchy_async::sync::mpsc::unbounded();
        let (on_end, calls) = recording_on_end();
        drop(TunnelStream::new(2, rx, CancellationToken::new(), on_end));

        assert_eq!(*calls.lock().unwrap(), vec![(2, false)]);
    }

    #[test_log::test(switchy_async::test)]
    async fn stream_fails_where_the_response_was_cut_off() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let (on_end, calls) = recording_on_end();
        let mut stream = TunnelStream::new(3, rx, CancellationToken::new(), on_end);

        let mut cut = create_binary_response(3, 3, false, None, None, b"").to_vec();
        cut[12] = PACKET_ABORTED;
        // The packet that cuts the response off overtook one with data.
        tx.send(create_tunnel_response(3, 1, false, b"one"))
            .unwrap();
        tx.send(TunnelResponse::try_from(Bytes::from(cut)).unwrap())
            .unwrap();
        tx.send(create_tunnel_response(3, 2, false, b"two"))
            .unwrap();

        assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), b"one");
        assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), b"two");
        assert!(matches!(
            stream.next().await,
            Some(Err(TunnelStreamError::Aborted))
        ));
        drop(stream);
        assert_eq!(*calls.lock().unwrap(), vec![(3, false)]);
    }

    #[test_log::test]
    fn http_request_bodies_keep_every_byte() {
        let body = Bytes::from((0..=255).collect::<Vec<u8>>());
        let request = TunnelHttpRequest {
            request_id: 1,
            method: Method::Post,
            path: "/upload".to_string(),
            query: serde_json::json!({"a": "2"}),
            query_string: Some("a=1&a=2&b=%26".to_string()),
            payload: None,
            body: Some(body.clone()),
            headers: None,
            encoding: TunnelEncoding::Binary,
            profile: None,
        };

        let json = serde_json::to_string(&request).unwrap();
        let read: TunnelHttpRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(read.body, Some(body));
        assert_eq!(read.query_string.as_deref(), Some("a=1&a=2&b=%26"));
    }

    #[test_log::test]
    fn http_requests_of_version_1_can_be_read() {
        let request: TunnelHttpRequest = serde_json::from_str(
            r#"{"request_id":1,"method":"GET","path":"a","query":{},"encoding":"BINARY","profile":null}"#,
        )
        .unwrap();
        assert_eq!(request.query_string, None);
        assert_eq!(request.body, None);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_tunnel_stream_processes_queued_packet_when_pending() {
        let (tx, rx) = switchy_async::sync::mpsc::unbounded();
        let abort_token = CancellationToken::new();

        let mut stream = TunnelStream::new(666, rx, abort_token, noop_on_end);

        // Send packet 2 first (out of order), causing it to be queued
        tx.send(create_tunnel_response(666, 2, false, b"packet2"))
            .unwrap();

        // Send packet 1, which should trigger processing of queued packet 2
        tx.send(create_tunnel_response(666, 1, false, b"packet1"))
            .unwrap();

        // Send final packet
        tx.send(create_tunnel_response(666, 3, true, b"packet3"))
            .unwrap();

        // Should receive in correct order
        let bytes1 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes1.as_ref(), b"packet1");

        let bytes2 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes2.as_ref(), b"packet2");

        let bytes3 = stream.next().await.unwrap().unwrap();
        assert_eq!(bytes3.as_ref(), b"packet3");

        // Stream should end
        let result = stream.next().await;
        assert!(result.is_none());
    }

    #[test_log::test]
    fn client_count_round_trips_as_a_tunnel_request() {
        let text =
            serde_json::to_string(&TunnelRequest::ClientCount(TunnelClientCount { count: 3 }))
                .unwrap();
        assert_eq!(text, r#"{"type":"CLIENT_COUNT","count":3}"#);
        assert_eq!(
            TunnelClientCount::from_message(&text),
            Some(TunnelClientCount { count: 3 })
        );
    }

    #[test_log::test]
    fn client_count_ignores_other_requests() {
        let ws = serde_json::to_string(&TunnelRequest::Ws(TunnelWsRequest {
            conn_id: 1,
            request_id: 2,
            body: serde_json::json!({"type": "CLIENT_COUNT"}),
            connection_id: None,
            profile: None,
        }))
        .unwrap();
        assert_eq!(TunnelClientCount::from_message(&ws), None);
        assert_eq!(
            TunnelClientCount::from_message("not json CLIENT_COUNT"),
            None
        );
    }

    #[test_log::test]
    fn ws_binary_message_round_trips() {
        let message = TunnelWsBinaryMessage {
            exclude_connection_ids: Some(vec![7]),
            to_connection_ids: None,
            bytes: Bytes::from_static(&[0, 1, 2, 255]),
        };
        let frame = message.to_frame().unwrap();
        assert!(TunnelWsBinaryMessage::is_ws_message(&frame));
        assert_eq!(TunnelWsBinaryMessage::try_from(frame).unwrap(), message);
    }

    #[test_log::test]
    fn ws_binary_message_with_empty_payload_round_trips() {
        let message = TunnelWsBinaryMessage {
            exclude_connection_ids: None,
            to_connection_ids: Some(vec![1, 2]),
            bytes: Bytes::new(),
        };
        let frame = message.to_frame().unwrap();
        assert_eq!(TunnelWsBinaryMessage::try_from(frame).unwrap(), message);
    }

    #[test_log::test]
    fn http_response_packets_are_not_ws_binary_messages() {
        let packet = create_binary_response(5, 2, true, None, None, b"body");
        assert!(!TunnelWsBinaryMessage::is_ws_message(&packet));
        assert!(matches!(
            TunnelWsBinaryMessage::try_from(packet),
            Err(TunnelWsBinaryMessageError::NotWsMessage)
        ));
    }

    #[test_log::test]
    fn truncated_ws_binary_message_is_an_error() {
        let mut frame = TunnelWsBinaryMessage {
            exclude_connection_ids: Some(vec![1]),
            to_connection_ids: None,
            bytes: Bytes::new(),
        }
        .to_frame()
        .unwrap()
        .to_vec();
        frame.truncate(frame.len() - 2);
        assert!(matches!(
            TunnelWsBinaryMessage::try_from(Bytes::from(frame)),
            Err(TunnelWsBinaryMessageError::Truncated)
        ));
    }

    #[test_log::test]
    fn truncated_tunnel_response_is_an_error_not_a_panic() {
        assert!(matches!(
            TunnelResponse::try_from(Bytes::from_static(&[0, 0, 1])),
            Err(TryFromBytesError::Truncated)
        ));
        let mut first_packet = create_binary_response(
            5,
            1,
            false,
            Some(200),
            Some(BTreeMap::from([("a".to_string(), "b".to_string())])),
            b"",
        )
        .to_vec();
        first_packet.truncate(first_packet.len() - 3);
        assert!(matches!(
            TunnelResponse::try_from(Bytes::from(first_packet)),
            Err(TryFromBytesError::Truncated)
        ));
    }
}
