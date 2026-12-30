//! HTTP/3 (RFC 9114) with QPACK (RFC 9204), sans-IO.
//!
//! QUIC gives every request a stream of its own, so there is no connection to run all bytes
//! through as in HTTP/2. Instead:
//!
//! * [`Connection`] is what the requests of a connection share, for either role: settings,
//!   the peer's control and QPACK streams, and header compression.
//! * [`FrameReader`] takes the frames of one stream apart, and [`encode_frame`] writes one.
//! * [`qpack`] compresses field sections.
//!
//! The fields are those of HTTP/2 ([`crate::h2::request_fields`] and friends). Server push is
//! never allowed.

mod connection;
mod frame;
pub mod qpack;

pub use connection::{Config, Connection};
pub use frame::{Frame, FrameReader, encode_frame, encode_frame_head};

/// `H3_NO_ERROR`.
pub const NO_ERROR: u64 = 0x100;
/// `H3_GENERAL_PROTOCOL_ERROR`.
pub const GENERAL_PROTOCOL_ERROR: u64 = 0x101;
/// `H3_STREAM_CREATION_ERROR`.
pub const STREAM_CREATION_ERROR: u64 = 0x103;
/// `H3_CLOSED_CRITICAL_STREAM`.
pub const CLOSED_CRITICAL_STREAM: u64 = 0x104;
/// `H3_FRAME_UNEXPECTED`.
pub const FRAME_UNEXPECTED: u64 = 0x105;
/// `H3_FRAME_ERROR`.
pub const FRAME_ERROR: u64 = 0x106;
/// `H3_EXCESSIVE_LOAD`.
pub const EXCESSIVE_LOAD: u64 = 0x107;
/// `H3_ID_ERROR`.
pub const ID_ERROR: u64 = 0x108;
/// `H3_SETTINGS_ERROR`.
pub const SETTINGS_ERROR: u64 = 0x109;
/// `H3_MISSING_SETTINGS`.
pub const MISSING_SETTINGS: u64 = 0x10a;
/// `H3_REQUEST_REJECTED`: the request was not processed and may be sent again.
pub const REQUEST_REJECTED: u64 = 0x10b;
/// `H3_REQUEST_CANCELLED`.
pub const REQUEST_CANCELLED: u64 = 0x10c;
/// `H3_REQUEST_INCOMPLETE`.
pub const REQUEST_INCOMPLETE: u64 = 0x10d;
/// `H3_MESSAGE_ERROR`: the message is malformed.
pub const MESSAGE_ERROR: u64 = 0x10e;
/// `QPACK_DECOMPRESSION_FAILED`.
pub const DECOMPRESSION_FAILED: u64 = 0x200;
/// `QPACK_ENCODER_STREAM_ERROR`.
pub const ENCODER_STREAM_ERROR: u64 = 0x201;
/// `QPACK_DECODER_STREAM_ERROR`.
pub const DECODER_STREAM_ERROR: u64 = 0x202;

/// An error of the peer, with the code to close the connection with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    /// The code.
    pub code: u64,
    /// What is wrong.
    pub reason: &'static str,
}

impl Error {
    const fn new(code: u64, reason: &'static str) -> Self {
        Self { code, reason }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({:#x})", self.reason, self.code)
    }
}

impl std::error::Error for Error {}

/// The largest number QUIC's variable-length integers have.
const MAX_VARINT: u64 = (1 << 62) - 1;

/// Append `value`, at most 2^62 - 1, as a variable-length integer (RFC 9000 section 16).
fn put_varint(value: u64, out: &mut Vec<u8>) {
    let value = value.min(MAX_VARINT);
    let bytes = value.to_be_bytes();
    let (length, tag) = match value {
        0..0x40 => (1, 0),
        0x40..0x4000 => (2, 0x40),
        0x4000..0x4000_0000 => (4, 0x80),
        _ => (8, 0xc0),
    };
    let start = out.len();
    out.extend_from_slice(&bytes[8 - length..]);
    out[start] |= tag;
}

/// The variable-length integer that `input` starts with, and its length. `None` if there is
/// more to come.
fn take_varint(input: &[u8]) -> Option<(u64, usize)> {
    let first = *input.first()?;
    let length = 1 << (first >> 6);
    let bytes = input.get(..length)?;
    let value = bytes[1..]
        .iter()
        .fold(u64::from(first & 0x3f), |all, x| all << 8 | u64::from(*x));
    Some((value, length))
}

#[cfg(test)]
mod tests {
    use super::{put_varint, take_varint};

    #[test]
    fn varints() {
        // RFC 9000 appendix A.1.
        for (bytes, value) in [
            (
                &[0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c][..],
                151_288_809_941_952_652,
            ),
            (&[0x9d, 0x7f, 0x3e, 0x7d], 494_878_333),
            (&[0x7b, 0xbd], 15_293),
            (&[0x25], 37),
        ] {
            let mut out = Vec::new();
            put_varint(value, &mut out);
            assert_eq!(out, bytes);
            assert_eq!(take_varint(bytes), Some((value, bytes.len())));
            assert_eq!(take_varint(&bytes[..bytes.len() - 1]), None);
        }
    }
}
