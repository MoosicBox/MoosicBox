//! Bit-level reading and writing of H.264, HEVC and AV1 headers.

use crate::ConfigError;

/// Removes the emulation prevention bytes from the bytes of a NAL unit (EBSP → RBSP):
/// `00 00 03` becomes `00 00`.
#[must_use]
pub fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &byte in nal {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// Inserts emulation prevention bytes (RBSP → EBSP), so no start code appears in a NAL unit.
#[must_use]
pub fn escape(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + 8);
    let mut zeros = 0;
    for &byte in rbsp {
        if zeros >= 2 && byte <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// Reads bits, most significant first.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> BitReader<'a> {
    /// A reader at the first bit of `data`.
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    /// How many bits were read.
    #[must_use]
    pub const fn position(&self) -> usize {
        self.position
    }

    /// Reads one bit.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Truncated`] at the end of the data
    pub fn flag(&mut self) -> Result<bool, ConfigError> {
        let byte = self
            .data
            .get(self.position / 8)
            .ok_or(ConfigError::Truncated)?;
        let bit = (byte >> (7 - self.position % 8)) & 1;
        self.position += 1;
        Ok(bit == 1)
    }

    /// Reads `count` bits, at most 32, as an unsigned number.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Truncated`] if fewer bits are left
    /// * [`ConfigError::Invalid`] if `count` is above 32
    pub fn bits(&mut self, count: u32) -> Result<u32, ConfigError> {
        if count > 32 {
            return Err(ConfigError::Invalid("more than 32 bits in one field"));
        }
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1) | u32::from(self.flag()?);
        }
        Ok(value)
    }

    /// Reads `count` bits, at most 8.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Truncated`] if fewer bits are left
    /// * [`ConfigError::Invalid`] if the value does not fit 8 bits
    pub fn small(&mut self, count: u32) -> Result<u8, ConfigError> {
        u8::try_from(self.bits(count)?).map_err(|_| ConfigError::Invalid("more than 8 bits"))
    }

    /// Skips `count` bits.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Truncated`] if fewer bits are left
    pub const fn skip(&mut self, count: usize) -> Result<(), ConfigError> {
        if count > self.data.len() * 8 - self.position {
            return Err(ConfigError::Truncated);
        }
        self.position += count;
        Ok(())
    }

    /// Reads an unsigned Exp-Golomb code (`ue(v)`; AV1's `uvlc()` is the same code).
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Truncated`] at the end of the data
    /// * [`ConfigError::Invalid`] if the value exceeds 32 bits
    pub fn ue(&mut self) -> Result<u32, ConfigError> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return Err(ConfigError::Invalid("Exp-Golomb code above 32 bits"));
            }
        }
        Ok((1_u32 << zeros) - 1 + self.bits(zeros)?)
    }

    /// Reads a signed Exp-Golomb code (`se(v)`).
    ///
    /// # Errors
    ///
    /// * [`ConfigError::Truncated`] at the end of the data
    /// * [`ConfigError::Invalid`] if the value exceeds 32 bits
    pub fn se(&mut self) -> Result<i32, ConfigError> {
        let code = i64::from(self.ue()?);
        let magnitude = (code + 1) / 2;
        let value = if code % 2 == 1 { magnitude } else { -magnitude };
        i32::try_from(value).map_err(|_| ConfigError::Invalid("Exp-Golomb code above 32 bits"))
    }
}

/// Writes bits, most significant first.
#[derive(Debug, Clone, Default)]
pub struct BitWriter {
    data: Vec<u8>,
    bit_len: usize,
}

impl BitWriter {
    /// An empty writer.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            data: Vec::new(),
            bit_len: 0,
        }
    }

    /// How many bits were written.
    #[must_use]
    pub const fn bit_len(&self) -> usize {
        self.bit_len
    }

    /// Writes one bit.
    pub fn flag(&mut self, bit: bool) -> &mut Self {
        if self.bit_len.is_multiple_of(8) {
            self.data.push(0);
        }
        if bit && let Some(last) = self.data.last_mut() {
            *last |= 0x80 >> (self.bit_len % 8);
        }
        self.bit_len += 1;
        self
    }

    /// Writes the low `count` bits of `value`; bits above the 32nd are zero.
    pub fn bits(&mut self, count: u32, value: u32) -> &mut Self {
        for shift in (0..count).rev() {
            self.flag(value.checked_shr(shift).unwrap_or(0) & 1 == 1);
        }
        self
    }

    /// Writes an unsigned Exp-Golomb code (`ue(v)`).
    pub fn ue(&mut self, value: u32) -> &mut Self {
        let code = u64::from(value) + 1;
        let length = 64 - code.leading_zeros();
        for _ in 1..length {
            self.flag(false);
        }
        for shift in (0..length).rev() {
            self.flag((code >> shift) & 1 == 1);
        }
        self
    }

    /// Writes a signed Exp-Golomb code (`se(v)`). `i32::MIN` has no 32-bit code and is written
    /// as its neighbour.
    pub fn se(&mut self, value: i32) -> &mut Self {
        let magnitude = value.unsigned_abs().min(i32::MAX.unsigned_abs());
        self.ue(if value > 0 {
            magnitude * 2 - 1
        } else {
            magnitude * 2
        })
    }

    /// Writes the RBSP trailing bits: a one, then zeros to the byte's end.
    pub fn trailing(&mut self) -> &mut Self {
        self.flag(true).align()
    }

    /// Writes zeros to the byte's end.
    pub fn align(&mut self) -> &mut Self {
        while !self.bit_len.is_multiple_of(8) {
            self.flag(false);
        }
        self
    }

    /// The bytes written, the last one filled up with zeros.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn numbers_round_trip() {
        let mut writer = BitWriter::new();
        writer.bits(3, 5).flag(true).bits(32, 0xDEAD_BEEF);
        let unsigned = [0, 1, 2, 7, 8, 255, 65_535, u32::MAX - 1];
        let signed = [0, 1, -1, 2, -2, 26, -26, i32::MAX, -i32::MAX];
        for value in unsigned {
            writer.ue(value);
        }
        for value in signed {
            writer.se(value);
        }
        let length = writer.bit_len();
        writer.trailing();
        let bytes = writer.into_bytes();
        let mut reader = BitReader::new(&bytes);
        assert_eq!(reader.bits(3), Ok(5));
        assert_eq!(reader.flag(), Ok(true));
        assert_eq!(reader.bits(32), Ok(0xDEAD_BEEF));
        for value in unsigned {
            assert_eq!(reader.ue(), Ok(value));
        }
        for value in signed {
            assert_eq!(reader.se(), Ok(value));
        }
        assert_eq!(reader.position(), length);
        assert_eq!(reader.flag(), Ok(true));
    }

    #[test]
    fn reading_past_the_end_fails() {
        let mut reader = BitReader::new(&[0xFF]);
        assert_eq!(reader.bits(9), Err(ConfigError::Truncated));
        let mut reader = BitReader::new(&[0xFF]);
        assert_eq!(reader.skip(9), Err(ConfigError::Truncated));
        assert_eq!(reader.skip(8), Ok(()));
        assert_eq!(reader.flag(), Err(ConfigError::Truncated));
        assert!(matches!(
            BitReader::new(&[0; 8]).ue(),
            Err(ConfigError::Invalid(_))
        ));
        assert!(matches!(
            BitReader::new(&[0; 8]).bits(33),
            Err(ConfigError::Invalid(_))
        ));
    }

    #[test]
    fn emulation_prevention_round_trips() {
        for rbsp in [
            vec![0, 0, 0, 0, 0, 1],
            vec![0, 0, 1],
            vec![0, 0, 2, 0, 0, 3],
            vec![0, 0, 4, 9],
            vec![],
        ] {
            let ebsp = escape(&rbsp);
            assert!(
                !ebsp.windows(3).any(|w| w[0] == 0 && w[1] == 0 && w[2] < 3),
                "{ebsp:?}"
            );
            assert_eq!(unescape(&ebsp), rbsp);
        }
        assert_eq!(escape(&[0, 0, 1]), [0, 0, 3, 1]);
        assert_eq!(escape(&[0, 0, 4]), [0, 0, 4]);
    }
}
