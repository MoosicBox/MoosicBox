//! Reading bits, most significant first.

use moosicbox_audio_pipeline::Result;

use crate::corrupt;

/// Reads a syncframe's fields.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> BitReader<'a> {
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    /// The next `count` bits, at most 16.
    #[allow(clippy::cast_possible_truncation)] // 32 bits are left
    pub fn read(&mut self, count: usize) -> Result<u32> {
        debug_assert!(count <= 16);
        let end = self.position + count;
        if end > self.data.len() * 8 {
            return Err(corrupt("the syncframe ends inside its audio"));
        }
        let (first, offset) = (self.position / 8, self.position % 8);
        let mut word = [0; 4];
        for (byte, source) in word.iter_mut().zip(&self.data[first..]) {
            *byte = *source;
        }
        self.position = end;
        let aligned = u64::from(u32::from_be_bytes(word) << offset);
        Ok(((aligned << count) >> 32) as u32)
    }

    /// The next `count` bits, at most 8.
    pub fn read_u8(&mut self, count: usize) -> Result<u8> {
        debug_assert!(count <= 8);
        Ok(self.read(count)?.to_le_bytes()[0])
    }

    /// The next `count` bits as an index.
    pub fn index(&mut self, count: usize) -> Result<usize> {
        Ok(self.read(count)? as usize)
    }

    /// The next bit.
    pub fn flag(&mut self) -> Result<bool> {
        Ok(self.read(1)? == 1)
    }

    /// Passes over `count` bits.
    pub fn skip(&mut self, count: usize) -> Result<()> {
        self.position += count;
        self.read(0).map(|_| ())
    }
}

/// The remainder of `data` by the CRC's polynomial, x¹⁶ + x¹⁵ + x² + 1; 0 for a part of a
/// syncframe that ends with its CRC.
pub fn crc(data: &[u8]) -> u16 {
    data.iter().fold(0, |crc: u16, byte| {
        let [high, low] = crc.to_be_bytes();
        u16::from_be_bytes([low, 0]) ^ CRC_TABLE[usize::from(high ^ byte)]
    })
}

const CRC_TABLE: [u16; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    let mut start = 0_u16;
    while index < table.len() {
        let mut crc = start << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 == 0 {
                crc << 1
            } else {
                crc << 1 ^ 0x8005
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
        start += 1;
    }
    table
};

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn fields_are_read_across_bytes() {
        let mut bits = BitReader::new(&[0b1010_0110, 0xff, 0x00, 0x0f]);
        assert!(bits.flag().unwrap());
        assert_eq!(bits.read(0).unwrap(), 0);
        assert_eq!(bits.read_u8(3).unwrap(), 0b010);
        assert_eq!(bits.read(16).unwrap(), 0b0110_1111_1111_0000);
        bits.skip(8).unwrap();
        assert_eq!(bits.index(4).unwrap(), 15);
        assert_eq!(bits.read(0).unwrap(), 0);
        assert!(bits.read(1).is_err());
        assert!(bits.skip(1).is_err());
    }

    #[test]
    fn a_crc_after_its_data_leaves_nothing() {
        let mut data = b"123456789".to_vec();
        // CRC-16/BUYPASS's check value.
        assert_eq!(crc(&data), 0xfee8);
        data.extend(crc(&data).to_be_bytes());
        assert_eq!(crc(&data), 0);
        data[3] ^= 0x10;
        assert!(crc(&data) != 0);
    }
}
