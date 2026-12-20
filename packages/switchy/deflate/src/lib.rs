//! Owned DEFLATE (RFC 1951) compression and decompression, with the zlib (RFC 1950) and
//! gzip (RFC 1952) framings and their checksums, and a hard limit on output size.
//!
//! Decompression comes in two shapes:
//!
//! * [`Inflater`] decodes a stream held whole in memory into a caller-sized output buffer,
//!   in as many steps as the caller likes (so it can bound memory and poll for
//!   cancellation); [`decompress`] runs it to the end under a size limit.
//! * [`StreamInflater`] (raw DEFLATE) and [`Decoder`] (with the zlib or gzip container,
//!   or zlib-or-raw detection as browsers do for the HTTP `deflate` coding) take input in
//!   pieces split anywhere, sans-IO; [`inflate`], [`zlib_decompress`] and [`gunzip`] decode
//!   a whole buffer through them.
//!
//! Compression: [`compress`] in one call, or [`Deflater`] fed in pieces, at a [`Level`].
//!
//! ```rust
//! use switchy_deflate::{Format, Level, compress, decompress};
//!
//! let data = b"hello hello hello hello";
//! let packed = compress(Format::Gzip, Level::Balanced, data);
//! assert_eq!(decompress(Format::Gzip, &packed, 1024).unwrap(), data);
//!
//! // "hello" as a stored DEFLATE block.
//! let raw = [0x01, 0x05, 0x00, 0xFA, 0xFF, b'h', b'e', b'l', b'l', b'o'];
//! assert_eq!(switchy_deflate::inflate(&raw, 1024).unwrap(), b"hello");
//! ```
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod checksum;
mod container;
mod deflate;
pub mod inflate;
mod stream;
mod tables;

pub use checksum::{Adler32, Crc32, adler32, crc32};
pub use container::{Decoder, Format};
pub use deflate::{Deflater, Level, compress, stored_size};
pub use inflate::{InflateError, Inflater, Status, decompress};
pub use stream::StreamInflater;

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

impl From<InflateError> for Error {
    fn from(error: InflateError) -> Self {
        match error {
            InflateError::Truncated => Self::Truncated,
            InflateError::Header => Self::InvalidHeader,
            InflateError::BlockType => Self::InvalidBlockType,
            InflateError::StoredLength => Self::InvalidStoredLength,
            InflateError::Codes => Self::InvalidCodeLengths,
            InflateError::Symbol => Self::InvalidSymbol,
            InflateError::Distance => Self::InvalidDistance,
            InflateError::Checksum => Self::ChecksumMismatch,
            InflateError::Limit => Self::OutputLimit,
        }
    }
}

impl From<InflateError> for std::io::Error {
    fn from(error: InflateError) -> Self {
        Self::new(std::io::ErrorKind::InvalidData, error)
    }
}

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
