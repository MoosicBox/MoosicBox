//! A bit reader over one slice or header, most significant bit first.

/// Reads bits from a byte slice through a 64-bit cache.
///
/// Reading past the end yields zeros, which no variable-length code accepts for long, and is
/// reported by [`BitReader::overrun`]; there is no failing path in the hot loop.
pub struct BitReader<'a> {
    data: &'a [u8],
    /// The next byte to load. Runs past `data.len()` once the padding zeros are being read.
    pos: usize,
    /// The next bits, left-aligned. Bits below the valid ones are either zero or already the
    /// right stream bits, so loading them again changes nothing.
    cache: u64,
    /// How many bits of `cache` are valid.
    valid: u32,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        let mut reader = Self {
            data,
            pos: 0,
            cache: 0,
            valid: 0,
        };
        reader.refill();
        reader
    }

    /// Makes at least 56 bits available to `peek` and `skip`.
    #[inline]
    pub fn refill(&mut self) {
        let word = self
            .data
            .get(self.pos..)
            .and_then(|rest| rest.first_chunk::<8>())
            .map_or_else(|| self.tail(), |bytes| u64::from_be_bytes(*bytes));
        self.cache |= word >> self.valid;
        self.pos += ((63 - self.valid) >> 3) as usize;
        self.valid |= 0x38; // 56
    }

    /// The last bytes, padded with zeros.
    #[cold]
    fn tail(&self) -> u64 {
        let mut bytes = [0; 8];
        if let Some(rest) = self.data.get(self.pos..) {
            for (to, from) in bytes.iter_mut().zip(rest) {
                *to = *from;
            }
        }
        u64::from_be_bytes(bytes)
    }

    /// The next `count` bits (1 to 32) without consuming them. At most 56 bits may be peeked
    /// and skipped between two refills.
    #[inline]
    #[allow(clippy::cast_possible_truncation)] // at most 32 bits are left
    pub const fn peek(&self, count: u32) -> u32 {
        (self.cache >> (64 - count)) as u32
    }

    #[inline]
    pub const fn skip(&mut self, count: u32) {
        self.cache <<= count;
        self.valid -= count;
    }

    /// Consumes `count` bits (0 to 32), refilling first.
    #[inline]
    pub fn read(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        self.refill();
        let value = self.peek(count);
        self.skip(count);
        value
    }

    #[inline]
    pub fn flag(&mut self) -> bool {
        self.read(1) == 1
    }

    /// Whether more bits were consumed than there were.
    pub const fn overrun(&self) -> bool {
        self.pos * 8 - self.valid as usize > self.data.len() * 8
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn reads_across_refills() {
        let data: Vec<u8> = (0..32).collect();
        let mut reader = BitReader::new(&data);
        let mut expected = data
            .iter()
            .flat_map(|byte| (0..8).rev().map(move |i| byte >> i & 1));
        for count in [1, 3, 7, 13, 32, 5, 11, 24, 32, 31, 32, 32, 32, 1] {
            let want = (0..count).fold(0_u32, |acc, _| {
                acc << 1 | u32::from(expected.next().unwrap())
            });
            assert_eq!(reader.read(count), want);
        }
        assert!(!reader.overrun());
        assert_eq!(expected.next(), None);
    }

    #[test]
    fn past_the_end_is_zeros_and_an_overrun() {
        let mut reader = BitReader::new(&[0xff]);
        assert_eq!(reader.read(8), 0xff);
        assert!(!reader.overrun());
        assert_eq!(reader.read(0), 0);
        assert!(!reader.overrun());
        assert!(!reader.flag());
        assert!(reader.overrun());
        for _ in 0..100 {
            assert_eq!(reader.read(32), 0);
        }
        assert_eq!(BitReader::new(&[]).peek(32), 0);
    }
}
