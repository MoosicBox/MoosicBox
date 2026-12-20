//! Owned, streaming Brotli (RFC 7932) decompression with a hard limit on output size.
//!
//! * [`Decoder`] takes input in pieces split anywhere (sans-IO) and appends the output
//!   to a caller's buffer as it is decoded.
//! * [`decompress`] decodes a whole buffer.
//!
//! The static dictionary and transforms are generated from the text of RFC 7932 (see
//! `tests/generate.rs`).
//!
//! ```rust
//! // The empty stream: a one-byte header with an empty last meta-block.
//! assert_eq!(switchy_brotli::decompress(&[0x06], 1024).unwrap(), b"");
//! ```
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod bits;
mod decoder;
mod dictionary;
mod huffman;
mod tables;
mod window;

/// Why a Brotli stream could not be decompressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The output passed the configured limit.
    OutputLimit,
    /// The input ended before the stream did.
    Truncated,
    /// Bytes after the end of the stream.
    TrailingData,
    /// The reserved window size code.
    InvalidWindowBits,
    /// A malformed meta-block header: a reserved bit set or a length with a superfluous
    /// zero nibble or byte.
    InvalidHeader,
    /// Nonzero bits where padding to a byte boundary must be zero.
    InvalidPadding,
    /// An incomplete or oversubscribed prefix code, or a simple code with a repeated or
    /// out-of-range symbol.
    InvalidPrefixCode,
    /// A context map whose zero run passes its end.
    InvalidContextMap,
    /// Literals, a copy or a dictionary word past the meta-block's length.
    InvalidLength,
    /// A distance that resolves to zero or less, or past the largest allowed.
    InvalidDistance,
    /// A dictionary reference with a copy length outside 4..=24 or a transform past the
    /// list.
    InvalidDictionaryReference,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OutputLimit => "decompressed output exceeds the limit",
            Self::Truncated => "brotli stream is truncated",
            Self::TrailingData => "data after the end of the brotli stream",
            Self::InvalidWindowBits => "invalid brotli window size",
            Self::InvalidHeader => "invalid brotli meta-block header",
            Self::InvalidPadding => "nonzero brotli padding bits",
            Self::InvalidPrefixCode => "invalid brotli prefix code",
            Self::InvalidContextMap => "invalid brotli context map",
            Self::InvalidLength => "brotli data exceeds the meta-block length",
            Self::InvalidDistance => "invalid brotli distance",
            Self::InvalidDictionaryReference => "invalid brotli dictionary reference",
        })
    }
}

impl std::error::Error for Error {}

impl From<Error> for std::io::Error {
    fn from(error: Error) -> Self {
        Self::new(std::io::ErrorKind::InvalidData, error)
    }
}

/// A streaming Brotli decoder with an output limit.
///
/// Input may be split anywhere: a header field group, prefix code, command, literal or
/// distance cut off by the end of the input is decoded again from its start once more
/// input arrives, so only the unread input, the window and the current meta-block's
/// codes are kept between pushes.
#[derive(Debug, Clone)]
pub struct Decoder {
    machine: decoder::Machine,
    input: Vec<u8>,
}

impl Decoder {
    /// A decoder that fails once its output passes `max_output` bytes.
    #[must_use]
    pub const fn new(max_output: u64) -> Self {
        Self {
            machine: decoder::Machine::new(max_output),
            input: Vec::new(),
        }
    }

    /// Whether the end of the stream has been decoded.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        self.machine.is_done()
    }

    /// Total bytes produced so far.
    #[must_use]
    pub const fn total_out(&self) -> u64 {
        self.machine.total_out()
    }

    /// Decode `input` (after any held back), appending the output to `out`.
    ///
    /// # Errors
    ///
    /// * [`Error::OutputLimit`] once the output passes the limit
    /// * [`Error::TrailingData`] for bytes after the end of the stream
    /// * Any other [`Error`] for a malformed stream
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        if self.is_done() {
            return if input.is_empty() {
                Ok(())
            } else {
                Err(Error::TrailingData)
            };
        }
        let data: std::borrow::Cow<'_, [u8]> = if self.input.is_empty() {
            std::borrow::Cow::Borrowed(input)
        } else {
            self.input.extend_from_slice(input);
            std::borrow::Cow::Owned(std::mem::take(&mut self.input))
        };
        let result = self.machine.run(&data, out);
        let reader = self.machine.reader_mut();
        let consumed = reader.pos;
        if self.machine.is_done() && (consumed < data.len() || self.machine.buffered()) {
            return Err(Error::TrailingData);
        }
        result?;
        self.input.clear();
        self.input.extend_from_slice(&data[consumed..]);
        self.machine.reader_mut().rebase(consumed);
        Ok(())
    }

    /// Signal the end of input.
    ///
    /// # Errors
    ///
    /// * [`Error::Truncated`] if the stream has not ended
    pub const fn finish(&self) -> Result<(), Error> {
        if self.is_done() {
            Ok(())
        } else {
            Err(Error::Truncated)
        }
    }
}

/// Decode a whole Brotli stream of at most `limit` bytes.
///
/// # Errors
///
/// * Any [`Error`]
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    let mut decoder = Decoder::new(limit as u64);
    let mut out = Vec::new();
    decoder.push(data, &mut out)?;
    decoder.finish()?;
    Ok(out)
}
