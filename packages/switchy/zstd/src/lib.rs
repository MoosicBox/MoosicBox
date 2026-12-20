//! Owned, streaming Zstandard (RFC 8878) decompression with limits on output and
//! window size.
//!
//! * [`Decoder`] takes input in pieces split anywhere (sans-IO) and appends the output
//!   to a caller's buffer a block at a time. It decodes concatenated and skippable
//!   frames, verifies content checksums (with an owned XXH64, see [`xxh64`]) and
//!   content sizes, and uses [`Dictionary`]s by ID.
//! * [`decompress`] decodes a whole buffer.
//!
//! ```rust
//! // An empty frame: magic, a single-segment header with content size 0, and an empty
//! // last raw block.
//! let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x00, 0x01, 0x00, 0x00];
//! assert_eq!(switchy_zstd::decompress(&frame, 1024).unwrap(), b"");
//! ```
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::collections::BTreeMap;
use std::sync::Arc;

mod bits;
mod block;
mod dictionary;
mod fse;
mod huffman;
mod xxhash;

pub use dictionary::Dictionary;
pub use xxhash::{Xxh64, xxh64};

const MAGIC: u32 = 0xFD2F_B528;
const SKIPPABLE_MAGIC: u32 = 0x184D_2A50;

/// The largest window [`Options::default`] accepts: 128 MiB, as the reference decoder.
pub const DEFAULT_MAX_WINDOW: u64 = 1 << 27;

/// Why a Zstandard stream could not be decompressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The output passed the configured limit.
    OutputLimit,
    /// The input ended inside a frame (or held no frame).
    Truncated,
    /// Bytes that start neither a Zstandard nor a skippable frame.
    UnknownFrame,
    /// A frame header with the reserved bit set.
    InvalidHeader,
    /// A frame needs a larger window than the configured limit.
    WindowTooLarge,
    /// A frame names a dictionary the decoder was not given.
    MissingDictionary(u32),
    /// A formatted dictionary with malformed tables or repeat offsets.
    InvalidDictionary,
    /// Malformed compressed data: a bad block, table, bitstream, offset or length.
    Corrupt,
    /// The content checksum does not match.
    ChecksumMismatch,
    /// The output length differs from the frame's declared content size.
    SizeMismatch,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutputLimit => f.write_str("decompressed output exceeds the limit"),
            Self::Truncated => f.write_str("zstd stream is truncated"),
            Self::UnknownFrame => f.write_str("not a zstd frame"),
            Self::InvalidHeader => f.write_str("invalid zstd frame header"),
            Self::WindowTooLarge => f.write_str("zstd window exceeds the limit"),
            Self::MissingDictionary(id) => write!(f, "zstd dictionary {id} is not available"),
            Self::InvalidDictionary => f.write_str("invalid zstd dictionary"),
            Self::Corrupt => f.write_str("corrupt zstd data"),
            Self::ChecksumMismatch => f.write_str("zstd checksum mismatch"),
            Self::SizeMismatch => f.write_str("zstd content size mismatch"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for std::io::Error {
    fn from(error: Error) -> Self {
        Self::new(std::io::ErrorKind::InvalidData, error)
    }
}

/// Decoder limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// The most bytes to produce, over all frames.
    pub max_output: u64,
    /// The largest window (for single-segment frames, content size) to accept. Memory
    /// use is about twice this.
    pub max_window: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_output: u64::MAX,
            max_window: DEFAULT_MAX_WINDOW,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Magic,
    Skippable(u64),
    FrameHeader,
    BlockHeader,
    Block { last: bool, kind: u8, size: usize },
    Checksum,
}

#[derive(Debug, Clone)]
struct Frame {
    context: block::Context,
    checksum: Option<Xxh64>,
    content_size: Option<u64>,
}

/// A streaming Zstandard decoder.
#[derive(Debug, Clone)]
pub struct Decoder {
    options: Options,
    dictionaries: BTreeMap<u32, Arc<Dictionary>>,
    input: Vec<u8>,
    state: State,
    frame: Option<Frame>,
    /// The current frame's latest output (at least its last window).
    history: Vec<u8>,
    total_out: u64,
    frames: usize,
}

impl Decoder {
    /// A decoder that fails once its output passes `max_output` bytes, accepting windows
    /// up to [`DEFAULT_MAX_WINDOW`].
    #[must_use]
    pub fn new(max_output: u64) -> Self {
        Self::with_options(Options {
            max_output,
            ..Options::default()
        })
    }

    /// A decoder with `options`.
    #[must_use]
    pub const fn with_options(options: Options) -> Self {
        Self {
            options,
            dictionaries: BTreeMap::new(),
            input: Vec::new(),
            state: State::Magic,
            frame: None,
            history: Vec::new(),
            total_out: 0,
            frames: 0,
        }
    }

    /// Make `dictionary` available to frames that name its ID.
    pub fn add_dictionary(&mut self, dictionary: Dictionary) {
        self.dictionaries
            .insert(dictionary.id(), Arc::new(dictionary));
    }

    /// Total bytes produced so far.
    #[must_use]
    pub const fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Whether the input so far ends at a frame boundary after at least one frame.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.state == State::Magic && self.input.is_empty() && self.frames > 0
    }

    /// Decode `input` (after any held back), appending the output to `out`.
    ///
    /// # Errors
    ///
    /// * [`Error::OutputLimit`] once the output passes the limit
    /// * [`Error::WindowTooLarge`] for a frame whose window passes the limit
    /// * Any other [`Error`] for malformed data
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        let data: std::borrow::Cow<'_, [u8]> = if self.input.is_empty() {
            std::borrow::Cow::Borrowed(input)
        } else {
            self.input.extend_from_slice(input);
            std::borrow::Cow::Owned(std::mem::take(&mut self.input))
        };
        let mut pos = 0;
        let result = self.run(&data, &mut pos, out);
        self.input.clear();
        self.input.extend_from_slice(&data[pos..]);
        result
    }

    /// Signal the end of input.
    ///
    /// # Errors
    ///
    /// * [`Error::Truncated`] if the input ended inside a frame or held no frame
    pub fn finish(&self) -> Result<(), Error> {
        if self.is_done() {
            Ok(())
        } else {
            Err(Error::Truncated)
        }
    }

    #[allow(clippy::too_many_lines)]
    fn run(&mut self, data: &[u8], pos: &mut usize, out: &mut Vec<u8>) -> Result<(), Error> {
        loop {
            let available = &data[*pos..];
            match self.state {
                State::Magic => {
                    let Some(magic) = available.get(..4) else {
                        return Ok(());
                    };
                    let magic = u32::from_le_bytes([magic[0], magic[1], magic[2], magic[3]]);
                    if magic == MAGIC {
                        *pos += 4;
                        self.state = State::FrameHeader;
                    } else if magic & 0xFFFF_FFF0 == SKIPPABLE_MAGIC {
                        let Some(size) = available.get(4..8) else {
                            return Ok(());
                        };
                        *pos += 8;
                        self.state = State::Skippable(u64::from(u32::from_le_bytes([
                            size[0], size[1], size[2], size[3],
                        ])));
                    } else {
                        return Err(Error::UnknownFrame);
                    }
                }
                State::Skippable(remaining) => {
                    let n = remaining.min(available.len() as u64);
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        *pos += n as usize;
                    }
                    if n < remaining {
                        self.state = State::Skippable(remaining - n);
                        return Ok(());
                    }
                    self.frames += 1;
                    self.state = State::Magic;
                }
                State::FrameHeader => {
                    let Some(&descriptor) = available.first() else {
                        return Ok(());
                    };
                    let size = header_size(descriptor);
                    let Some(header) = available.get(..size) else {
                        return Ok(());
                    };
                    self.frame = Some(self.frame_header(header)?);
                    *pos += size;
                    self.history.clear();
                    self.state = State::BlockHeader;
                }
                State::BlockHeader => {
                    let Some(header) = available.get(..3) else {
                        return Ok(());
                    };
                    let header = u32::from(header[0])
                        | u32::from(header[1]) << 8
                        | u32::from(header[2]) << 16;
                    #[allow(clippy::cast_possible_truncation)]
                    let kind = ((header >> 1) & 3) as u8;
                    let size = (header >> 3) as usize;
                    let frame = self.frame.as_ref().ok_or(Error::Corrupt)?;
                    if kind == 3 || size > frame.context.block_max {
                        return Err(Error::Corrupt);
                    }
                    *pos += 3;
                    self.state = State::Block {
                        last: header & 1 == 1,
                        kind,
                        size,
                    };
                }
                State::Block { last, kind, size } => {
                    let needed = if kind == 1 { 1 } else { size };
                    let Some(content) = available.get(..needed) else {
                        return Ok(());
                    };
                    self.block(kind, size, content, out)?;
                    *pos += needed;
                    let checksum = self.frame.as_ref().is_some_and(|f| f.checksum.is_some());
                    self.state = match (last, checksum) {
                        (false, _) => State::BlockHeader,
                        (true, true) => State::Checksum,
                        (true, false) => {
                            self.end_frame()?;
                            State::Magic
                        }
                    };
                }
                State::Checksum => {
                    let Some(stored) = available.get(..4) else {
                        return Ok(());
                    };
                    let stored = u32::from_le_bytes([stored[0], stored[1], stored[2], stored[3]]);
                    let computed = self
                        .frame
                        .as_ref()
                        .and_then(|f| f.checksum.as_ref())
                        .map(Xxh64::digest);
                    #[allow(clippy::cast_possible_truncation)]
                    if computed.map(|c| c as u32) != Some(stored) {
                        return Err(Error::ChecksumMismatch);
                    }
                    *pos += 4;
                    self.end_frame()?;
                    self.state = State::Magic;
                }
            }
        }
    }

    fn frame_header(&self, header: &[u8]) -> Result<Frame, Error> {
        let descriptor = header[0];
        if descriptor & 0x08 != 0 {
            return Err(Error::InvalidHeader);
        }
        let single_segment = descriptor & 0x20 != 0;
        let mut pos = 1;
        let mut window_size = if single_segment {
            0
        } else {
            let byte = header[pos];
            pos += 1;
            let log = 10 + u32::from(byte >> 3);
            let base = 1_u64 << log;
            base + (base / 8) * u64::from(byte & 7)
        };
        let id_size = [0, 1, 2, 4][usize::from(descriptor & 3)];
        let mut id = 0_u32;
        for (i, &byte) in header[pos..pos + id_size].iter().enumerate() {
            id |= u32::from(byte) << (8 * i);
        }
        pos += id_size;
        let size_bytes = content_size_bytes(descriptor);
        let content_size = (size_bytes > 0).then(|| {
            let mut size = 0_u64;
            for (i, &byte) in header[pos..pos + size_bytes].iter().enumerate() {
                size |= u64::from(byte) << (8 * i);
            }
            if size_bytes == 2 { size + 256 } else { size }
        });
        if single_segment {
            window_size = content_size.unwrap_or(0);
        }
        if window_size > self.options.max_window {
            return Err(Error::WindowTooLarge);
        }
        let dictionary = if id == 0 {
            self.dictionaries.get(&0).cloned()
        } else {
            Some(
                self.dictionaries
                    .get(&id)
                    .cloned()
                    .ok_or(Error::MissingDictionary(id))?,
            )
        };
        Ok(Frame {
            context: block::Context::new(window_size, dictionary),
            checksum: (descriptor & 0x04 != 0).then(|| Xxh64::new(0)),
            content_size,
        })
    }

    fn block(
        &mut self,
        kind: u8,
        size: usize,
        content: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let frame = self.frame.as_mut().ok_or(Error::Corrupt)?;
        let start = self.history.len();
        match kind {
            0 => self.history.extend_from_slice(content),
            1 => self.history.resize(start + size, content[0]),
            _ => frame.context.block(content, &mut self.history)?,
        }
        let produced = &self.history[start..];
        let n = produced.len() as u64;
        if self.total_out + n > self.options.max_output {
            return Err(Error::OutputLimit);
        }
        if let Some(checksum) = &mut frame.checksum {
            checksum.update(produced);
        }
        out.extend_from_slice(produced);
        self.total_out += n;
        frame.context.produced += n;
        // Keep the window (and drop older output) once enough has accumulated.
        #[allow(clippy::cast_possible_truncation)]
        let keep = frame.context.window_size as usize;
        if self.history.len() > keep + keep.max(1 << 20) {
            self.history.drain(..self.history.len() - keep);
        }
        Ok(())
    }

    fn end_frame(&mut self) -> Result<(), Error> {
        let frame = self.frame.take().ok_or(Error::Corrupt)?;
        if frame
            .content_size
            .is_some_and(|size| size != frame.context.produced)
        {
            return Err(Error::SizeMismatch);
        }
        self.history.clear();
        self.frames += 1;
        Ok(())
    }
}

/// The bytes the content size field takes for a frame header descriptor.
const fn content_size_bytes(descriptor: u8) -> usize {
    match descriptor >> 6 {
        0 => {
            if descriptor & 0x20 != 0 {
                1
            } else {
                0
            }
        }
        1 => 2,
        2 => 4,
        _ => 8,
    }
}

/// The frame header's length (after the magic number) for its first byte.
const fn header_size(descriptor: u8) -> usize {
    let window = if descriptor & 0x20 != 0 { 0 } else { 1 };
    let id = match descriptor & 3 {
        0 => 0,
        1 => 1,
        2 => 2,
        _ => 4,
    };
    1 + window + id + content_size_bytes(descriptor)
}

/// Decode a whole Zstandard stream (one or more frames) of at most `limit` bytes.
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
