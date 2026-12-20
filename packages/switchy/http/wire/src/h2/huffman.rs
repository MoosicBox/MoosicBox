//! The HPACK Huffman code (RFC 7541 section 5.2 and Appendix B).
//!
//! The code is canonical: codes of one length are consecutive and ordered by symbol, so
//! the table below only needs each symbol's code and length, and decoding works from a
//! per-length "first code" table with an 8-bit lookup fast path for short codes.

/// `(code, bit length)` for symbols 0-255 and EOS (256), from RFC 7541 Appendix B.
/// RFC table data, kept in the RFC's hex spelling.
#[allow(clippy::unreadable_literal)]
pub(crate) const CODES: [(u32, u8); 257] = [
    (0x1ff8, 13),
    (0x7fffd8, 23),
    (0xfffffe2, 28),
    (0xfffffe3, 28),
    (0xfffffe4, 28),
    (0xfffffe5, 28),
    (0xfffffe6, 28),
    (0xfffffe7, 28),
    (0xfffffe8, 28),
    (0xffffea, 24),
    (0x3ffffffc, 30),
    (0xfffffe9, 28),
    (0xfffffea, 28),
    (0x3ffffffd, 30),
    (0xfffffeb, 28),
    (0xfffffec, 28),
    (0xfffffed, 28),
    (0xfffffee, 28),
    (0xfffffef, 28),
    (0xffffff0, 28),
    (0xffffff1, 28),
    (0xffffff2, 28),
    (0x3ffffffe, 30),
    (0xffffff3, 28),
    (0xffffff4, 28),
    (0xffffff5, 28),
    (0xffffff6, 28),
    (0xffffff7, 28),
    (0xffffff8, 28),
    (0xffffff9, 28),
    (0xffffffa, 28),
    (0xffffffb, 28),
    (0x14, 6),
    (0x3f8, 10),
    (0x3f9, 10),
    (0xffa, 12),
    (0x1ff9, 13),
    (0x15, 6),
    (0xf8, 8),
    (0x7fa, 11),
    (0x3fa, 10),
    (0x3fb, 10),
    (0xf9, 8),
    (0x7fb, 11),
    (0xfa, 8),
    (0x16, 6),
    (0x17, 6),
    (0x18, 6),
    (0x0, 5),
    (0x1, 5),
    (0x2, 5),
    (0x19, 6),
    (0x1a, 6),
    (0x1b, 6),
    (0x1c, 6),
    (0x1d, 6),
    (0x1e, 6),
    (0x1f, 6),
    (0x5c, 7),
    (0xfb, 8),
    (0x7ffc, 15),
    (0x20, 6),
    (0xffb, 12),
    (0x3fc, 10),
    (0x1ffa, 13),
    (0x21, 6),
    (0x5d, 7),
    (0x5e, 7),
    (0x5f, 7),
    (0x60, 7),
    (0x61, 7),
    (0x62, 7),
    (0x63, 7),
    (0x64, 7),
    (0x65, 7),
    (0x66, 7),
    (0x67, 7),
    (0x68, 7),
    (0x69, 7),
    (0x6a, 7),
    (0x6b, 7),
    (0x6c, 7),
    (0x6d, 7),
    (0x6e, 7),
    (0x6f, 7),
    (0x70, 7),
    (0x71, 7),
    (0x72, 7),
    (0xfc, 8),
    (0x73, 7),
    (0xfd, 8),
    (0x1ffb, 13),
    (0x7fff0, 19),
    (0x1ffc, 13),
    (0x3ffc, 14),
    (0x22, 6),
    (0x7ffd, 15),
    (0x3, 5),
    (0x23, 6),
    (0x4, 5),
    (0x24, 6),
    (0x5, 5),
    (0x25, 6),
    (0x26, 6),
    (0x27, 6),
    (0x6, 5),
    (0x74, 7),
    (0x75, 7),
    (0x28, 6),
    (0x29, 6),
    (0x2a, 6),
    (0x7, 5),
    (0x2b, 6),
    (0x76, 7),
    (0x2c, 6),
    (0x8, 5),
    (0x9, 5),
    (0x2d, 6),
    (0x77, 7),
    (0x78, 7),
    (0x79, 7),
    (0x7a, 7),
    (0x7b, 7),
    (0x7ffe, 15),
    (0x7fc, 11),
    (0x3ffd, 14),
    (0x1ffd, 13),
    (0xffffffc, 28),
    (0xfffe6, 20),
    (0x3fffd2, 22),
    (0xfffe7, 20),
    (0xfffe8, 20),
    (0x3fffd3, 22),
    (0x3fffd4, 22),
    (0x3fffd5, 22),
    (0x7fffd9, 23),
    (0x3fffd6, 22),
    (0x7fffda, 23),
    (0x7fffdb, 23),
    (0x7fffdc, 23),
    (0x7fffdd, 23),
    (0x7fffde, 23),
    (0xffffeb, 24),
    (0x7fffdf, 23),
    (0xffffec, 24),
    (0xffffed, 24),
    (0x3fffd7, 22),
    (0x7fffe0, 23),
    (0xffffee, 24),
    (0x7fffe1, 23),
    (0x7fffe2, 23),
    (0x7fffe3, 23),
    (0x7fffe4, 23),
    (0x1fffdc, 21),
    (0x3fffd8, 22),
    (0x7fffe5, 23),
    (0x3fffd9, 22),
    (0x7fffe6, 23),
    (0x7fffe7, 23),
    (0xffffef, 24),
    (0x3fffda, 22),
    (0x1fffdd, 21),
    (0xfffe9, 20),
    (0x3fffdb, 22),
    (0x3fffdc, 22),
    (0x7fffe8, 23),
    (0x7fffe9, 23),
    (0x1fffde, 21),
    (0x7fffea, 23),
    (0x3fffdd, 22),
    (0x3fffde, 22),
    (0xfffff0, 24),
    (0x1fffdf, 21),
    (0x3fffdf, 22),
    (0x7fffeb, 23),
    (0x7fffec, 23),
    (0x1fffe0, 21),
    (0x1fffe1, 21),
    (0x3fffe0, 22),
    (0x1fffe2, 21),
    (0x7fffed, 23),
    (0x3fffe1, 22),
    (0x7fffee, 23),
    (0x7fffef, 23),
    (0xfffea, 20),
    (0x3fffe2, 22),
    (0x3fffe3, 22),
    (0x3fffe4, 22),
    (0x7ffff0, 23),
    (0x3fffe5, 22),
    (0x3fffe6, 22),
    (0x7ffff1, 23),
    (0x3ffffe0, 26),
    (0x3ffffe1, 26),
    (0xfffeb, 20),
    (0x7fff1, 19),
    (0x3fffe7, 22),
    (0x7ffff2, 23),
    (0x3fffe8, 22),
    (0x1ffffec, 25),
    (0x3ffffe2, 26),
    (0x3ffffe3, 26),
    (0x3ffffe4, 26),
    (0x7ffffde, 27),
    (0x7ffffdf, 27),
    (0x3ffffe5, 26),
    (0xfffff1, 24),
    (0x1ffffed, 25),
    (0x7fff2, 19),
    (0x1fffe3, 21),
    (0x3ffffe6, 26),
    (0x7ffffe0, 27),
    (0x7ffffe1, 27),
    (0x3ffffe7, 26),
    (0x7ffffe2, 27),
    (0xfffff2, 24),
    (0x1fffe4, 21),
    (0x1fffe5, 21),
    (0x3ffffe8, 26),
    (0x3ffffe9, 26),
    (0xffffffd, 28),
    (0x7ffffe3, 27),
    (0x7ffffe4, 27),
    (0x7ffffe5, 27),
    (0xfffec, 20),
    (0xfffff3, 24),
    (0xfffed, 20),
    (0x1fffe6, 21),
    (0x3fffe9, 22),
    (0x1fffe7, 21),
    (0x1fffe8, 21),
    (0x7ffff3, 23),
    (0x3fffea, 22),
    (0x3fffeb, 22),
    (0x1ffffee, 25),
    (0x1ffffef, 25),
    (0xfffff4, 24),
    (0xfffff5, 24),
    (0x3ffffea, 26),
    (0x7ffff4, 23),
    (0x3ffffeb, 26),
    (0x7ffffe6, 27),
    (0x3ffffec, 26),
    (0x3ffffed, 26),
    (0x7ffffe7, 27),
    (0x7ffffe8, 27),
    (0x7ffffe9, 27),
    (0x7ffffea, 27),
    (0x7ffffeb, 27),
    (0xffffffe, 28),
    (0x7ffffec, 27),
    (0x7ffffed, 27),
    (0x7ffffee, 27),
    (0x7ffffef, 27),
    (0x7fffff0, 27),
    (0x3ffffee, 26),
    (0x3fffffff, 30),
];

const EOS: u16 = 256;
const MAX_LEN: usize = 30;

/// The decoding tables: for each length, the first code and the index of its first
/// symbol in `sorted`, plus an 8-bit lookup for codes of at most 8 bits.
struct Tables {
    /// Symbols sorted by (length, symbol), which is canonical code order.
    sorted: [u16; 257],
    /// For each length, the first code of that length.
    first_code: [u32; MAX_LEN + 1],
    /// For each length, the number of codes of that length.
    count: [u32; MAX_LEN + 1],
    /// For each length, the index into `sorted` of its first symbol.
    offset: [u32; MAX_LEN + 1],
    /// For each 8-bit prefix, `symbol << 4 | length` when a code of at most 8 bits
    /// matches, else 0.
    short: [u16; 256],
}

#[allow(clippy::cast_possible_truncation)]
const fn build() -> Tables {
    let mut count = [0u32; MAX_LEN + 1];
    let mut i = 0;
    while i < 257 {
        count[CODES[i].1 as usize] += 1;
        i += 1;
    }
    let mut offset = [0u32; MAX_LEN + 1];
    let mut first_code = [0u32; MAX_LEN + 1];
    let mut len = 1;
    let mut next_offset = 0;
    let mut code = 0u32;
    while len <= MAX_LEN {
        offset[len] = next_offset;
        first_code[len] = code;
        next_offset += count[len];
        code = (code + count[len]) << 1;
        len += 1;
    }
    let mut sorted = [0u16; 257];
    let mut fill = offset;
    let mut len = 1;
    while len <= MAX_LEN {
        let mut symbol = 0;
        while symbol < 257 {
            if CODES[symbol].1 as usize == len {
                sorted[fill[len] as usize] = symbol as u16;
                fill[len] += 1;
            }
            symbol += 1;
        }
        len += 1;
    }
    let mut short = [0u16; 256];
    let mut symbol = 0;
    while symbol < 257 {
        let (code, len) = CODES[symbol];
        if len <= 8 {
            let shift = 8 - len as u32;
            let base = (code << shift) as usize;
            let mut low = 0;
            while low < (1 << shift) {
                short[base + low] = ((symbol as u16) << 4) | len as u16;
                low += 1;
            }
        }
        symbol += 1;
    }
    Tables {
        sorted,
        first_code,
        count,
        offset,
        short,
    }
}

static TABLES: Tables = build();

/// Why a Huffman string could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HuffmanError {
    /// The string contains the EOS symbol.
    Eos,
    /// The padding is longer than 7 bits or is not a prefix of EOS (all ones).
    InvalidPadding,
}

/// The encoded length of `input` in bytes.
#[must_use]
pub fn encoded_len(input: &[u8]) -> usize {
    let bits: usize = input
        .iter()
        .map(|&byte| usize::from(CODES[usize::from(byte)].1))
        .sum();
    bits.div_ceil(8)
}

/// Append the Huffman encoding of `input` to `out`, padded with the most significant
/// bits of EOS.
#[allow(clippy::cast_possible_truncation)]
pub fn encode(input: &[u8], out: &mut Vec<u8>) {
    out.reserve(encoded_len(input));
    let mut acc: u64 = 0;
    let mut bits: u32 = 0;
    for &byte in input {
        let (code, len) = CODES[usize::from(byte)];
        acc = (acc << len) | u64::from(code);
        bits += u32::from(len);
        while bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        let pad = 8 - bits;
        out.push(((acc << pad) | ((1 << pad) - 1)) as u8);
    }
}

/// Decode a Huffman string, appending the bytes to `out`.
///
/// # Errors
///
/// * [`HuffmanError::Eos`] if the EOS symbol appears
/// * [`HuffmanError::InvalidPadding`] if the final padding is longer than 7 bits or is
///   not all ones
#[allow(clippy::cast_possible_truncation)]
pub fn decode(input: &[u8], out: &mut Vec<u8>) -> Result<(), HuffmanError> {
    let tables = &TABLES;
    out.reserve(input.len() * 8 / 5);
    let mut acc: u64 = 0;
    let mut bits: u32 = 0;
    let mut input = input.iter();
    loop {
        while bits <= 56 {
            match input.next() {
                Some(&byte) => {
                    acc = (acc << 8) | u64::from(byte);
                    bits += 8;
                }
                None => break,
            }
        }
        if bits == 0 {
            return Ok(());
        }
        // Fast path: a code of at most 8 bits at the front.
        let peek8 = if bits >= 8 {
            (acc >> (bits - 8)) & 0xFF
        } else {
            ((acc << (8 - bits)) | ((1 << (8 - bits)) - 1)) & 0xFF
        };
        let entry = tables.short[peek8 as usize];
        if entry != 0 {
            let len = u32::from(entry & 0xF);
            if len <= bits {
                out.push((entry >> 4) as u8);
                bits -= len;
                acc &= (1 << bits) - 1;
                continue;
            }
        }
        // Slow path: walk the longer lengths. Running out of bits means the rest is
        // padding.
        let mut found = None;
        for len in 9..=MAX_LEN {
            let len32 = len as u32;
            if len32 > bits {
                break;
            }
            let code = (acc >> (bits - len32)) as u32;
            let first = tables.first_code[len];
            if code >= first && code - first < tables.count[len] {
                found = Some((
                    tables.sorted[(tables.offset[len] + code - first) as usize],
                    len32,
                ));
                break;
            }
        }
        match found {
            Some((EOS, _)) => return Err(HuffmanError::Eos),
            Some((symbol, len)) => {
                out.push(symbol as u8);
                bits -= len;
                acc &= (1 << bits) - 1;
            }
            None => {
                // No whole code fits: what is left must be at most 7 one bits.
                if bits > 7 || acc != (1 << bits) - 1 {
                    return Err(HuffmanError::InvalidPadding);
                }
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::cast_possible_truncation)]
    fn code_is_canonical_and_complete() {
        // Re-derive every code from the lengths alone and compare with the RFC table.
        let tables = &TABLES;
        for len in 1..=MAX_LEN {
            for index in 0..tables.count[len] {
                let symbol = tables.sorted[(tables.offset[len] + index) as usize];
                assert_eq!(
                    CODES[usize::from(symbol)],
                    (tables.first_code[len] + index, len as u8),
                    "symbol {symbol}"
                );
            }
        }
        // A Kraft sum of exactly 1: the code is complete.
        let kraft: u64 = CODES.iter().map(|&(_, len)| 1u64 << (30 - len)).sum();
        assert_eq!(kraft, 1 << 30);
    }

    #[test]
    fn round_trips_every_byte() {
        let input: Vec<u8> = (0..=255).chain((0..=255).rev()).collect();
        let mut encoded = Vec::new();
        encode(&input, &mut encoded);
        assert_eq!(encoded.len(), encoded_len(&input));
        let mut decoded = Vec::new();
        decode(&encoded, &mut decoded).unwrap();
        assert_eq!(decoded, input);
    }

    #[test]
    fn rfc_examples() {
        let cases: &[(&str, &str)] = &[
            ("www.example.com", "f1e3c2e5f23a6ba0ab90f4ff"),
            ("no-cache", "a8eb10649cbf"),
            ("custom-key", "25a849e95ba97d7f"),
            ("custom-value", "25a849e95bb8e8b4bf"),
            ("302", "6402"),
            ("private", "aec3771a4b"),
            (
                "Mon, 21 Oct 2013 20:13:21 GMT",
                "d07abe941054d444a8200595040b8166e082a62d1bff",
            ),
            (
                "https://www.example.com",
                "9d29ad171863c78f0b97c8e9ae82ae43d3",
            ),
        ];
        for (text, hex) in cases {
            let mut encoded = Vec::new();
            encode(text.as_bytes(), &mut encoded);
            assert_eq!(to_hex(&encoded), *hex, "{text}");
            let mut decoded = Vec::new();
            decode(&encoded, &mut decoded).unwrap();
            assert_eq!(decoded, text.as_bytes());
        }
    }

    #[test]
    fn rejects_bad_padding_and_eos() {
        let mut out = Vec::new();
        // A full byte of padding.
        assert_eq!(decode(&[0xFF], &mut out), Err(HuffmanError::InvalidPadding));
        // Padding with a zero bit: '0' (00000) then 000.
        out.clear();
        assert_eq!(decode(&[0x00], &mut out), Err(HuffmanError::InvalidPadding));
        // EOS itself (30 ones) padded with two ones.
        out.clear();
        assert_eq!(
            decode(&[0xFF, 0xFF, 0xFF, 0xFF], &mut out),
            Err(HuffmanError::Eos)
        );
        // '0' (00000) then 111: valid.
        out.clear();
        decode(&[0x07], &mut out).unwrap();
        assert_eq!(out, b"0");
        // Empty input is the empty string.
        out.clear();
        decode(&[], &mut out).unwrap();
        assert_eq!(out, Vec::<u8>::new());
    }

    fn to_hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        bytes.iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }
}
