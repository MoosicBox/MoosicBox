//! Transport-agnostic ("sans-IO") HTTP/1.1 and WebSocket wire protocol.
//!
//! Everything here turns bytes into messages and messages into bytes. Nothing opens a
//! socket, reads a clock or spawns a task, so the same code serves blocking clients,
//! async clients and servers, and simulations.
//!
//! * [`parse_request`] / [`parse_response`] read a message head (RFC 9112 sections 2-5), and
//!   [`HeadReader`] one that comes in pieces.
//! * [`request_body`] / [`response_body`] decide how the body is framed (section 6) and
//!   reject the ambiguous framings request smuggling relies on.
//! * [`BodyDecoder`] reads a body of any framing, under a size limit.
//! * [`Url`] parses absolute URLs and resolves references (RFC 3986).
//! * [`redirect`] decides whether and how to follow a redirect (RFC 9110 section 15.4).
//! * [`ws`] is the WebSocket protocol (RFC 6455).
//! * `h2` (feature `http2`) is HTTP/2 (RFC 9113) with HPACK (RFC 7541): frames, the
//!   connection and stream state machine, flow control and header compression.
//! * `h3` (feature `http3`) is HTTP/3 (RFC 9114) with QPACK (RFC 9204), and
//!   `parse_alt_svc` finds out that a server speaks it (RFC 7838).
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "http3")]
mod alt_svc;
mod body;
#[cfg(feature = "http2")]
pub mod h2;
#[cfg(feature = "http3")]
pub mod h3;
mod head;
pub mod redirect;
mod sha1;
mod url;
pub mod ws;

#[cfg(feature = "http3")]
pub use alt_svc::{AltService, parse_alt_svc};
pub use body::{
    BodyDecoder, BodyKind, ChunkedDecoder, encode_chunk, encode_last_chunk, encode_trailers,
};
pub use head::{
    HeadReader, Headers, Parsed, Request, Response, Version, keep_alive, parse_request,
    parse_response, request_body, response_body,
};
pub use url::{Host, Scheme, Url};

/// Standard padded base64 (RFC 4648 section 4), as `Basic` credentials need.
#[must_use]
pub fn base64_encode(input: &[u8]) -> String {
    sha1::base64_encode(input)
}

/// Size limits applied while parsing. Every limit is a hard bound: input past it is an
/// error, never buffered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Most bytes a message head (start line, header fields and the empty line) may take.
    pub max_head_bytes: usize,
    /// Most header fields a message head may carry.
    pub max_headers: usize,
    /// Most bytes one chunk-size line (size, extensions, CRLF) may take.
    pub max_chunk_line_bytes: usize,
    /// Most bytes the trailer section of a chunked body may take.
    pub max_trailer_bytes: usize,
}

impl Limits {
    /// Default limits: 64 KiB heads, 128 fields, 1 KiB chunk lines, 16 KiB trailers.
    pub const DEFAULT: Self = Self {
        max_head_bytes: 64 * 1024,
        max_headers: 128,
        max_chunk_line_bytes: 1024,
        max_trailer_bytes: 16 * 1024,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A protocol violation or a limit exceeded. [`Error::status`] gives the status a server
/// answers it with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The message head is larger than [`Limits::max_head_bytes`].
    HeadTooLarge,
    /// The message has more header fields than [`Limits::max_headers`].
    TooManyHeaders,
    /// The start line is malformed.
    InvalidStartLine,
    /// The method is not a token.
    InvalidMethod,
    /// The request target contains characters it may not.
    InvalidTarget,
    /// The HTTP version is not `HTTP/1.0` or `HTTP/1.1`.
    UnsupportedVersion,
    /// The status code is not three digits.
    InvalidStatus,
    /// A header field name is not a token, or whitespace precedes the colon.
    InvalidHeaderName,
    /// A header field value contains a control character.
    InvalidHeaderValue,
    /// An HTTP/1.1 request without exactly one `Host` field.
    HostField,
    /// A header line has no colon.
    MissingColon,
    /// A field line was folded onto the previous one (obs-fold), or whitespace preceded
    /// the first field line.
    ObsoleteLineFolding,
    /// A line ended with a bare LF, or a bare CR appeared.
    BareLineEnding,
    /// `Content-Length` is not a decimal number, overflows, or repeats with another value.
    InvalidContentLength,
    /// A request carries both `Content-Length` and `Transfer-Encoding`.
    ConflictingFraming,
    /// `Transfer-Encoding` is malformed, or `chunked` is not its final coding of a request.
    InvalidTransferEncoding,
    /// A transfer coding other than `chunked` was used.
    UnsupportedTransferCoding,
    /// `Transfer-Encoding` in an HTTP/1.0 message.
    TransferEncodingInHttp10,
    /// A chunk-size line is malformed or larger than [`Limits::max_chunk_line_bytes`].
    InvalidChunk,
    /// The trailer section is malformed or larger than [`Limits::max_trailer_bytes`].
    InvalidTrailer,
    /// The body is larger than the configured limit.
    BodyTooLarge,
    /// The connection closed before the body was complete.
    IncompleteBody,
    /// The URL is malformed.
    InvalidUrl,
    /// The URL's scheme is not `http`, `https`, `ws` or `wss`.
    UnsupportedScheme,
    /// The URL's host is malformed or not ASCII.
    InvalidHost,
    /// The URL's port is not a number from 0 to 65535.
    InvalidPort,
}

impl Error {
    /// The status code a server answers this error with.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::HeadTooLarge | Self::TooManyHeaders => 431,
            Self::BodyTooLarge => 413,
            Self::UnsupportedVersion => 505,
            Self::UnsupportedTransferCoding => 501,
            Self::InvalidTarget => 414,
            _ => 400,
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::HeadTooLarge => "message head too large",
            Self::TooManyHeaders => "too many header fields",
            Self::InvalidStartLine => "malformed start line",
            Self::InvalidMethod => "invalid method",
            Self::InvalidTarget => "invalid request target",
            Self::UnsupportedVersion => "unsupported HTTP version",
            Self::InvalidStatus => "invalid status code",
            Self::InvalidHeaderName => "invalid header field name",
            Self::InvalidHeaderValue => "invalid header field value",
            Self::HostField => "missing or repeated Host",
            Self::MissingColon => "header field line without a colon",
            Self::ObsoleteLineFolding => "obsolete line folding",
            Self::BareLineEnding => "bare CR or LF",
            Self::InvalidContentLength => "invalid Content-Length",
            Self::ConflictingFraming => "both Content-Length and Transfer-Encoding",
            Self::InvalidTransferEncoding => "invalid Transfer-Encoding",
            Self::UnsupportedTransferCoding => "unsupported transfer coding",
            Self::TransferEncodingInHttp10 => "Transfer-Encoding in HTTP/1.0",
            Self::InvalidChunk => "invalid chunk",
            Self::InvalidTrailer => "invalid trailer section",
            Self::BodyTooLarge => "body too large",
            Self::IncompleteBody => "connection closed before the body was complete",
            Self::InvalidUrl => "invalid URL",
            Self::UnsupportedScheme => "unsupported URL scheme",
            Self::InvalidHost => "invalid URL host",
            Self::InvalidPort => "invalid URL port",
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Error {}

impl From<Error> for std::io::Error {
    fn from(error: Error) -> Self {
        Self::new(std::io::ErrorKind::InvalidData, error)
    }
}

/// `tchar` from RFC 9110 section 5.6.2.
pub(crate) const fn is_tchar(byte: u8) -> bool {
    matches!(byte,
        b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_'
        | b'`' | b'|' | b'~' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z')
}

/// Whether `value` is a non-empty token.
#[must_use]
pub fn is_token(value: &[u8]) -> bool {
    !value.is_empty() && value.iter().all(|&byte| is_tchar(byte))
}

/// Whether `value` may be a field value: visible characters, spaces, tabs and obs-text,
/// with no leading or trailing whitespace.
#[must_use]
pub fn is_field_value(value: &[u8]) -> bool {
    value
        .iter()
        .all(|&byte| byte == b'\t' || byte == b' ' || (0x21..=0x7E).contains(&byte) || byte >= 0x80)
        && !value.first().is_some_and(|b| *b == b' ' || *b == b'\t')
        && !value.last().is_some_and(|b| *b == b' ' || *b == b'\t')
}
