//! Bit readers: forward little-endian (FSE table descriptions) and backward (the FSE and
//! Huffman bitstreams, read from their last byte towards their first).

use crate::Error;

/// Reads bits LSB-first from the start of a slice.
pub struct Forward<'a> {
    data: &'a [u8],
    /// Position in bits.
    pos: usize,
}

impl<'a> Forward<'a> {
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// The next `n` (at most 25) bits without consuming them, zero past the end.
    pub fn peek(&self, n: u32) -> u32 {
        let byte = self.pos / 8;
        let mut word = [0_u8; 4];
        let available = self.data.len().saturating_sub(byte).min(4);
        word[..available].copy_from_slice(&self.data[byte..byte + available]);
        (u32::from_le_bytes(word) >> (self.pos % 8)) & ((1 << n) - 1)
    }

    pub const fn consume(&mut self, n: u32) -> Result<(), Error> {
        self.pos += n as usize;
        if self.pos > self.data.len() * 8 {
            Err(Error::Corrupt)
        } else {
            Ok(())
        }
    }

    pub fn read(&mut self, n: u32) -> Result<u32, Error> {
        let value = self.peek(n);
        self.consume(n)?;
        Ok(value)
    }

    /// Whole bytes used so far (a partial byte counts as used).
    pub const fn bytes_used(&self) -> usize {
        self.pos.div_ceil(8)
    }
}

/// Reads a bitstream backwards: from the bit below the final 1-bit of the last byte,
/// towards the first byte, most significant bits first.
pub struct Backward<'a> {
    data: &'a [u8],
    /// Bytes not yet loaded: `data[..pos]`.
    pos: usize,
    /// The low `count` bits are unread; the highest of them is next.
    bits: u64,
    count: u32,
    /// Bits requested past the start of the stream (read as zeros).
    overflow: bool,
}

impl<'a> Backward<'a> {
    /// A reader over `data`, which must end in a byte holding the end marker.
    pub fn new(data: &'a [u8]) -> Result<Self, Error> {
        let &last = data.last().ok_or(Error::Corrupt)?;
        if last == 0 {
            return Err(Error::Corrupt);
        }
        // The marker bit stays above the unread bits, where reads mask it off.
        let mut reader = Self {
            data,
            pos: data.len() - 1,
            bits: u64::from(last),
            count: last.ilog2(),
            overflow: false,
        };
        reader.refill();
        Ok(reader)
    }

    /// Load bytes until at least 56 bits are buffered or the input is exhausted. Bits
    /// above the unread ones are garbage; reads mask them off.
    #[inline]
    pub fn refill(&mut self) {
        if self.count <= 55 && self.pos >= 8 {
            let take = (63 - self.count) / 8;
            let word = u64::from_le_bytes(
                self.data[self.pos - 8..self.pos]
                    .try_into()
                    .unwrap_or([0; 8]),
            );
            // The `take` bytes just below `pos`, the last of them most significant.
            self.bits = (self.bits << (take * 8)) | (word >> (64 - take * 8));
            self.count += take * 8;
            self.pos -= take as usize;
            return;
        }
        while self.count <= 55 && self.pos > 0 {
            self.pos -= 1;
            self.bits = (self.bits << 8) | u64::from(self.data[self.pos]);
            self.count += 8;
        }
    }

    /// Read `n` (at most 56) bits, as zeros past the start (noting the overflow).
    #[inline]
    pub fn read(&mut self, n: u32) -> u64 {
        if n == 0 {
            return 0;
        }
        if self.count < n {
            self.refill();
            if self.count < n {
                // Past the start: pad with zeros.
                self.overflow = true;
                let value = self.bits << (n - self.count);
                self.count = 0;
                return value & ((1 << n) - 1);
            }
        }
        self.count -= n;
        (self.bits >> self.count) & ((1 << n) - 1)
    }

    /// Refill and report whether at least 56 bits are now buffered.
    #[inline]
    pub fn refill_full(&mut self) -> bool {
        self.refill();
        self.count >= 56
    }

    /// The next `n` bits, which must be buffered (after [`Backward::refill_full`]).
    #[inline]
    pub const fn peek_buffered(&self, n: u32) -> u64 {
        (self.bits >> (self.count - n)) & ((1 << n) - 1)
    }

    /// Consume `n` buffered bits.
    #[inline]
    pub const fn consume_buffered(&mut self, n: u32) {
        self.count -= n;
    }

    /// The next `n` bits without consuming them (zero-padded past the start).
    #[inline]
    pub fn peek(&mut self, n: u32) -> u64 {
        if self.count < n {
            self.refill();
            if self.count < n {
                return (self.bits << (n - self.count)) & ((1 << n) - 1);
            }
        }
        (self.bits >> (self.count - n)) & ((1 << n) - 1)
    }

    /// Consume `n` bits already examined with [`Backward::peek`].
    #[inline]
    pub const fn consume(&mut self, n: u32) {
        if self.count < n {
            self.overflow = true;
            self.count = 0;
        } else {
            self.count -= n;
        }
    }

    /// Whether more bits were read than the stream holds.
    pub const fn overflowed(&self) -> bool {
        self.overflow
    }

    /// Unread bits.
    #[cfg(test)]
    pub const fn remaining(&self) -> usize {
        self.count as usize + self.pos * 8
    }

    /// Whether every bit has been read, exactly.
    pub const fn finished(&self) -> bool {
        !self.overflow && self.count == 0 && self.pos == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backward_reads_from_the_marker_down() {
        // The RFC 8878 example: "0145" Huffman-coded as 00010000 00001101.
        let data = [0b0001_0000, 0b0000_1101];
        let mut reader = Backward::new(&data).unwrap();
        assert_eq!(reader.read(1), 1); // '0'
        assert_eq!(reader.read(2), 0b01); // '1'
        assert_eq!(reader.read(4), 0b0001); // '4'
        assert_eq!(reader.read(4), 0b0000); // '5'
        assert!(reader.finished());
        assert_eq!(reader.read(1), 0);
        assert!(reader.overflowed());
    }

    #[test]
    fn backward_refill_matches_byte_at_a_time() {
        let data: Vec<u8> = (1..=40_u8).map(|i| i.wrapping_mul(37) | 1).collect();
        let mut fast = Backward::new(&data).unwrap();
        let mut bits = Vec::new();
        while fast.remaining() > 0 {
            bits.push(fast.read(3));
        }
        // Reference: expand the bits by hand.
        let mut all = Vec::new();
        for &byte in data.iter().rev() {
            for i in (0..8).rev() {
                all.push(u64::from(byte >> i & 1));
            }
        }
        let skip = all.iter().position(|&b| b == 1).unwrap() + 1;
        let useful = &all[skip..];
        let mut expected = Vec::new();
        for chunk in useful.chunks(3) {
            let mut v = 0;
            for i in 0..3 {
                v = (v << 1) | chunk.get(i).copied().unwrap_or(0);
            }
            expected.push(v);
        }
        assert_eq!(bits, expected);
    }
}
