//! A push-based raw DEFLATE decoder on top of the [`Inflater`] core.
//!
//! Input arrives in pieces through [`StreamInflater::push`]. The core decodes from the
//! bytes received so far and, when they run out mid-symbol or mid-header, rewinds to the
//! last whole symbol and waits for more; only the unread input and a window of recent
//! output are kept between pushes.

use crate::inflate::{HISTORY, Inflater, Step};
use crate::{Error, Format};

/// Output decoded per core call beyond the history it keeps.
const CHUNK: usize = 128 * 1024;

/// A streaming raw DEFLATE decoder with an output limit.
#[derive(Debug, Clone)]
pub struct StreamInflater {
    core: Inflater,
    /// Received input not yet loaded into the core's bit buffer.
    input: Vec<u8>,
    /// Recent output (at least the last [`HISTORY`] bytes) followed by room to decode into.
    window: Vec<u8>,
    filled: usize,
    produced: u64,
    max_output: u64,
}

impl StreamInflater {
    /// A decoder that fails once its output passes `max_output` bytes.
    #[must_use]
    pub const fn new(max_output: u64) -> Self {
        Self {
            core: Inflater::streaming(Format::Raw),
            input: Vec::new(),
            window: Vec::new(),
            filled: 0,
            produced: 0,
            max_output,
        }
    }

    /// Whether the final block has been decoded.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.core.is_done()
    }

    /// Total bytes produced so far.
    #[must_use]
    pub const fn total_out(&self) -> u64 {
        self.produced
    }

    /// Input bytes after the end of the stream (whole bytes past the final block).
    #[must_use]
    pub fn trailing(&self) -> &[u8] {
        if self.is_done() {
            &self.input[self.core.consumed()..]
        } else {
            &[]
        }
    }

    /// Take the bytes after the end of the stream, leaving none.
    pub fn take_trailing(&mut self) -> Vec<u8> {
        if !self.is_done() {
            return Vec::new();
        }
        let start = self.core.consumed();
        let rest = self.input.split_off(start.min(self.input.len()));
        self.input.clear();
        self.core.rebase(start.min(self.core.loaded()));
        rest
    }

    /// Fail if the stream has not ended (the input was truncated).
    ///
    /// # Errors
    ///
    /// * [`Error::Truncated`] if the final block has not been decoded
    pub fn finish(&self) -> Result<(), Error> {
        if self.is_done() {
            Ok(())
        } else {
            Err(Error::Truncated)
        }
    }

    /// Decode as much of `input` (appended to any held back) as possible, appending the
    /// output to `out`. Input past the end of the stream is kept (see
    /// [`StreamInflater::trailing`]).
    ///
    /// # Errors
    ///
    /// * [`Error::OutputLimit`] once the output passes the limit
    /// * [`Error::InvalidBlockType`], [`Error::InvalidStoredLength`],
    ///   [`Error::InvalidHuffmanCode`], [`Error::InvalidCodeLengths`],
    ///   [`Error::InvalidSymbol`] or [`Error::InvalidDistance`] for corrupt data
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.input.extend_from_slice(input);
        if self.is_done() {
            return Ok(());
        }
        if self.window.is_empty() {
            self.window = vec![0; HISTORY + CHUNK];
        }
        loop {
            if self.filled + CHUNK > self.window.len() {
                // Keep the history the next matches may reach back into.
                self.window
                    .copy_within(self.filled - HISTORY..self.filled, 0);
                self.filled = HISTORY;
            }
            // Decode at most one byte past the limit, so a bomb costs at most the limit.
            let allowed = self
                .max_output
                .saturating_sub(self.produced)
                .saturating_add(1);
            let room = usize::try_from(allowed).map_or(CHUNK, |allowed| allowed.min(CHUNK));
            let start = self.filled;
            let end = start + room;
            let step = self
                .core
                .step(&self.input, &mut self.window[..end], &mut self.filled);
            let produced = &self.window[start..self.filled];
            self.produced += produced.len() as u64;
            if self.produced > self.max_output {
                return Err(Error::OutputLimit);
            }
            out.extend_from_slice(produced);
            match step.map_err(Error::from)? {
                Step::OutputFull => {}
                Step::NeedInput => break,
                Step::Done => return Ok(()),
            }
        }
        // Drop the input the core has loaded into its bit buffer.
        let loaded = self.core.loaded();
        self.input.drain(..loaded);
        self.core.rebase(loaded);
        Ok(())
    }
}
