//! Checksums in portable Rust: the definition every hardware tier must reproduce, and the code
//! that takes short inputs and the tails the vector loops leave.

use super::ADLER_MOD;

/// The most bytes whose sums cannot overflow 32 bits before reduction (zlib's `NMAX`),
/// rounded down to whole 16-byte blocks.
const ADLER_RUN: usize = 5552 / 16 * 16;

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

/// The CRC-32 state after `bytes`, from the state `crc`: sixteen bytes per step by table lookup.
pub(super) fn crc32(mut crc: u32, bytes: &[u8]) -> u32 {
    let t = &CRC_TABLES;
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
    crc
}

/// The Adler-32 sums after `bytes`, from the sums `a` and `b` (each below the modulus).
pub(super) fn adler32(a: u32, b: u32, bytes: &[u8]) -> (u32, u32) {
    let (mut a, mut b) = (u64::from(a), u64::from(b));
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
    (a as u32, b as u32)
}
