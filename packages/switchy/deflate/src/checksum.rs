//! The checksums the zlib (Adler-32) and gzip and PNG (CRC-32) framings carry.

// The sums are reduced below the moduli before narrowing; the short names follow the
// published algorithms.
#![allow(clippy::cast_possible_truncation, clippy::many_single_char_names)]

/// CRC-32 (ISO-HDLC: reflected polynomial `0xedb88320`), as gzip and PNG use it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crc32 {
    state: u32,
}

/// Sixteen tables: byte `k` of a 16-byte word advances the remainder by `15 - k` further bytes.
const CRC_TABLES: [[u32; 256]; 16] = crc_tables();

const fn crc_tables() -> [[u32; 256]; 16] {
    let mut tables = [[0_u32; 256]; 16];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
            bit += 1;
        }
        tables[0][byte] = crc;
        byte += 1;
    }
    let mut table = 1;
    while table < 16 {
        let mut byte = 0;
        while byte < 256 {
            let previous = tables[table - 1][byte];
            tables[table][byte] = (previous >> 8) ^ tables[0][(previous & 0xff) as usize];
            byte += 1;
        }
        table += 1;
    }
    tables
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    /// A CRC-32 of no bytes.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: !0 }
    }

    /// Add `bytes` to the checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        let t = &CRC_TABLES;
        let mut crc = self.state;
        let (words, rest) = bytes.as_chunks::<16>();
        for word in words {
            let low = crc ^ u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            crc = t[15][(low & 0xff) as usize]
                ^ t[14][((low >> 8) & 0xff) as usize]
                ^ t[13][((low >> 16) & 0xff) as usize]
                ^ t[12][(low >> 24) as usize]
                ^ t[11][usize::from(word[4])]
                ^ t[10][usize::from(word[5])]
                ^ t[9][usize::from(word[6])]
                ^ t[8][usize::from(word[7])]
                ^ t[7][usize::from(word[8])]
                ^ t[6][usize::from(word[9])]
                ^ t[5][usize::from(word[10])]
                ^ t[4][usize::from(word[11])]
                ^ t[3][usize::from(word[12])]
                ^ t[2][usize::from(word[13])]
                ^ t[1][usize::from(word[14])]
                ^ t[0][usize::from(word[15])];
        }
        for &byte in rest {
            crc = (crc >> 8) ^ t[0][((crc ^ u32::from(byte)) & 0xff) as usize];
        }
        self.state = crc;
    }

    /// The checksum of the bytes added so far.
    #[must_use]
    pub const fn finish(self) -> u32 {
        !self.state
    }

    /// The checksum of the bytes added so far, without consuming the state.
    #[must_use]
    pub const fn value(&self) -> u32 {
        !self.state
    }
}

/// The CRC-32 of `bytes`.
#[must_use]
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(bytes);
    crc.finish()
}

/// Adler-32 (RFC 1950).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adler32 {
    a: u32,
    b: u32,
}

const ADLER_MOD: u32 = 65_521;
/// The most bytes whose sums cannot overflow 32 bits before reduction (zlib's `NMAX`),
/// rounded down to whole 16-byte blocks.
const ADLER_RUN: usize = 5552 / 16 * 16;

impl Default for Adler32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Adler32 {
    /// An Adler-32 of no bytes.
    #[must_use]
    pub const fn new() -> Self {
        Self { a: 1, b: 0 }
    }

    /// Add `bytes` to the checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        let (mut a, mut b) = (u64::from(self.a), u64::from(self.b));
        for run in bytes.chunks(ADLER_RUN) {
            // Per lane j of K 16-byte blocks: p[j] sums the lane's bytes and q[j] sums its
            // running totals, so q[j] weighs block k's byte by K - k. Then
            //   a' = a + sum(p),  b' = b + 16 K a + 16 sum(q) - sum(j p[j]).
            let (blocks, rest) = run.as_chunks::<16>();
            let k = blocks.len() as u64;
            let mut p = [0_u32; 16];
            let mut q = [0_u32; 16];
            for block in blocks {
                for j in 0..16 {
                    p[j] += u32::from(block[j]);
                    q[j] += p[j];
                }
            }
            let sum_p: u64 = p.iter().map(|&v| u64::from(v)).sum();
            let sum_q: u64 = q.iter().map(|&v| u64::from(v)).sum();
            let weighted: u64 = (0..16).map(|j| j as u64 * u64::from(p[j])).sum();
            b += 16 * k * a + 16 * sum_q - weighted;
            a += sum_p;
            for &byte in rest {
                a += u64::from(byte);
                b += a;
            }
            a %= u64::from(ADLER_MOD);
            b %= u64::from(ADLER_MOD);
        }
        self.a = a as u32;
        self.b = b as u32;
    }

    /// The checksum of the bytes added so far.
    #[must_use]
    pub const fn finish(self) -> u32 {
        (self.b << 16) | self.a
    }

    /// The checksum of the bytes added so far, without consuming the state.
    #[must_use]
    pub const fn value(&self) -> u32 {
        (self.b << 16) | self.a
    }
}

/// The Adler-32 of `bytes`.
#[must_use]
pub fn adler32(bytes: &[u8]) -> u32 {
    let mut adler = Adler32::new();
    adler.update(bytes);
    adler.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crc32_bitwise(bytes: &[u8]) -> u32 {
        let mut crc = !0_u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
            }
        }
        !crc
    }

    fn adler32_bytewise(bytes: &[u8]) -> u32 {
        let (mut a, mut b) = (1_u32, 0_u32);
        for &byte in bytes {
            a = (a + u32::from(byte)) % ADLER_MOD;
            b = (b + a) % ADLER_MOD;
        }
        (b << 16) | a
    }

    #[test]
    fn published_check_values() {
        // The "check" values of the CRC catalogue and RFC 1950's example.
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        assert_eq!(adler32(b""), 1);
    }

    #[test]
    fn match_the_definitions_across_lengths_and_splits() {
        let mut seed = 0x9e37_79b9_u32;
        let data: Vec<u8> = (0..40_000)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                // Long runs of 0xff stress Adler-32's overflow bound.
                if i % 20_000 < 12_000 {
                    0xff
                } else {
                    seed as u8
                }
            })
            .collect();
        for len in [0, 1, 15, 16, 17, 255, 5551, 5552, 5553, 11_104, 40_000] {
            let bytes = &data[..len];
            assert_eq!(crc32(bytes), crc32_bitwise(bytes), "crc {len}");
            assert_eq!(adler32(bytes), adler32_bytewise(bytes), "adler {len}");
            for split in [0, len.min(1), len / 3, len.saturating_sub(1)] {
                let mut crc = Crc32::new();
                let mut adler = Adler32::new();
                for part in [&bytes[..split], &bytes[split..]] {
                    crc.update(part);
                    adler.update(part);
                }
                assert_eq!(crc.finish(), crc32_bitwise(bytes));
                assert_eq!(adler.finish(), adler32_bytewise(bytes));
            }
        }
    }
}
