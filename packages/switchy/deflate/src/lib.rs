//! Owned, streaming decompression for DEFLATE (RFC 1951), zlib (RFC 1950) and gzip
//! (RFC 1952), with a hard limit on output size.
//!
//! * [`Inflater`] decodes raw DEFLATE.
//! * [`Decoder`] adds the zlib or gzip container (header, checksum, size), or detects
//!   zlib versus raw DEFLATE as browsers do for the HTTP `deflate` coding.
//! * [`inflate`], [`zlib_decompress`] and [`gunzip`] decode a whole buffer.
//!
//! Everything is sans-IO: bytes go in through `push`, decoded bytes come out, and the
//! input may be split anywhere.
//!
//! ```rust
//! // "hello" as a stored DEFLATE block.
//! let raw = [0x01, 0x05, 0x00, 0xFA, 0xFF, b'h', b'e', b'l', b'l', b'o'];
//! assert_eq!(switchy_deflate::inflate(&raw, 1024).unwrap(), b"hello");
//! ```
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod checksum;
mod container;
mod inflate;

pub use checksum::{Adler32, Crc32, adler32, crc32};
pub use container::{Decoder, Format};
pub use inflate::Inflater;

/// Why data could not be decompressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The output passed the configured limit.
    OutputLimit,
    /// The input ended before the stream did.
    Truncated,
    /// A block type of 3 (reserved).
    InvalidBlockType,
    /// A stored block's `LEN` and `NLEN` disagree.
    InvalidStoredLength,
    /// An oversubscribed or (with more than one code) incomplete Huffman code, or a bit
    /// sequence that is no code.
    InvalidHuffmanCode,
    /// A dynamic block's code lengths are malformed.
    InvalidCodeLengths,
    /// A literal/length symbol of 286 or 287.
    InvalidSymbol,
    /// A distance symbol of 30 or 31, or a distance before the start of the output.
    InvalidDistance,
    /// A malformed zlib or gzip header (or a preset dictionary, which is unsupported).
    InvalidHeader,
    /// The zlib Adler-32 or gzip CRC-32 does not match.
    ChecksumMismatch,
    /// The gzip `ISIZE` does not match the output length.
    SizeMismatch,
    /// Bytes after the end of a zlib stream.
    TrailingData,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OutputLimit => "decompressed output exceeds the limit",
            Self::Truncated => "compressed stream is truncated",
            Self::InvalidBlockType => "invalid DEFLATE block type",
            Self::InvalidStoredLength => "invalid stored block length",
            Self::InvalidHuffmanCode => "invalid Huffman code",
            Self::InvalidCodeLengths => "invalid code lengths",
            Self::InvalidSymbol => "invalid literal/length symbol",
            Self::InvalidDistance => "invalid distance",
            Self::InvalidHeader => "invalid zlib or gzip header",
            Self::ChecksumMismatch => "checksum mismatch",
            Self::SizeMismatch => "size mismatch",
            Self::TrailingData => "data after the end of the stream",
        })
    }
}

impl std::error::Error for Error {}

impl From<Error> for std::io::Error {
    fn from(error: Error) -> Self {
        Self::new(std::io::ErrorKind::InvalidData, error)
    }
}

fn whole(mut decoder: Decoder, data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    decoder.push(data, &mut out)?;
    decoder.finish(&mut out)?;
    Ok(out)
}

/// Decode a whole raw DEFLATE stream of at most `max_output` bytes.
///
/// # Errors
///
/// * Any [`Error`]
pub fn inflate(data: &[u8], max_output: u64) -> Result<Vec<u8>, Error> {
    whole(Decoder::new(Format::Raw, max_output), data)
}

/// Decode a whole zlib stream of at most `max_output` bytes.
///
/// # Errors
///
/// * Any [`Error`]
pub fn zlib_decompress(data: &[u8], max_output: u64) -> Result<Vec<u8>, Error> {
    whole(Decoder::new(Format::Zlib, max_output), data)
}

/// Decode a whole gzip file (one or more members) of at most `max_output` bytes.
///
/// # Errors
///
/// * Any [`Error`]
pub fn gunzip(data: &[u8], max_output: u64) -> Result<Vec<u8>, Error> {
    whole(Decoder::new(Format::Gzip, max_output), data)
}
