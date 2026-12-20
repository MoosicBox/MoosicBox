//! An LSB-first bit reader over the input received so far, which can rewind to a mark
//! when the input runs out in the middle of a step.

use crate::Error;

/// Why a decoding step stopped early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fail {
    /// The input ended inside the step; rewind and wait for more.
    NeedInput,
    /// The stream is invalid (or the output limit was reached).
    Error(Error),
}

impl From<Error> for Fail {
    fn from(error: Error) -> Self {
        Self::Error(error)
    }
}

pub type Step<T> = Result<T, Fail>;

/// A reader position to rewind to.
#[derive(Debug, Clone, Copy)]
pub struct Mark {
    pos: usize,
    bits: u64,
    count: u32,
}

/// Reader state kept between pushes (the input itself lives in the decoder).
#[derive(Debug, Clone, Copy, Default)]
pub struct State {
    /// Next input byte to load.
    pub pos: usize,
    bits: u64,
    count: u32,
}

impl State {
    pub const DEFAULT: Self = Self {
        pos: 0,
        bits: 0,
        count: 0,
    };

    /// Forget the first `n` input bytes, which the caller dropped.
    pub const fn rebase(&mut self, n: usize) {
        self.pos -= n;
    }

    /// Whole bytes loaded into the bit buffer but not consumed.
    pub const fn buffered_bytes(&self) -> usize {
        (self.count / 8) as usize
    }
}

pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    bits: u64,
    count: u32,
}

impl<'a> Reader<'a> {
    pub const fn new(data: &'a [u8], state: State) -> Self {
        Self {
            data,
            pos: state.pos,
            bits: state.bits,
            count: state.count,
        }
    }

    pub const fn state(&self) -> State {
        State {
            pos: self.pos,
            bits: self.bits,
            count: self.count,
        }
    }

    pub const fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            bits: self.bits,
            count: self.count,
        }
    }

    pub const fn rewind(&mut self, mark: Mark) {
        self.pos = mark.pos;
        self.bits = mark.bits;
        self.count = mark.count;
    }

    /// Top the bit buffer up to at least 56 bits, or with all remaining input.
    #[inline]
    pub fn refill(&mut self) {
        if let Some(word) = self.data.get(self.pos..self.pos + 8) {
            let word = u64::from_le_bytes(word.try_into().unwrap_or([0; 8]));
            self.bits |= word << self.count;
            self.pos += ((63 - self.count) >> 3) as usize;
            self.count |= 0x38;
        } else {
            while self.count <= 56 {
                let Some(&byte) = self.data.get(self.pos) else {
                    break;
                };
                self.bits |= u64::from(byte) << self.count;
                self.pos += 1;
                self.count += 8;
            }
        }
    }

    /// Whether a refill will leave at least 56 bits in the buffer.
    #[inline]
    pub const fn can_refill_fully(&self) -> bool {
        self.pos + 8 <= self.data.len()
    }

    /// The bits in the buffer (zero past the end of the input).
    #[inline]
    pub const fn peek(&self) -> u64 {
        self.bits
    }

    /// How many bits the buffer holds.
    #[inline]
    pub const fn count(&self) -> u32 {
        self.count
    }

    #[inline]
    pub const fn consume(&mut self, n: u32) {
        self.bits >>= n;
        self.count -= n;
    }

    /// Read `n` (at most 32) bits.
    #[inline]
    pub fn read(&mut self, n: u32) -> Step<u32> {
        if self.count < n {
            self.refill();
            if self.count < n {
                return Err(Fail::NeedInput);
            }
        }
        #[allow(clippy::cast_possible_truncation)]
        let value = (self.bits & ((1_u64 << n) - 1)) as u32;
        self.consume(n);
        Ok(value)
    }

    /// Skip to the next byte boundary, failing unless the skipped bits are zero.
    pub fn align_zero(&mut self) -> Step<()> {
        let partial = self.count % 8;
        let bits = self.bits & ((1 << partial) - 1);
        self.consume(partial);
        if bits == 0 {
            Ok(())
        } else {
            Err(Error::InvalidPadding.into())
        }
    }

    /// At a byte boundary, take up to `max` whole bytes: first those in the bit buffer,
    /// then straight from the input. Returns them (copied into `scratch` when they come
    /// from the bit buffer).
    pub fn take_bytes<'s>(&'s mut self, max: usize, scratch: &'s mut [u8; 8]) -> &'s [u8] {
        debug_assert_eq!(self.count % 8, 0);
        if self.count > 0 {
            let n = max.min((self.count / 8) as usize);
            for byte in scratch.iter_mut().take(n) {
                #[allow(clippy::cast_possible_truncation)]
                {
                    *byte = self.bits as u8;
                }
                self.consume(8);
            }
            return &scratch[..n];
        }
        self.bits = 0;
        let n = max.min(self.data.len() - self.pos);
        let bytes = &self.data[self.pos..self.pos + n];
        self.pos += n;
        bytes
    }
}
