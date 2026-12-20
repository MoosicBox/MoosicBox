//! CRC-32 (gzip, ISO 3309) and Adler-32 (zlib).

#[allow(clippy::cast_possible_truncation)]
const fn crc_table() -> [[u32; 256]; 8] {
    let mut table = [[0u32; 256]; 8];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[0][n] = c;
        n += 1;
    }
    // Slicing-by-8 tables.
    let mut n = 0;
    while n < 256 {
        let mut k = 1;
        while k < 8 {
            let previous = table[k - 1][n];
            table[k][n] = (previous >> 8) ^ table[0][(previous & 0xFF) as usize];
            k += 1;
        }
        n += 1;
    }
    table
}

static CRC: [[u32; 256]; 8] = crc_table();

/// A running CRC-32.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Crc32 {
    state: u32,
}

impl Crc32 {
    /// A CRC of no bytes.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: 0 }
    }

    /// Add `data`.
    pub fn update(&mut self, data: &[u8]) {
        let mut c = !self.state;
        let (chunks, remainder) = data.as_chunks::<8>();
        for chunk in chunks {
            let low = c ^ u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let high = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
            c = CRC[7][(low & 0xFF) as usize]
                ^ CRC[6][((low >> 8) & 0xFF) as usize]
                ^ CRC[5][((low >> 16) & 0xFF) as usize]
                ^ CRC[4][(low >> 24) as usize]
                ^ CRC[3][(high & 0xFF) as usize]
                ^ CRC[2][((high >> 8) & 0xFF) as usize]
                ^ CRC[1][((high >> 16) & 0xFF) as usize]
                ^ CRC[0][(high >> 24) as usize];
        }
        for &byte in remainder {
            c = CRC[0][((c ^ u32::from(byte)) & 0xFF) as usize] ^ (c >> 8);
        }
        self.state = !c;
    }

    /// The CRC so far.
    #[must_use]
    pub const fn value(&self) -> u32 {
        self.state
    }
}

/// The CRC-32 of `data`.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(data);
    crc.value()
}

/// A running Adler-32.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adler32 {
    a: u32,
    b: u32,
}

impl Default for Adler32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Adler32 {
    /// An Adler-32 of no bytes (1).
    #[must_use]
    pub const fn new() -> Self {
        Self { a: 1, b: 0 }
    }

    /// Add `data`.
    pub fn update(&mut self, data: &[u8]) {
        const MOD: u32 = 65_521;
        // 5552 is the most bytes that cannot overflow `b` before reducing.
        for chunk in data.chunks(5552) {
            for &byte in chunk {
                self.a += u32::from(byte);
                self.b += self.a;
            }
            self.a %= MOD;
            self.b %= MOD;
        }
    }

    /// The checksum so far.
    #[must_use]
    pub const fn value(&self) -> u32 {
        (self.b << 16) | self.a
    }
}

/// The Adler-32 of `data`.
#[must_use]
pub fn adler32(data: &[u8]) -> u32 {
    let mut adler = Adler32::new();
    adler.update(data);
    adler.value()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414F_A339
        );
        assert_eq!(adler32(b""), 1);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        // Split updates agree with one update.
        let data: Vec<u8> = (0..100_000u32)
            .map(|i| (i * 7 % 256).to_le_bytes()[0])
            .collect();
        let mut crc = Crc32::new();
        let mut adler = Adler32::new();
        for chunk in data.chunks(777) {
            crc.update(chunk);
            adler.update(chunk);
        }
        assert_eq!(crc.value(), crc32(&data));
        assert_eq!(adler.value(), adler32(&data));
    }
}
