//! A bounds-checked, most-significant-bit-first reader.

use crate::DtsError;

/// Reads bits from a byte slice. Every read past the end is an error, so a damaged stream
/// can't make the decoder read outside its frame or loop on zeros.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
    end: usize,
}

impl<'a> BitReader<'a> {
    pub const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            position: 0,
            end: data.len() * 8,
        }
    }

    /// The position in bits from the start of the slice.
    pub const fn position(&self) -> usize {
        self.position
    }

    pub const fn remaining(&self) -> usize {
        self.end - self.position
    }

    /// The next 32 bits, left-justified, padded with zeros past the end.
    fn peek32(&self) -> u32 {
        let byte = self.position / 8;
        let mut word = [0_u8; 8];
        let available = self.data.get(byte..).unwrap_or_default();
        let len = available.len().min(8);
        word[..len].copy_from_slice(&available[..len]);
        #[allow(clippy::cast_possible_truncation)]
        let value = (u64::from_be_bytes(word) << (self.position % 8) >> 32) as u32;
        value
    }

    /// The next 16 bits, padded with zeros past the end.
    #[allow(clippy::cast_possible_truncation)]
    pub fn peek16(&self) -> u16 {
        (self.peek32() >> 16) as u16
    }

    /// Reads up to 32 bits.
    pub fn read(&mut self, bits: u32) -> Result<u32, DtsError> {
        debug_assert!(bits <= 32);
        if bits == 0 {
            return Ok(0);
        }
        let value = self.peek32() >> (32 - bits);
        self.skip(bits as usize)?;
        Ok(value)
    }

    pub fn read_usize(&mut self, bits: u32) -> Result<usize, DtsError> {
        Ok(self.read(bits)? as usize)
    }

    pub fn flag(&mut self) -> Result<bool, DtsError> {
        Ok(self.read(1)? != 0)
    }

    /// Reads a two's complement number of up to 32 bits.
    #[allow(clippy::cast_possible_wrap)]
    pub fn read_signed(&mut self, bits: u32) -> Result<i32, DtsError> {
        if bits == 0 {
            return Ok(0);
        }
        let shift = 32 - bits;
        Ok((self.read(bits)? << shift) as i32 >> shift)
    }

    /// Counts zeros up to the next one bit, and consumes both.
    pub fn read_unary(&mut self) -> Result<u32, DtsError> {
        let mut count = 0;
        loop {
            let zeros = self.peek32().leading_zeros();
            if zeros < 32 {
                self.skip(zeros as usize + 1)?;
                return Ok(count + zeros);
            }
            self.skip(32)?;
            count += 32;
        }
    }

    pub const fn skip(&mut self, bits: usize) -> Result<(), DtsError> {
        if bits > self.remaining() {
            return Err(DtsError::Truncated);
        }
        self.position += bits;
        Ok(())
    }

    /// Moves forward to a position; moving backward means the data before it overran.
    pub const fn seek(&mut self, position: usize) -> Result<(), DtsError> {
        if position < self.position || position > self.end {
            return Err(DtsError::Truncated);
        }
        self.position = position;
        Ok(())
    }

    /// Moves forward to a multiple of `bits` from the start of the slice.
    pub const fn align(&mut self, bits: usize) -> Result<(), DtsError> {
        self.seek(self.position.next_multiple_of(bits))
    }
}

/// CRC-16 with polynomial 0x1021 and initial value 0xffff (annex B). Data followed by its own
/// check word yields zero.
pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0xffff, |crc, &byte| {
        (0..8).fold(crc ^ (u16::from(byte) << 8), |crc, _| {
            if crc & 0x8000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x1021
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reads_across_bytes_and_refuses_to_pass_the_end() {
        let mut bits = BitReader::new(&[0b1010_0000, 0xff, 0x01]);
        assert_eq!(bits.read(3).unwrap(), 0b101);
        assert_eq!(bits.read(9).unwrap(), 0b0_0000_1111);
        assert_eq!(bits.read_signed(4).unwrap(), -1);
        assert_eq!(bits.read_unary().unwrap(), 7);
        assert_eq!(bits.remaining(), 0);
        assert!(matches!(bits.read(1), Err(DtsError::Truncated)));
        assert!(matches!(bits.read_unary(), Err(DtsError::Truncated)));
    }

    #[test]
    fn seeking_backward_is_an_error() {
        let mut bits = BitReader::new(&[0; 8]);
        bits.skip(33).unwrap();
        assert!(bits.seek(32).is_err());
        bits.align(32).unwrap();
        assert_eq!(bits.position(), 64);
        assert!(bits.seek(65).is_err());
    }

    #[test]
    fn crc_of_data_and_its_check_word_is_zero() {
        // The CRC-16/CCITT-FALSE check value.
        assert_eq!(crc16(b"123456789"), 0x29b1);
        assert_eq!(crc16(b"123456789\x29\xb1"), 0);
    }
}
