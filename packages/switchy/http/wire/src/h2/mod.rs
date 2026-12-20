//! HTTP/2 (RFC 9113) with HPACK (RFC 7541), sans-IO.
//!
//! * [`frame`] parses and writes every frame type.
//! * [`hpack`] compresses header blocks; [`huffman`] is its string code.
//! * [`Connection`] is the connection and stream state machine for either role: bytes
//!   go in through [`Connection::receive`], [`Event`]s come out of
//!   [`Connection::next_event`], and bytes to write come out of
//!   [`Connection::take_output`]. It negotiates settings, tracks stream states, enforces
//!   and grants flow control, splits header blocks into `CONTINUATION`s, answers `PING`s
//!   and handles `GOAWAY` / `RST_STREAM`. Priority signals are parsed and ignored, as
//!   RFC 9113 allows. Server push is disabled.
//! * [`request_fields`], [`response_head`] and friends convert between HTTP/1-style
//!   [`Headers`](crate::Headers) and validated HTTP/2 field lists (RFC 9113 section 8).

mod connection;
mod fields;
pub mod frame;
pub mod hpack;
pub mod huffman;

pub use connection::{Config, Connection, ConnectionError, Event, Role, SendError, StreamState};
pub use fields::{
    RequestHead, check_request, check_response, check_trailers, request_fields, request_head,
    response_fields, response_head, trailer_fields,
};
pub use frame::{Frame, FrameError, Setting};
pub use hpack::Field;

/// An HTTP/2 error code (RFC 9113 section 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ErrorCode {
    /// `NO_ERROR` (0x0): graceful shutdown.
    NoError,
    /// `PROTOCOL_ERROR` (0x1).
    ProtocolError,
    /// `INTERNAL_ERROR` (0x2).
    InternalError,
    /// `FLOW_CONTROL_ERROR` (0x3).
    FlowControlError,
    /// `SETTINGS_TIMEOUT` (0x4).
    SettingsTimeout,
    /// `STREAM_CLOSED` (0x5).
    StreamClosed,
    /// `FRAME_SIZE_ERROR` (0x6).
    FrameSizeError,
    /// `REFUSED_STREAM` (0x7): the stream was not processed and may be retried.
    RefusedStream,
    /// `CANCEL` (0x8).
    Cancel,
    /// `COMPRESSION_ERROR` (0x9).
    CompressionError,
    /// `CONNECT_ERROR` (0xa).
    ConnectError,
    /// `ENHANCE_YOUR_CALM` (0xb).
    EnhanceYourCalm,
    /// `INADEQUATE_SECURITY` (0xc).
    InadequateSecurity,
    /// `HTTP_1_1_REQUIRED` (0xd).
    Http11Required,
    /// Any other code, which must be treated like `INTERNAL_ERROR`.
    Unknown(u32),
}

impl From<u32> for ErrorCode {
    fn from(code: u32) -> Self {
        match code {
            0x0 => Self::NoError,
            0x1 => Self::ProtocolError,
            0x2 => Self::InternalError,
            0x3 => Self::FlowControlError,
            0x4 => Self::SettingsTimeout,
            0x5 => Self::StreamClosed,
            0x6 => Self::FrameSizeError,
            0x7 => Self::RefusedStream,
            0x8 => Self::Cancel,
            0x9 => Self::CompressionError,
            0xa => Self::ConnectError,
            0xb => Self::EnhanceYourCalm,
            0xc => Self::InadequateSecurity,
            0xd => Self::Http11Required,
            other => Self::Unknown(other),
        }
    }
}

impl From<ErrorCode> for u32 {
    fn from(code: ErrorCode) -> Self {
        match code {
            ErrorCode::NoError => 0x0,
            ErrorCode::ProtocolError => 0x1,
            ErrorCode::InternalError => 0x2,
            ErrorCode::FlowControlError => 0x3,
            ErrorCode::SettingsTimeout => 0x4,
            ErrorCode::StreamClosed => 0x5,
            ErrorCode::FrameSizeError => 0x6,
            ErrorCode::RefusedStream => 0x7,
            ErrorCode::Cancel => 0x8,
            ErrorCode::CompressionError => 0x9,
            ErrorCode::ConnectError => 0xa,
            ErrorCode::EnhanceYourCalm => 0xb,
            ErrorCode::InadequateSecurity => 0xc,
            ErrorCode::Http11Required => 0xd,
            ErrorCode::Unknown(other) => other,
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoError => f.write_str("NO_ERROR"),
            Self::ProtocolError => f.write_str("PROTOCOL_ERROR"),
            Self::InternalError => f.write_str("INTERNAL_ERROR"),
            Self::FlowControlError => f.write_str("FLOW_CONTROL_ERROR"),
            Self::SettingsTimeout => f.write_str("SETTINGS_TIMEOUT"),
            Self::StreamClosed => f.write_str("STREAM_CLOSED"),
            Self::FrameSizeError => f.write_str("FRAME_SIZE_ERROR"),
            Self::RefusedStream => f.write_str("REFUSED_STREAM"),
            Self::Cancel => f.write_str("CANCEL"),
            Self::CompressionError => f.write_str("COMPRESSION_ERROR"),
            Self::ConnectError => f.write_str("CONNECT_ERROR"),
            Self::EnhanceYourCalm => f.write_str("ENHANCE_YOUR_CALM"),
            Self::InadequateSecurity => f.write_str("INADEQUATE_SECURITY"),
            Self::Http11Required => f.write_str("HTTP_1_1_REQUIRED"),
            Self::Unknown(code) => write!(f, "error code {code:#x}"),
        }
    }
}
