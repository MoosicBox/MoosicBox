//! Tunnel sender implementation for `MoosicBox` remote connectivity.
//!
//! This crate provides the client-side functionality for establishing and maintaining
//! tunnel connections to remote `MoosicBox` servers. It handles bidirectional communication
//! over WebSocket connections, forwarding HTTP requests and WebSocket messages through
//! the tunnel.
//!
//! # Main Components
//!
//! * [`TunnelSender`](sender::TunnelSender) - Main tunnel client that manages WebSocket
//!   connections and request forwarding
//! * [`TunnelSenderHandle`](sender::TunnelSenderHandle) - Handle for controlling active
//!   tunnel connections
//! * [`TunnelWebsocketSender`](websocket_sender::TunnelWebsocketSender) - Routes WebSocket
//!   messages through tunnel connections
//!
//! # Example
//!
//! ```rust,no_run
//! # use moosicbox_tunnel_sender::sender::TunnelSender;
//! # use switchy_database::config::ConfigDatabase;
//! # use std::sync::Arc;
//! # async fn example(config_db: ConfigDatabase) -> Result<(), Box<dyn std::error::Error>> {
//! let (sender, handle) = TunnelSender::new(
//!     "https://example.com".to_string(),
//!     "wss://example.com/tunnel".to_string(),
//!     "client-id".to_string(),
//!     "access-token".to_string(),
//!     config_db,
//! );
//!
//! // Connect, and stay connected
//! let messages = sender.start();
//!
//! // Answer requests with the server on port 8000 of this machine, until
//! // `handle.close()` is called. Commands reach the clients that aren't
//! // connected through the tunnel through the local WebSocket server; the
//! // tunnel's own handle stands in for it here.
//! sender
//!     .serve(8000, messages, move || {
//!         let local = handle.clone();
//!         async move { Some(local) }
//!     })
//!     .await;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use bytes::Bytes;
use moosicbox_music_api::{
    Error,
    models::{AudioQualityTier, MediaKind, VideoPreference},
};
use moosicbox_music_models::AudioFormat;
use moosicbox_ws::WebsocketMessageError;
use serde::Deserialize;
use serde_aux::prelude::*;
use thiserror::Error;
use tokio_tungstenite::tungstenite::protocol::frame::Frame;

mod connection;
mod in_flight;
mod serve;

/// Which outgoing tunnel messages go first. See
/// [`PriorityPolicy`](priority::PriorityPolicy).
pub mod priority;

/// Core tunnel sender implementation and connection management.
///
/// This module provides the main [`TunnelSender`] type for establishing
/// and maintaining tunnel connections, along with the [`TunnelSenderHandle`]
/// for controlling active connections.
///
/// [`TunnelSender`]: sender::TunnelSender
/// [`TunnelSenderHandle`]: sender::TunnelSenderHandle
pub mod sender;

/// The tunnel settings kept in the config database. See
/// [`TunnelSettings`](settings::TunnelSettings).
pub mod settings;

/// WebSocket message routing through tunnel connections.
///
/// This module provides [`TunnelWebsocketSender`] for routing WebSocket messages
/// through both local and tunnel connections with connection filtering support.
///
/// [`TunnelWebsocketSender`]: websocket_sender::TunnelWebsocketSender
pub mod websocket_sender;

/// Error type for sending bytes through the tunnel.
#[derive(Debug, Error)]
pub enum SendBytesError {
    /// Unknown error occurred during byte transmission.
    #[error("Unknown {0:?}")]
    Unknown(String),
}

/// Error type for sending messages through the tunnel.
#[derive(Debug, Error)]
pub enum SendMessageError {
    /// Unknown error occurred during message transmission.
    #[error("Unknown {0:?}")]
    Unknown(String),
}

/// Error type for tunnel request processing.
#[derive(Debug, Error)]
pub enum TunnelRequestError {
    /// Request contained invalid or malformed data.
    #[error("Bad request: {0}")]
    BadRequest(String),
    /// Requested resource was not found.
    #[error("Not found: {0}")]
    NotFound(String),
    /// Query parameters were invalid or malformed.
    #[error("Invalid Query: {0}")]
    InvalidQuery(String),
    /// Generic request error occurred.
    #[error("Request error: {0}")]
    Request(String),
    /// Other unspecified error occurred.
    #[error("Other: {0}")]
    Other(String),
    /// HTTP method is not supported for this route.
    #[error("Unsupported Method")]
    UnsupportedMethod,
    /// Requested route is not supported.
    #[error("Unsupported Route")]
    UnsupportedRoute,
    /// Required profile was not provided or not found.
    #[error("Missing profile")]
    MissingProfile,
    /// The server on this machine took too long to answer.
    #[error("Timed out")]
    Timeout,
    /// Internal server error with underlying cause.
    #[error("Internal server error: {0:?}")]
    InternalServerError(Box<dyn std::error::Error + Send>),
    /// WebSocket message processing error.
    #[error("Websocket Message Error")]
    WebsocketMessage(#[from] WebsocketMessageError),
    /// I/O operation error.
    #[error(transparent)]
    IO(#[from] std::io::Error),
    /// Tokio task join error.
    #[error(transparent)]
    Join(#[from] tokio::task::JoinError),
    /// HTTP request error from `switchy_http`.
    #[error(transparent)]
    Reqwest(#[from] switchy_http::Error),
    /// Regular expression parsing or matching error.
    #[error(transparent)]
    Regex(#[from] regex::Error),
    /// JSON serialization/deserialization error.
    #[error(transparent)]
    SerdeJson(#[from] serde_json::Error),
    /// Music API operation error.
    #[error(transparent)]
    MusicApi(#[from] Error),
}

impl TunnelRequestError {
    /// The HTTP status that tells the client of this error.
    #[must_use]
    pub const fn status(&self) -> u16 {
        match self {
            Self::BadRequest(_) | Self::InvalidQuery(_) | Self::MissingProfile => 400,
            Self::NotFound(_) | Self::UnsupportedRoute => 404,
            Self::UnsupportedMethod => 405,
            Self::Request(_) | Self::Reqwest(_) => 502,
            Self::Timeout => 504,
            Self::Other(_)
            | Self::InternalServerError(_)
            | Self::WebsocketMessage(_)
            | Self::IO(_)
            | Self::Join(_)
            | Self::Regex(_)
            | Self::SerdeJson(_)
            | Self::MusicApi(_) => 500,
        }
    }
}

/// Query parameters for a media item's audio (the `files/media` route's).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetMediaQuery {
    /// What the item is (`TRACK` or `VIDEO`).
    #[serde(rename = "type")]
    kind: MediaKind,
    /// The item's id in `source`.
    #[serde(deserialize_with = "deserialize_string_from_number")]
    id: String,
    format: Option<AudioFormat>,
    /// The bitrate to encode `format` at, in kbps.
    #[serde(default, deserialize_with = "deserialize_option_number_from_string")]
    bitrate: Option<u32>,
    /// The FLAC compression level to encode `format` at.
    #[serde(default, deserialize_with = "deserialize_option_number_from_string")]
    compression_level: Option<u8>,
    quality: Option<AudioQualityTier>,
    /// The video to fetch the source with.
    video: Option<VideoPreference>,
    /// The source the id belongs to, by name (the library when not given).
    source: Option<String>,
    /// Start this many seconds into the item.
    #[serde(default, deserialize_with = "deserialize_option_number_from_string")]
    seek: Option<f64>,
}

/// Query parameters for a media item's metadata (the `files/media/info` route's).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetMediaInfoQuery {
    /// What the item is (`TRACK` or `VIDEO`).
    #[serde(rename = "type")]
    kind: MediaKind,
    /// The item's id in `source`.
    #[serde(deserialize_with = "deserialize_string_from_number")]
    id: String,
    /// The source the id belongs to, by name (the library when not given).
    source: Option<String>,
}

/// Message types received from the tunnel WebSocket connection.
///
/// Represents the various types of messages that can be received over
/// the tunnel WebSocket, including text/binary data and control frames.
pub enum TunnelMessage {
    /// Text message with UTF-8 string content.
    Text(String),
    /// Binary message with raw bytes.
    Binary(Bytes),
    /// Ping control frame with optional payload.
    Ping(Vec<u8>),
    /// Pong control frame with optional payload.
    Pong(Vec<u8>),
    /// Close control frame indicating connection closure.
    Close,
    /// Raw WebSocket frame.
    Frame(Frame),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn test_send_bytes_error_display() {
        let error = SendBytesError::Unknown("connection failed".to_string());
        assert_eq!(error.to_string(), "Unknown \"connection failed\"");
    }

    #[test_log::test]
    fn test_send_message_error_display() {
        let error = SendMessageError::Unknown("timeout occurred".to_string());
        assert_eq!(error.to_string(), "Unknown \"timeout occurred\"");
    }

    #[test_log::test]
    fn test_tunnel_request_error_bad_request() {
        let error = TunnelRequestError::BadRequest("invalid parameter".to_string());
        assert_eq!(error.to_string(), "Bad request: invalid parameter");
    }

    #[test_log::test]
    fn test_tunnel_request_error_not_found() {
        let error = TunnelRequestError::NotFound("resource missing".to_string());
        assert_eq!(error.to_string(), "Not found: resource missing");
    }

    #[test_log::test]
    fn test_tunnel_request_error_invalid_query() {
        let error = TunnelRequestError::InvalidQuery("malformed query string".to_string());
        assert_eq!(error.to_string(), "Invalid Query: malformed query string");
    }

    #[test_log::test]
    fn test_tunnel_request_error_request() {
        let error = TunnelRequestError::Request("network error".to_string());
        assert_eq!(error.to_string(), "Request error: network error");
    }

    #[test_log::test]
    fn test_tunnel_request_error_other() {
        let error = TunnelRequestError::Other("unexpected error".to_string());
        assert_eq!(error.to_string(), "Other: unexpected error");
    }

    #[test_log::test]
    fn test_tunnel_request_error_unsupported_method() {
        let error = TunnelRequestError::UnsupportedMethod;
        assert_eq!(error.to_string(), "Unsupported Method");
    }

    #[test_log::test]
    fn test_tunnel_request_error_unsupported_route() {
        let error = TunnelRequestError::UnsupportedRoute;
        assert_eq!(error.to_string(), "Unsupported Route");
    }

    #[test_log::test]
    fn test_tunnel_request_error_missing_profile() {
        let error = TunnelRequestError::MissingProfile;
        assert_eq!(error.to_string(), "Missing profile");
    }

    #[test_log::test]
    fn test_tunnel_request_error_from_io_error() {
        let io_error = std::io::Error::new(std::io::ErrorKind::NotFound, "file not found");
        let error: TunnelRequestError = io_error.into();
        assert!(error.to_string().contains("file not found"));
    }

    #[test_log::test]
    fn test_tunnel_request_error_from_serde_json() {
        let json_error = serde_json::from_str::<serde_json::Value>("{invalid json")
            .expect_err("should fail to parse");
        let error: TunnelRequestError = json_error.into();
        // Just verify it converts without panicking
        assert_ne!(error.to_string().len(), 0);
    }

    #[test_log::test]
    #[allow(clippy::invalid_regex)]
    fn test_tunnel_request_error_from_regex() {
        // Use a regex with unclosed parenthesis which is a valid runtime error
        let regex_error = regex::Regex::new("(unclosed").expect_err("should fail to parse");
        let error: TunnelRequestError = regex_error.into();
        assert_ne!(error.to_string().len(), 0);
    }

    #[test_log::test]
    fn test_get_media_query_deserialization() {
        let json = r#"{"type":"VIDEO","id":"abc","source":"YouTube","video":"NONE","seek":"1.5"}"#;
        let query: GetMediaQuery = serde_json::from_str(json).expect("should deserialize");
        assert_eq!(query.kind, MediaKind::Video);
        assert_eq!(query.id, "abc");
        assert_eq!(query.source.as_deref(), Some("YouTube"));
        assert_eq!(query.video, Some(VideoPreference::None));
        assert_eq!(query.seek, Some(1.5));
        assert!(query.format.is_none());
        assert!(query.quality.is_none());

        // A numeric id, as a number or a string
        for json in [
            r#"{"type":"TRACK","id":789}"#,
            r#"{"type":"TRACK","id":"789"}"#,
        ] {
            let query: GetMediaQuery = serde_json::from_str(json).expect("should deserialize");
            assert_eq!(query.kind, MediaKind::Track);
            assert_eq!(query.id, "789");
            assert!(query.source.is_none());
        }

        // The old track query names no item
        assert!(serde_json::from_str::<GetMediaQuery>(r#"{"trackId":"789"}"#).is_err());
    }

    #[test_log::test]
    fn test_get_media_info_query_deserialization() {
        let json = r#"{"type":"TRACK","id":"456"}"#;
        let query: GetMediaInfoQuery = serde_json::from_str(json).expect("should deserialize");
        assert_eq!(query.kind, MediaKind::Track);
        assert_eq!(query.id, "456");
        assert!(query.source.is_none());
    }
}
