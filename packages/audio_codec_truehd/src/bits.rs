//! A bounds-checked, most-significant-bit-first reader, and the format's checksums.

use crate::TrueHdError;

/// Reads bits from a byte slice. Every read past the end is an error.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> BitReader<'a> {
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    /// The position in bits from the start of the slice.
    pub const fn position(&self) -> usize {
        self.position
    }

    pub const fn remaining(&self) -> usize {
        self.data.len() * 8 - self.position
    }

    /// The next 32 bits, padded with zeros past the end.
    fn peek32(&self) -> u32 {
        let rest = self.data.get(self.position / 8..).unwrap_or_default();
        let word = rest.first_chunk().copied().unwrap_or_else(|| {
            let mut word = [0; 8];
            word[..rest.len()].copy_from_slice(rest);
            word
        });
        #[allow(clippy::cast_possible_truncation)]
        let value = (u64::from_be_bytes(word) << (self.position % 8) >> 32) as u32;
        value
    }

    /// The next 9 bits, padded with zeros past the end.
    pub fn peek9(&self) -> usize {
        (self.peek32() >> 23) as usize
    }

    /// Reads up to 32 bits.
    pub fn read(&mut self, bits: u32) -> Result<u32, TrueHdError> {
        debug_assert!(bits <= 32);
        let value = self.peek32().checked_shr(32 - bits).unwrap_or_default();
        self.skip(bits as usize)?;
        Ok(value)
    }

    pub fn read_usize(&mut self, bits: u32) -> Result<usize, TrueHdError> {
        Ok(self.read(bits)? as usize)
    }

    pub fn flag(&mut self) -> Result<bool, TrueHdError> {
        Ok(self.read(1)? != 0)
    }

    /// Reads a two's complement number of up to 32 bits.
    #[allow(clippy::cast_possible_wrap)]
    pub fn read_signed(&mut self, bits: u32) -> Result<i32, TrueHdError> {
        let value = self.read(bits)?;
        let shift = 32 - bits;
        Ok(value.checked_shl(shift).unwrap_or_default() as i32 >> shift.min(31))
    }

    pub const fn skip(&mut self, bits: usize) -> Result<(), TrueHdError> {
        if bits > self.remaining() {
            return Err(TrueHdError::Truncated);
        }
        self.position += bits;
        Ok(())
    }

    /// The checksum of restart headers, over the bits from `start` to here.
    pub fn restart_checksum(&self, start: usize) -> u8 {
        (start..self.position).fold(0, |crc, position| {
            let bit = self.data[position / 8] >> (7 - position % 8) & 1;
            step(crc, 0x1d) ^ bit
        })
    }
}

/// Multiplies a remainder by x, modulo the polynomial.
const fn step(crc: u8, polynomial: u8) -> u8 {
    (crc << 1) ^ if crc & 0x80 == 0 { 0 } else { polynomial }
}

/// The remainders of all bytes followed by eight zeros, for substreams.
static SUBSTREAM_CRC: [u8; 256] = {
    let mut table = [0; 256];
    let mut byte = 0_u8;
    loop {
        let mut crc = byte;
        let mut bit = 0;
        while bit < 8 {
            crc = step(crc, 0x63);
            bit += 1;
        }
        table[byte as usize] = crc;
        if byte == u8::MAX {
            break table;
        }
        byte += 1;
    }
};

/// The checksum at the end of a substream.
pub fn substream_checksum(data: &[u8]) -> u8 {
    data.iter()
        .fold(0xa2, |crc, &byte| SUBSTREAM_CRC[usize::from(crc)] ^ byte)
}

/// The checksum at the end of a major sync.
pub fn sync_checksum(data: &[u8]) -> u16 {
    data.iter().fold(0, |crc, &byte| {
        (0..8).fold(crc, |crc, _| {
            (crc << 1) ^ if crc & 0x8000 == 0 { 0 } else { 0x2d }
        }) ^ u16::from(byte)
    })
}

/// All bytes combined with exclusive or.
pub fn parity(data: &[u8]) -> u8 {
    data.iter().fold(0, |parity, byte| parity ^ byte)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reads_across_bytes_and_refuses_to_pass_the_end() {
        let mut bits = BitReader::new(&[0b1010_0000, 0xff, 0x01]);
        assert_eq!(bits.read(0).unwrap(), 0);
        assert_eq!(bits.read_signed(0).unwrap(), 0);
        assert_eq!(bits.read(3).unwrap(), 0b101);
        assert_eq!(bits.peek9(), 0b0_0000_1111);
        assert_eq!(bits.read(9).unwrap(), 0b0_0000_1111);
        assert_eq!(bits.read_signed(4).unwrap(), -1);
        assert_eq!(bits.remaining(), 8);
        assert_eq!(bits.read(9), Err(TrueHdError::Truncated));
        assert_eq!(bits.read(8).unwrap(), 1);
        assert_eq!(bits.read(1), Err(TrueHdError::Truncated));
    }

    #[test]
    fn reads_whole_words() {
        let mut bits = BitReader::new(&[0xff, 0xff, 0xff, 0xfe, 0x80]);
        assert_eq!(bits.read_signed(32).unwrap(), -2);
        assert_eq!(bits.read(1).unwrap(), 1);
    }

    #[test]
    fn a_checksum_is_the_remainder_of_the_data() {
        // Data that is the polynomial itself leaves nothing.
        assert_eq!(sync_checksum(&[0x01, 0x00, 0x2d]), 0);
        let mut bits = BitReader::new(&[0x80 | 0x1d >> 1, 0x80]);
        bits.skip(9).unwrap();
        assert_eq!(bits.restart_checksum(0), 0);
        // With no data, the initial value is left.
        assert_eq!(substream_checksum(&[]), 0xa2);
        assert_eq!(substream_checksum(&[0, 0]), {
            let byte = |crc| (0..8).fold(crc, |crc, _| step(crc, 0x63));
            byte(byte(0xa2))
        });
    }
}
