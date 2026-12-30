//! The variable-length codes of ISO/IEC 13818-2 Annex B, scan orders, and default matrices.
//!
//! Codes are written as the bit strings of the standard and expanded into lookup tables at
//! compile time, where two codes that overlap fail the build.

/// One lookup-table slot: the decoded value and the code's length, 0 where no code matches.
#[derive(Clone, Copy)]
pub struct Entry {
    pub value: u8,
    pub len: u8,
}

/// A table indexed by the next `log2(N)` bits.
pub struct Vlc<const N: usize>([Entry; N]);

impl<const N: usize> Vlc<N> {
    pub const BITS: u32 = N.ilog2();

    const fn new(codes: &[(&str, u8)]) -> Self {
        let mut entries = [Entry { value: 0, len: 0 }; N];
        let mut i = 0;
        while i < codes.len() {
            let (first, count, len) = expand(codes[i].0, Self::BITS);
            let mut slot = first;
            while slot < first + count {
                assert!(entries[slot].len == 0, "overlapping codes");
                entries[slot] = Entry {
                    value: codes[i].1,
                    len,
                };
                slot += 1;
            }
            i += 1;
        }
        Self(entries)
    }

    /// The entry for the next [`Self::BITS`] bits.
    #[inline]
    pub const fn get(&self, bits: u32) -> Entry {
        self.0[bits as usize & (N - 1)]
    }
}

/// The first index, the number of indexes, and the length of bit string `code` in a table of
/// `bits` index bits.
#[allow(clippy::cast_possible_truncation)] // codes are at most 16 bits
const fn expand(code: &str, bits: u32) -> (usize, usize, u8) {
    let code = code.as_bytes();
    let mut value = 0;
    let mut i = 0;
    while i < code.len() {
        value = value << 1 | (code[i] - b'0') as usize;
        i += 1;
    }
    let shift = bits as usize - code.len();
    (value << shift, 1 << shift, code.len() as u8)
}

/// `macroblock_address_increment` (Table B-1); [`INCREMENT_ESCAPE`] adds 33 and
/// [`INCREMENT_STUFFING`] (MPEG-1) adds nothing.
pub static ADDRESS_INCREMENT: Vlc<2048> = Vlc::new(&[
    ("1", 1),
    ("011", 2),
    ("010", 3),
    ("0011", 4),
    ("0010", 5),
    ("00011", 6),
    ("00010", 7),
    ("0000111", 8),
    ("0000110", 9),
    ("00001011", 10),
    ("00001010", 11),
    ("00001001", 12),
    ("00001000", 13),
    ("00000111", 14),
    ("00000110", 15),
    ("0000010111", 16),
    ("0000010110", 17),
    ("0000010101", 18),
    ("0000010100", 19),
    ("0000010011", 20),
    ("0000010010", 21),
    ("00000100011", 22),
    ("00000100010", 23),
    ("00000100001", 24),
    ("00000100000", 25),
    ("00000011111", 26),
    ("00000011110", 27),
    ("00000011101", 28),
    ("00000011100", 29),
    ("00000011011", 30),
    ("00000011010", 31),
    ("00000011001", 32),
    ("00000011000", 33),
    ("00000001000", INCREMENT_ESCAPE),
    ("00000001111", INCREMENT_STUFFING),
]);
pub const INCREMENT_ESCAPE: u8 = 34;
pub const INCREMENT_STUFFING: u8 = 35;

pub const MB_INTRA: u8 = 1;
pub const MB_PATTERN: u8 = 2;
pub const MB_BACKWARD: u8 = 4;
pub const MB_FORWARD: u8 = 8;
pub const MB_QUANT: u8 = 16;

/// `macroblock_type` in I pictures (Table B-2).
pub static MB_TYPE_I: Vlc<64> = Vlc::new(&[("1", MB_INTRA), ("01", MB_INTRA | MB_QUANT)]);

/// `macroblock_type` in P pictures (Table B-3).
pub static MB_TYPE_P: Vlc<64> = Vlc::new(&[
    ("1", MB_FORWARD | MB_PATTERN),
    ("01", MB_PATTERN),
    ("001", MB_FORWARD),
    ("00011", MB_INTRA),
    ("00010", MB_QUANT | MB_FORWARD | MB_PATTERN),
    ("00001", MB_QUANT | MB_PATTERN),
    ("000001", MB_QUANT | MB_INTRA),
]);

/// `macroblock_type` in B pictures (Table B-4).
pub static MB_TYPE_B: Vlc<64> = Vlc::new(&[
    ("10", MB_FORWARD | MB_BACKWARD),
    ("11", MB_FORWARD | MB_BACKWARD | MB_PATTERN),
    ("010", MB_BACKWARD),
    ("011", MB_BACKWARD | MB_PATTERN),
    ("0010", MB_FORWARD),
    ("0011", MB_FORWARD | MB_PATTERN),
    ("00011", MB_INTRA),
    ("00010", MB_QUANT | MB_FORWARD | MB_BACKWARD | MB_PATTERN),
    ("000011", MB_QUANT | MB_FORWARD | MB_PATTERN),
    ("000010", MB_QUANT | MB_BACKWARD | MB_PATTERN),
    ("000001", MB_QUANT | MB_INTRA),
]);

/// `macroblock_type` in MPEG-1 D pictures.
pub static MB_TYPE_D: Vlc<64> = Vlc::new(&[("1", MB_INTRA)]);

/// `coded_block_pattern_420` (Table B-9).
pub static CODED_BLOCK_PATTERN: Vlc<512> = Vlc::new(&[
    ("111", 60),
    ("1101", 4),
    ("1100", 8),
    ("1011", 16),
    ("1010", 32),
    ("10011", 12),
    ("10010", 48),
    ("10001", 20),
    ("10000", 40),
    ("01111", 28),
    ("01110", 44),
    ("01101", 52),
    ("01100", 56),
    ("01011", 1),
    ("01010", 61),
    ("01001", 2),
    ("01000", 62),
    ("001111", 24),
    ("001110", 36),
    ("001101", 3),
    ("001100", 63),
    ("0010111", 5),
    ("0010110", 9),
    ("0010101", 17),
    ("0010100", 33),
    ("0010011", 6),
    ("0010010", 10),
    ("0010001", 18),
    ("0010000", 34),
    ("00011111", 7),
    ("00011110", 11),
    ("00011101", 19),
    ("00011100", 35),
    ("00011011", 13),
    ("00011010", 49),
    ("00011001", 21),
    ("00011000", 41),
    ("00010111", 14),
    ("00010110", 50),
    ("00010101", 22),
    ("00010100", 42),
    ("00010011", 15),
    ("00010010", 51),
    ("00010001", 23),
    ("00010000", 43),
    ("00001111", 25),
    ("00001110", 37),
    ("00001101", 26),
    ("00001100", 38),
    ("00001011", 29),
    ("00001010", 45),
    ("00001001", 53),
    ("00001000", 57),
    ("00000111", 30),
    ("00000110", 46),
    ("00000101", 54),
    ("00000100", 58),
    ("000000111", 31),
    ("000000110", 47),
    ("000000101", 55),
    ("000000100", 59),
    ("000000011", 27),
    ("000000010", 39),
    ("000000001", 0),
]);

/// The magnitude of `motion_code` (Table B-10); a sign bit follows unless it is 0.
pub static MOTION_CODE: Vlc<1024> = Vlc::new(&[
    ("1", 0),
    ("01", 1),
    ("001", 2),
    ("0001", 3),
    ("000011", 4),
    ("0000101", 5),
    ("0000100", 6),
    ("0000011", 7),
    ("000001011", 8),
    ("000001010", 9),
    ("000001001", 10),
    ("0000010001", 11),
    ("0000010000", 12),
    ("0000001111", 13),
    ("0000001110", 14),
    ("0000001101", 15),
    ("0000001100", 16),
]);

/// `dct_dc_size_luminance` (Table B-12).
pub static DC_SIZE_LUMA: Vlc<512> = Vlc::new(&[
    ("100", 0),
    ("00", 1),
    ("01", 2),
    ("101", 3),
    ("110", 4),
    ("1110", 5),
    ("11110", 6),
    ("111110", 7),
    ("1111110", 8),
    ("11111110", 9),
    ("111111110", 10),
    ("111111111", 11),
]);

/// `dct_dc_size_chrominance` (Table B-13).
pub static DC_SIZE_CHROMA: Vlc<1024> = Vlc::new(&[
    ("00", 0),
    ("01", 1),
    ("10", 2),
    ("110", 3),
    ("1110", 4),
    ("11110", 5),
    ("111110", 6),
    ("1111110", 7),
    ("11111110", 8),
    ("111111110", 9),
    ("1111111110", 10),
    ("1111111111", 11),
]);

/// One DCT coefficient code: the run of zeros, the level's magnitude, and the code's length
/// without its sign bit.
#[derive(Clone, Copy)]
pub struct Coefficient {
    pub run: u8,
    pub level: u8,
    pub len: u8,
}

/// [`Coefficient::run`] of the end-of-block code.
pub const RUN_END: u8 = 64;
/// [`Coefficient::run`] of the escape code.
pub const RUN_ESCAPE: u8 = 65;
/// [`Coefficient::run`] where no code matches.
pub const RUN_INVALID: u8 = 66;

/// A DCT coefficient table, in two levels: codes up to 10 bits, then the longer ones, which all
/// start with seven zeros.
pub struct CoefficientVlc {
    short: [Coefficient; 1024],
    long: [Coefficient; 512],
}

impl CoefficientVlc {
    const fn new(tables: [&[(&str, u8, u8)]; 2]) -> Self {
        let none = Coefficient {
            run: RUN_INVALID,
            level: 0,
            len: 0,
        };
        let mut vlc = Self {
            short: [none; 1024],
            long: [none; 512],
        };
        let mut t = 0;
        while t < tables.len() {
            let mut i = 0;
            while i < tables[t].len() {
                let (code, run, level) = tables[t][i];
                let is_short = code.len() <= 10;
                let (first, count, len) = expand(code, if is_short { 10 } else { 16 });
                let mut slot = first;
                while slot < first + count {
                    let entry = if is_short {
                        &mut vlc.short[slot]
                    } else {
                        &mut vlc.long[slot]
                    };
                    assert!(entry.run == RUN_INVALID, "overlapping codes");
                    *entry = Coefficient { run, level, len };
                    slot += 1;
                }
                i += 1;
            }
            t += 1;
        }
        // The second level is only consulted for indexes no short code covers.
        let mut i = 0;
        while i < 8 {
            assert!(vlc.short[i].run == RUN_INVALID, "overlapping codes");
            i += 1;
        }
        vlc
    }

    /// The code at the head of the next 16 bits.
    #[inline]
    pub const fn get(&self, bits: u32) -> Coefficient {
        let bits = bits as usize & 0xffff;
        if bits < 512 {
            self.long[bits]
        } else {
            self.short[bits >> 6]
        }
    }
}

/// DCT coefficients, table zero (Table B-14). `11` for run 0, level 1 is the form after the
/// first coefficient; a block's first coefficient shortens it to `1`.
pub static COEFFICIENTS_ZERO: CoefficientVlc = CoefficientVlc::new([
    &[
        ("10", RUN_END, 0),
        ("000001", RUN_ESCAPE, 0),
        ("11", 0, 1),
        ("011", 1, 1),
        ("0100", 0, 2),
        ("0101", 2, 1),
        ("00101", 0, 3),
        ("00111", 3, 1),
        ("00110", 4, 1),
        ("000110", 1, 2),
        ("000111", 5, 1),
        ("000101", 6, 1),
        ("000100", 7, 1),
        ("0000110", 0, 4),
        ("0000100", 2, 2),
        ("0000111", 8, 1),
        ("0000101", 9, 1),
        ("00100110", 0, 5),
        ("00100001", 0, 6),
        ("00100101", 1, 3),
        ("00100100", 3, 2),
        ("00100111", 10, 1),
        ("00100011", 11, 1),
        ("00100010", 12, 1),
        ("00100000", 13, 1),
        ("0000001010", 0, 7),
        ("0000001100", 1, 4),
        ("0000001011", 2, 3),
        ("0000001111", 4, 2),
        ("0000001001", 5, 2),
        ("0000001110", 14, 1),
        ("0000001101", 15, 1),
        ("0000001000", 16, 1),
        ("000000011101", 0, 8),
        ("000000011000", 0, 9),
        ("000000010011", 0, 10),
        ("000000010000", 0, 11),
        ("000000011011", 1, 5),
        ("000000010100", 2, 4),
        ("0000000011010", 0, 12),
        ("0000000011001", 0, 13),
        ("0000000011000", 0, 14),
        ("0000000010111", 0, 15),
    ],
    LONG_COEFFICIENTS,
]);

/// DCT coefficients, table one (Table B-15), for intra blocks when `intra_vlc_format` is set.
pub static COEFFICIENTS_ONE: CoefficientVlc = CoefficientVlc::new([
    &[
        ("0110", RUN_END, 0),
        ("000001", RUN_ESCAPE, 0),
        ("10", 0, 1),
        ("010", 1, 1),
        ("110", 0, 2),
        ("00101", 2, 1),
        ("0111", 0, 3),
        ("00111", 3, 1),
        ("000110", 4, 1),
        ("00110", 1, 2),
        ("000111", 5, 1),
        ("0000110", 6, 1),
        ("0000100", 7, 1),
        ("11100", 0, 4),
        ("0000111", 2, 2),
        ("0000101", 8, 1),
        ("1111000", 9, 1),
        ("11101", 0, 5),
        ("000101", 0, 6),
        ("1111001", 1, 3),
        ("00100110", 3, 2),
        ("1111010", 10, 1),
        ("00100001", 11, 1),
        ("00100101", 12, 1),
        ("00100100", 13, 1),
        ("000100", 0, 7),
        ("00100111", 1, 4),
        ("11111100", 2, 3),
        ("11111101", 4, 2),
        ("000000100", 5, 2),
        ("000000101", 14, 1),
        ("000000111", 15, 1),
        ("0000001101", 16, 1),
        ("1111011", 0, 8),
        ("1111100", 0, 9),
        ("00100011", 0, 10),
        ("00100010", 0, 11),
        ("00100000", 1, 5),
        ("0000001100", 2, 4),
        ("11111010", 0, 12),
        ("11111011", 0, 13),
        ("11111110", 0, 14),
        ("11111111", 0, 15),
    ],
    LONG_COEFFICIENTS,
]);

/// The long codes both coefficient tables share.
const LONG_COEFFICIENTS: &[(&str, u8, u8)] = &[
    ("000000011100", 3, 3),
    ("000000010010", 4, 3),
    ("000000011110", 6, 2),
    ("000000010101", 7, 2),
    ("000000010001", 8, 2),
    ("000000011111", 17, 1),
    ("000000011010", 18, 1),
    ("000000011001", 19, 1),
    ("000000010111", 20, 1),
    ("000000010110", 21, 1),
    ("0000000010110", 1, 6),
    ("0000000010101", 1, 7),
    ("0000000010100", 2, 5),
    ("0000000010011", 3, 4),
    ("0000000010010", 5, 3),
    ("0000000010001", 9, 2),
    ("0000000010000", 10, 2),
    ("0000000011111", 22, 1),
    ("0000000011110", 23, 1),
    ("0000000011101", 24, 1),
    ("0000000011100", 25, 1),
    ("0000000011011", 26, 1),
    ("00000000011111", 0, 16),
    ("00000000011110", 0, 17),
    ("00000000011101", 0, 18),
    ("00000000011100", 0, 19),
    ("00000000011011", 0, 20),
    ("00000000011010", 0, 21),
    ("00000000011001", 0, 22),
    ("00000000011000", 0, 23),
    ("00000000010111", 0, 24),
    ("00000000010110", 0, 25),
    ("00000000010101", 0, 26),
    ("00000000010100", 0, 27),
    ("00000000010011", 0, 28),
    ("00000000010010", 0, 29),
    ("00000000010001", 0, 30),
    ("00000000010000", 0, 31),
    ("000000000011000", 0, 32),
    ("000000000010111", 0, 33),
    ("000000000010110", 0, 34),
    ("000000000010101", 0, 35),
    ("000000000010100", 0, 36),
    ("000000000010011", 0, 37),
    ("000000000010010", 0, 38),
    ("000000000010001", 0, 39),
    ("000000000010000", 0, 40),
    ("000000000011111", 1, 8),
    ("000000000011110", 1, 9),
    ("000000000011101", 1, 10),
    ("000000000011100", 1, 11),
    ("000000000011011", 1, 12),
    ("000000000011010", 1, 13),
    ("000000000011001", 1, 14),
    ("0000000000010011", 1, 15),
    ("0000000000010010", 1, 16),
    ("0000000000010001", 1, 17),
    ("0000000000010000", 1, 18),
    ("0000000000010100", 6, 3),
    ("0000000000011010", 11, 2),
    ("0000000000011001", 12, 2),
    ("0000000000011000", 13, 2),
    ("0000000000010111", 14, 2),
    ("0000000000010110", 15, 2),
    ("0000000000010101", 16, 2),
    ("0000000000011111", 27, 1),
    ("0000000000011110", 28, 1),
    ("0000000000011101", 29, 1),
    ("0000000000011100", 30, 1),
    ("0000000000011011", 31, 1),
];

/// The zigzag scan (Figure 7-2): the raster position of each coefficient in stream order.
pub const ZIGZAG_SCAN: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// The alternate scan (Figure 7-3), for interlaced material.
pub const ALTERNATE_SCAN: [u8; 64] = [
    0, 8, 16, 24, 1, 9, 2, 10, 17, 25, 32, 40, 48, 56, 57, 49, 41, 33, 26, 18, 3, 11, 4, 12, 19,
    27, 34, 42, 50, 58, 35, 43, 51, 59, 20, 28, 5, 13, 6, 14, 21, 29, 36, 44, 52, 60, 37, 45, 53,
    61, 22, 30, 7, 15, 23, 31, 38, 46, 54, 62, 39, 47, 55, 63,
];

/// The default intra matrix, in raster order.
pub const DEFAULT_INTRA_MATRIX: [u8; 64] = [
    8, 16, 19, 22, 26, 27, 29, 34, //
    16, 16, 22, 24, 27, 29, 34, 37, //
    19, 22, 26, 27, 29, 34, 34, 38, //
    22, 22, 26, 27, 29, 34, 37, 40, //
    22, 26, 27, 29, 32, 35, 40, 48, //
    26, 27, 29, 32, 35, 40, 48, 58, //
    26, 27, 29, 34, 38, 46, 56, 69, //
    27, 29, 35, 38, 46, 56, 69, 83,
];

/// `quantiser_scale` by code when `q_scale_type` is set (Table 7-6).
pub const NON_LINEAR_SCALE: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64,
    72, 80, 88, 96, 104, 112,
];

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn scans_are_permutations() {
        for scan in [ZIGZAG_SCAN, ALTERNATE_SCAN] {
            let mut sorted = scan;
            sorted.sort_unstable();
            assert!(sorted.iter().enumerate().all(|(i, &at)| i == at as usize));
        }
    }

    #[test]
    fn complete_codes_leave_no_gap() {
        // These codes use every bit pattern except the all-zero prefixes kept free of start
        // code emulation.
        assert!((0..512).all(|bits| DC_SIZE_LUMA.get(bits).len > 0));
        assert!((0..1024).all(|bits| DC_SIZE_CHROMA.get(bits).len > 0));
        assert!((1..512).all(|bits| CODED_BLOCK_PATTERN.get(bits).len > 0));
        assert!((1..64).all(|bits| MB_TYPE_P.get(bits).len > 0));
        assert!((1..64).all(|bits| MB_TYPE_B.get(bits).len > 0));
        assert!((12..1024).all(|bits| MOTION_CODE.get(bits).len > 0));
        assert!((0..12).all(|bits| MOTION_CODE.get(bits).len == 0));
        // Table zero is complete above 0000 0000 0001 0000.
        assert!((16..0x1_0000).all(|bits| COEFFICIENTS_ZERO.get(bits).run != RUN_INVALID));
        assert!((0..16).all(|bits| COEFFICIENTS_ZERO.get(bits).run == RUN_INVALID));
    }

    #[test]
    fn both_coefficient_tables_code_the_same_pairs() {
        let pairs = |vlc: &CoefficientVlc| {
            (0..0x1_0000)
                .map(|bits| vlc.get(bits))
                .filter(|entry| entry.run != RUN_INVALID)
                .map(|entry| (entry.run, entry.level))
                .collect::<std::collections::BTreeSet<_>>()
        };
        let zero = pairs(&COEFFICIENTS_ZERO);
        // 111 run/level pairs, end of block, and escape.
        assert_eq!(zero.len(), 113);
        assert_eq!(pairs(&COEFFICIENTS_ONE), zero);
    }

    #[test]
    fn every_pattern_and_increment_is_coded_once() {
        let patterns = (1..512)
            .map(|bits| CODED_BLOCK_PATTERN.get(bits).value)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(patterns.len(), 64);
        let increments = (0..2048)
            .map(|bits| ADDRESS_INCREMENT.get(bits))
            .filter(|entry| entry.len > 0)
            .map(|entry| entry.value)
            .collect::<Vec<_>>();
        assert!((1..=INCREMENT_STUFFING).all(|value| increments.contains(&value)));
    }
}
