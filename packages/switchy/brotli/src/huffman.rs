//! Canonical prefix codes (RFC 7932 sections 3.2-3.5): two-level decode tables and the
//! simple and complex code formats.

use crate::Error;
use crate::bits::{Fail, Reader, Step};

const ROOT_BITS: u32 = 8;
const MAX_LENGTH: usize = 15;
const MAX_BITS: u32 = 15;

// Entry: code length (bits 0-4), subtable flag (bit 5), subtable index bits (6-9), and
// the symbol or subtable offset (16-31).
const SUBTABLE: u32 = 1 << 5;

/// A complete prefix code (or a single symbol coded with zero bits).
#[derive(Debug, Clone)]
pub struct Huffman {
    table: Vec<u32>,
}

impl Huffman {
    /// A code whose one symbol takes no bits.
    pub fn single(symbol: u16) -> Self {
        Self {
            table: vec![u32::from(symbol) << 16; 1 << ROOT_BITS],
        }
    }

    /// The canonical code for `lengths` (0 for unused symbols), which must be complete.
    pub fn from_lengths(lengths: &[u8]) -> Result<Self, Error> {
        let mut count = [0_u16; MAX_LENGTH + 1];
        for &length in lengths {
            count[usize::from(length)] += 1;
        }
        count[0] = 0;
        let mut left: i32 = 1;
        for &n in &count[1..] {
            left = (left << 1) - i32::from(n);
            if left < 0 {
                return Err(Error::InvalidPrefixCode);
            }
        }
        if left != 0 {
            return Err(Error::InvalidPrefixCode);
        }
        let mut next = [0_u32; MAX_LENGTH + 1];
        let mut code = 0_u32;
        for bits in 1..=MAX_LENGTH {
            code = (code + u32::from(count[bits - 1])) << 1;
            next[bits] = code;
        }
        let main = 1_usize << ROOT_BITS;
        let mut longest = [0_u8; 1 << ROOT_BITS];
        let mut reversed = vec![0_u16; lengths.len()];
        for (symbol, &length) in lengths.iter().enumerate() {
            if length > 0 {
                let canonical = next[usize::from(length)];
                next[usize::from(length)] += 1;
                #[allow(clippy::cast_possible_truncation)]
                let r = (canonical as u16).reverse_bits() >> (16 - u32::from(length));
                reversed[symbol] = r;
                if u32::from(length) > ROOT_BITS {
                    let prefix = usize::from(r) & (main - 1);
                    longest[prefix] = longest[prefix].max(length);
                }
            }
        }
        let mut table = vec![0_u32; main];
        for prefix in 0..main {
            if longest[prefix] > 0 {
                let bits = u32::from(longest[prefix]) - ROOT_BITS;
                #[allow(clippy::cast_possible_truncation)]
                let start = table.len() as u32;
                table[prefix] = (start << 16) | (bits << 6) | SUBTABLE;
                table.resize(table.len() + (1 << bits), 0);
            }
        }
        for (symbol, &length) in lengths.iter().enumerate() {
            if length == 0 {
                continue;
            }
            let length = u32::from(length);
            #[allow(clippy::cast_possible_truncation)]
            let value = ((symbol as u32) << 16) | length;
            let r = usize::from(reversed[symbol]);
            if length <= ROOT_BITS {
                for i in (r..main).step_by(1 << length) {
                    table[i] = value;
                }
            } else {
                let pointer = table[r & (main - 1)];
                let start = (pointer >> 16) as usize;
                let size = 1_usize << ((pointer >> 6) & 0xf);
                for i in ((r >> ROOT_BITS)..size).step_by(1 << (length - ROOT_BITS)) {
                    table[start + i] = value;
                }
            }
        }
        Ok(Self { table })
    }

    /// Decode one symbol from a bit buffer known to hold at least 15 bits.
    #[inline]
    pub fn decode_unchecked(&self, reader: &mut Reader<'_>) -> u16 {
        let bits = reader.peek();
        #[allow(clippy::cast_possible_truncation)]
        let mut entry = self.table[(bits & ((1 << ROOT_BITS) - 1)) as usize];
        if entry & SUBTABLE != 0 {
            let index = (bits >> ROOT_BITS) & ((1 << ((entry >> 6) & 0xf)) - 1);
            #[allow(clippy::cast_possible_truncation)]
            {
                entry = self.table[(entry >> 16) as usize + index as usize];
            }
        }
        reader.consume(entry & 0x1f);
        #[allow(clippy::cast_possible_truncation)]
        let symbol = (entry >> 16) as u16;
        symbol
    }

    /// Decode one symbol.
    #[inline]
    pub fn decode(&self, reader: &mut Reader<'_>) -> Step<u16> {
        if reader.count() < MAX_BITS {
            reader.refill();
        }
        let bits = reader.peek();
        #[allow(clippy::cast_possible_truncation)]
        let mut entry = self.table[(bits & ((1 << ROOT_BITS) - 1)) as usize];
        if entry & SUBTABLE != 0 {
            let index = (bits >> ROOT_BITS) & ((1 << ((entry >> 6) & 0xf)) - 1);
            #[allow(clippy::cast_possible_truncation)]
            {
                entry = self.table[(entry >> 16) as usize + index as usize];
            }
        }
        let length = entry & 0x1f;
        if length > reader.count() {
            return Err(Fail::NeedInput);
        }
        reader.consume(length);
        #[allow(clippy::cast_possible_truncation)]
        Ok((entry >> 16) as u16)
    }
}

/// The bits a simple prefix code spends per symbol for an alphabet of `size` symbols.
const fn alphabet_bits(size: usize) -> u32 {
    (size - 1).bit_width()
}

/// The order code length code lengths are sent in.
const CODE_LENGTH_ORDER: [usize; 18] =
    [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];
/// The fixed code for code length code lengths, indexed by the next 4 bits.
const CODE_LENGTH_PREFIX_LENGTH: [u8; 16] = [2, 2, 2, 3, 2, 2, 2, 4, 2, 2, 2, 3, 2, 2, 2, 4];
const CODE_LENGTH_PREFIX_VALUE: [u8; 16] = [0, 4, 3, 2, 0, 4, 3, 1, 0, 4, 3, 2, 0, 4, 3, 5];

/// Read a prefix code over an alphabet of `size` symbols.
pub fn read(reader: &mut Reader<'_>, size: usize) -> Step<Huffman> {
    let hskip = reader.read(2)?;
    if hskip == 1 {
        return read_simple(reader, size);
    }
    let mut code_lengths = [0_u8; 18];
    let mut space: i32 = 32;
    let mut codes = 0;
    for &symbol in &CODE_LENGTH_ORDER[hskip as usize..] {
        if reader.count() < 4 {
            reader.refill();
        }
        #[allow(clippy::cast_possible_truncation)]
        let v = (reader.peek() & 0xf) as usize;
        let length = u32::from(CODE_LENGTH_PREFIX_LENGTH[v]);
        if length > reader.count() {
            return Err(Fail::NeedInput);
        }
        reader.consume(length);
        let value = CODE_LENGTH_PREFIX_VALUE[v];
        code_lengths[symbol] = value;
        if value != 0 {
            space -= 32 >> value;
            codes += 1;
            if space <= 0 {
                break;
            }
        }
    }
    if codes != 1 && space != 0 {
        return Err(Error::InvalidPrefixCode.into());
    }
    let code_length_code = if codes == 1 {
        #[allow(clippy::cast_possible_truncation)]
        let symbol = code_lengths.iter().position(|&l| l != 0).unwrap_or(0) as u16;
        Huffman::single(symbol)
    } else {
        Huffman::from_lengths(&code_lengths)?
    };
    let mut lengths = vec![0_u8; size];
    let mut symbol = 0;
    let mut previous = 8_u8;
    let mut repeat = 0_usize;
    let mut repeat_length = 0_u8;
    let mut space: i64 = 32_768;
    while symbol < size && space > 0 {
        let code = code_length_code.decode(reader)?;
        if code < 16 {
            #[allow(clippy::cast_possible_truncation)]
            let code = code as u8;
            repeat = 0;
            lengths[symbol] = code;
            if code != 0 {
                previous = code;
                space -= 32_768 >> code;
            }
            symbol += 1;
        } else {
            let (extra, length) = if code == 16 { (2, previous) } else { (3, 0) };
            if repeat_length != length {
                repeat = 0;
                repeat_length = length;
            }
            let old = repeat;
            if repeat > 0 {
                repeat = (repeat - 2) << extra;
            }
            repeat += reader.read(extra)? as usize + 3;
            let delta = repeat - old;
            if symbol + delta > size {
                return Err(Error::InvalidPrefixCode.into());
            }
            lengths[symbol..symbol + delta].fill(length);
            symbol += delta;
            if length != 0 {
                #[allow(clippy::cast_possible_wrap)]
                {
                    space -= (delta as i64) * (32_768 >> length);
                }
            }
        }
    }
    if space != 0 {
        return Err(Error::InvalidPrefixCode.into());
    }
    Ok(Huffman::from_lengths(&lengths)?)
}

fn read_simple(reader: &mut Reader<'_>, size: usize) -> Step<Huffman> {
    let count = reader.read(2)? as usize + 1;
    let bits = alphabet_bits(size);
    let mut symbols = [0_u16; 4];
    for i in 0..count {
        // At most 10 bits.
        #[allow(clippy::cast_possible_truncation)]
        let symbol = reader.read(bits)? as u16;
        if usize::from(symbol) >= size || symbols[..i].contains(&symbol) {
            return Err(Error::InvalidPrefixCode.into());
        }
        symbols[i] = symbol;
    }
    let lengths: &[u8] = match count {
        1 => return Ok(Huffman::single(symbols[0])),
        2 => &[1, 1],
        3 => &[1, 2, 2],
        _ => {
            if reader.read(1)? == 0 {
                &[2, 2, 2, 2]
            } else {
                &[1, 2, 3, 3]
            }
        }
    };
    let mut all = vec![0_u8; size];
    for (&symbol, &length) in symbols.iter().zip(lengths) {
        all[usize::from(symbol)] = length;
    }
    Ok(Huffman::from_lengths(&all)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alphabet_bits_are_the_smallest_width() {
        assert_eq!(alphabet_bits(2), 1);
        assert_eq!(alphabet_bits(4), 2);
        assert_eq!(alphabet_bits(5), 3);
        assert_eq!(alphabet_bits(26), 5);
        assert_eq!(alphabet_bits(256), 8);
        assert_eq!(alphabet_bits(257), 9);
        assert_eq!(alphabet_bits(704), 10);
    }

    #[test]
    fn incomplete_and_oversubscribed_codes_are_rejected() {
        assert_eq!(
            Huffman::from_lengths(&[1, 2]).unwrap_err(),
            Error::InvalidPrefixCode
        );
        assert_eq!(
            Huffman::from_lengths(&[1, 1, 1]).unwrap_err(),
            Error::InvalidPrefixCode
        );
        assert!(Huffman::from_lengths(&[1, 2, 3, 3]).is_ok());
    }
}
