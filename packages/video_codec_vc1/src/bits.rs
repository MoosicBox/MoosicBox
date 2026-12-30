//! Reading bits, and the variable-length codes in them.

use crate::tables::Code;

/// Bits looked up at once; longer codes continue in a second table.
const FIRST_BITS: u32 = 9;

/// A reader of big-endian bits.
///
/// Past the end it reads zeros and counts, so that a decoding loop has to look at
/// [`overrun`](Self::overrun) only now and then.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    /// In bits.
    position: usize,
}

impl<'a> BitReader<'a> {
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    /// The next 32 bits without taking them.
    #[inline]
    pub fn peek32(&self) -> u32 {
        let byte = self.position / 8;
        let shift = self.position % 8;
        let word = self
            .data
            .get(byte..)
            .and_then(|rest| rest.first_chunk::<8>())
            .map_or_else(|| self.peek_end(byte), |bytes| u64::from_be_bytes(*bytes));
        ((word << shift) >> 32) as u32
    }

    /// Eight bytes near the end of the data, filled up with zeros.
    #[cold]
    fn peek_end(&self, byte: usize) -> u64 {
        let mut bytes = [0; 8];
        if let Some(rest) = self.data.get(byte..) {
            bytes[..rest.len()].copy_from_slice(rest);
        }
        u64::from_be_bytes(bytes)
    }

    #[inline]
    pub const fn skip(&mut self, bits: u32) {
        self.position += bits as usize;
    }

    /// The next `bits` bits, at most 32.
    #[inline]
    pub fn read(&mut self, bits: u32) -> u32 {
        if bits == 0 {
            return 0;
        }
        let value = self.peek32() >> (32 - bits);
        self.skip(bits);
        value
    }

    #[inline]
    pub fn flag(&mut self) -> bool {
        self.read(1) != 0
    }

    /// Counts the ones before the next zero, at most `most`, and takes them and the zero.
    /// Without a zero among them, only the `most` ones are taken.
    pub fn ones(&mut self, most: u32) -> u32 {
        let mut count = 0;
        while count < most && self.flag() {
            count += 1;
        }
        count
    }

    /// Whether more bits were taken than there are.
    pub const fn overrun(&self) -> bool {
        self.position > self.data.len() * 8
    }
}

/// A table that decodes one set of variable-length codes.
pub struct Vlc {
    /// `value << 8 | length`. In the first table, a length above [`FIRST_BITS`] gives instead
    /// the start of a second table, which has as many more bits as the length says.
    entries: Vec<u32>,
}

impl Vlc {
    pub fn new(codes: &[Code]) -> Self {
        let mut entries = vec![0_u32; 1 << FIRST_BITS];
        for &(value, code, length) in codes {
            let length = u32::from(length);
            if length <= FIRST_BITS {
                let start = (code as usize) << (FIRST_BITS - length);
                let count = 1 << (FIRST_BITS - length);
                entries[start..start + count].fill(u32::from(value) << 8 | length);
            }
        }
        // Long codes, by their first bits.
        for prefix in 0..1_u32 << FIRST_BITS {
            let long = codes.iter().filter(|(_, code, length)| {
                u32::from(*length) > FIRST_BITS
                    && code >> (u32::from(*length) - FIRST_BITS) == prefix
            });
            let Some(longest) = long.clone().map(|(_, _, length)| u32::from(*length)).max() else {
                continue;
            };
            let more = longest - FIRST_BITS;
            let start = entries.len();
            entries[prefix as usize] = (start as u32) << 8 | longest;
            entries.resize(start + (1 << more), 0);
            for &(value, code, length) in long {
                let length = u32::from(length);
                let rest = code & ((1 << (length - FIRST_BITS)) - 1);
                let first = start + ((rest as usize) << (longest - length));
                let count = 1 << (longest - length);
                entries[first..first + count].fill(u32::from(value) << 8 | length);
            }
        }
        Self { entries }
    }

    /// The value of the next code. Bits that are no code give 0 and are passed over; the
    /// tables of VC-1 leave next to no such bits.
    #[inline]
    pub fn read(&self, bits: &mut BitReader<'_>) -> u16 {
        let next = bits.peek32();
        let mut entry = self.entries[(next >> (32 - FIRST_BITS)) as usize];
        let mut length = entry & 0xff;
        if length > FIRST_BITS {
            let more = length - FIRST_BITS;
            let index = (next << FIRST_BITS) >> (32 - more);
            entry = self.entries[(entry >> 8) as usize + index as usize];
            length = entry & 0xff;
        }
        bits.skip(length.max(1));
        (entry >> 8) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tables::{AC_SETS, DC_DIFFERENTIAL, INTERLACED_CBPCY, ONE_REFERENCE_MV};

    #[test]
    fn bits_come_in_order_and_zeros_follow_the_end() {
        let mut bits = BitReader::new(&[0b1010_0101, 0xff, 0x01]);
        assert!(bits.flag());
        assert_eq!(bits.read(3), 0b010);
        assert_eq!(bits.read(12), 0b0101_1111_1111);
        assert_eq!(bits.read(0), 0);
        assert_eq!(bits.read(8), 1);
        assert!(!bits.overrun());
        assert_eq!(bits.read(32), 0);
        assert!(bits.overrun());
        assert_eq!(bits.peek32(), 0);
    }

    #[test]
    fn ones_stop_at_the_zero_or_the_limit() {
        let mut bits = BitReader::new(&[0b1101_1110]);
        assert_eq!(bits.ones(4), 2);
        assert_eq!(bits.ones(3), 3);
        assert_eq!(bits.read(2), 0b10);
    }

    #[test]
    fn every_code_decodes_to_its_value() {
        let sets = AC_SETS
            .iter()
            .map(|set| set.codes)
            .chain(DC_DIFFERENTIAL)
            .chain(INTERLACED_CBPCY)
            .chain(ONE_REFERENCE_MV);
        for codes in sets {
            let vlc = Vlc::new(codes);
            for &(value, code, length) in codes {
                let data = (code << (32 - u32::from(length))).to_be_bytes();
                let mut bits = BitReader::new(&data);
                assert_eq!(vlc.read(&mut bits), value);
                assert_eq!(bits.position, usize::from(length));
            }
        }
    }
}
