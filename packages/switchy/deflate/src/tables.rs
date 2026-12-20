//! RFC 1951's fixed alphabets, shared by compression and decompression.

// Table construction narrows indices the tables bound.
#![allow(clippy::cast_possible_truncation, clippy::match_same_arms)]

/// Length symbols 257..=285: base match length and extra bits.
pub const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
pub const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

/// Distance symbols 0..=29: base distance and extra bits.
pub const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
pub const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// The order in which code length code lengths are transmitted.
pub const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

pub const END_OF_BLOCK: usize = 256;
/// Literal/length symbols a stream may use (286 and 287 take part in the fixed code only).
pub const LITLEN_SYMBOLS: usize = 286;
pub const DIST_SYMBOLS: usize = 30;
pub const CODE_LENGTH_SYMBOLS: usize = 19;
pub const MAX_CODE_BITS: u8 = 15;
pub const MAX_CODE_LENGTH_BITS: u8 = 7;
pub const MAX_DISTANCE: usize = 32_768;
pub const MIN_MATCH: usize = 3;
pub const MAX_MATCH: usize = 258;

/// The fixed literal/length code lengths (RFC 1951 3.2.6), all 288 symbols.
pub const FIXED_LITLEN_LENGTHS: [u8; 288] = {
    let mut lengths = [0; 288];
    let mut symbol = 0;
    while symbol < 288 {
        lengths[symbol] = match symbol {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
        symbol += 1;
    }
    lengths
};
pub const FIXED_DIST_LENGTHS: [u8; 32] = [5; 32];

/// Index into [`LENGTH_BASE`] for each match length 3..=258 (offset by 3).
pub const LENGTH_SYMBOL: [u8; 256] = {
    let mut table = [0; 256];
    let mut symbol = 0;
    while symbol < 29 {
        let base = LENGTH_BASE[symbol] as usize;
        let count = 1 << LENGTH_EXTRA[symbol];
        let mut length = base;
        while length < base + count && length <= MAX_MATCH {
            table[length - MIN_MATCH] = symbol as u8;
            length += 1;
        }
        symbol += 1;
    }
    // 258 has its own symbol, not 284's last extra value.
    table[MAX_MATCH - MIN_MATCH] = 28;
    table
};

/// The distance symbol for a distance of 1..=32768.
pub const fn dist_symbol(distance: usize) -> usize {
    let d = distance - 1;
    if d < 4 {
        d
    } else {
        // Two symbols per power of two: the top bit picks the pair, the next bit the symbol.
        let bits = usize::BITS - 1 - d.leading_zeros();
        (2 * bits as usize) + ((d >> (bits - 1)) & 1)
    }
}

/// [`canonical_codes`] at compile time, each merged with its length: code bits in the low
/// half, length in the high half.
pub const fn merged_codes<const N: usize>(lengths: &[u8; N]) -> [u32; N] {
    let mut count = [0_u16; 16];
    let mut i = 0;
    while i < N {
        count[lengths[i] as usize] += 1;
        i += 1;
    }
    count[0] = 0;
    let mut next = [0_u16; 16];
    let mut code = 0_u16;
    let mut bits = 1;
    while bits < 16 {
        code = (code + count[bits - 1]) << 1;
        next[bits] = code;
        bits += 1;
    }
    let mut merged = [0_u32; N];
    let mut symbol = 0;
    while symbol < N {
        let length = lengths[symbol];
        if length > 0 {
            let code = next[length as usize];
            next[length as usize] += 1;
            let reversed = code.reverse_bits() >> (16 - length as u32);
            merged[symbol] = reversed as u32 | (length as u32) << 16;
        }
        symbol += 1;
    }
    merged
}

/// Canonical codes for `lengths`, bit-reversed for LSB-first output (RFC 1951 3.2.2).
pub fn canonical_codes(lengths: &[u8], codes: &mut [u16]) {
    let mut count = [0_u16; 16];
    for &length in lengths {
        count[usize::from(length)] += 1;
    }
    count[0] = 0;
    let mut next = [0_u16; 16];
    let mut code = 0_u16;
    for bits in 1..16 {
        code = (code + count[bits - 1]) << 1;
        next[bits] = code;
    }
    for (symbol, &length) in lengths.iter().enumerate() {
        if length > 0 {
            let code = next[usize::from(length)];
            next[usize::from(length)] += 1;
            codes[symbol] = code.reverse_bits() >> (16 - length);
        } else {
            codes[symbol] = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_and_distance_symbols_cover_their_ranges() {
        for length in MIN_MATCH..=MAX_MATCH {
            let symbol = usize::from(LENGTH_SYMBOL[length - MIN_MATCH]);
            let base = usize::from(LENGTH_BASE[symbol]);
            let extra = 1 << LENGTH_EXTRA[symbol];
            assert!(base <= length && (length < base + extra || length == 258));
        }
        for distance in 1..=MAX_DISTANCE {
            let symbol = dist_symbol(distance);
            let base = usize::from(DIST_BASE[symbol]);
            assert!(base <= distance && distance < base + (1 << DIST_EXTRA[symbol]));
        }
    }

    #[test]
    fn canonical_codes_match_rfc_1951_example() {
        // RFC 1951 3.2.2: lengths (3, 3, 3, 3, 3, 2, 4, 4) give F=110, A=010, G=1110.
        let mut codes = [0; 8];
        canonical_codes(&[3, 3, 3, 3, 3, 2, 4, 4], &mut codes);
        let msb = |code: u16, length: u8| code.reverse_bits() >> (16 - length);
        assert_eq!(msb(codes[0], 3), 0b010);
        assert_eq!(msb(codes[5], 2), 0b00);
        assert_eq!(msb(codes[6], 4), 0b1110);
        assert_eq!(msb(codes[7], 4), 0b1111);
    }
}
