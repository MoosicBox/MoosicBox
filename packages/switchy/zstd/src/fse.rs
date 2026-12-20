//! Finite State Entropy tables (RFC 8878 section 4.1): reading a normalized
//! distribution, building the decoding table, and stepping states.

use crate::Error;
use crate::bits::{Backward, Forward};

#[derive(Debug, Clone, Copy, Default)]
pub struct Entry {
    pub symbol: u8,
    bits: u8,
    baseline: u16,
}

/// A decoding table: `1 << log` entries (one entry and log 0 for RLE mode).
#[derive(Debug, Clone)]
pub struct Table {
    log: u32,
    entries: Vec<Entry>,
}

impl Table {
    /// A table that always yields `symbol` and reads no bits.
    pub fn rle(symbol: u8) -> Self {
        Self {
            log: 0,
            entries: vec![Entry {
                symbol,
                bits: 0,
                baseline: 0,
            }],
        }
    }

    /// Build the decoding table for a normalized distribution (-1 for "less than 1").
    pub fn from_distribution(norm: &[i16], log: u32) -> Result<Self, Error> {
        let size = 1_usize << log;
        let mut entries = vec![Entry::default(); size];
        let mut high = size;
        let mut next = vec![0_u32; norm.len()];
        for (symbol, &probability) in norm.iter().enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            let symbol_byte = symbol as u8;
            if probability == -1 {
                high = high.checked_sub(1).ok_or(Error::Corrupt)?;
                entries[high].symbol = symbol_byte;
                next[symbol] = 1;
            } else {
                next[symbol] = u32::try_from(probability).map_err(|_| Error::Corrupt)?;
            }
        }
        let step = (size >> 1) + (size >> 3) + 3;
        let mask = size - 1;
        let mut pos = 0;
        for (symbol, &probability) in norm.iter().enumerate() {
            for _ in 0..probability.max(0) {
                #[allow(clippy::cast_possible_truncation)]
                {
                    entries[pos].symbol = symbol as u8;
                }
                loop {
                    pos = (pos + step) & mask;
                    if pos < high {
                        break;
                    }
                }
            }
        }
        if pos != 0 {
            return Err(Error::Corrupt);
        }
        for entry in &mut entries {
            let state = &mut next[usize::from(entry.symbol)];
            let n = *state;
            *state += 1;
            let bits = log - n.ilog2();
            #[allow(clippy::cast_possible_truncation)]
            {
                entry.bits = bits as u8;
                entry.baseline = ((n << bits) - size as u32) as u16;
            }
        }
        Ok(Self { log, entries })
    }

    /// Read a table description of at most `max_log` accuracy over symbols up to
    /// `max_symbol` from the start of `data`: the table and the bytes it used.
    pub fn read(data: &[u8], max_log: u32, max_symbol: usize) -> Result<(Self, usize), Error> {
        let mut reader = Forward::new(data);
        let log = reader.read(4)? + 5;
        if log > max_log {
            return Err(Error::Corrupt);
        }
        let mut remaining: i32 = (1 << log) + 1;
        let mut threshold: i32 = 1 << log;
        let mut bits = log + 1;
        let mut norm: Vec<i16> = Vec::with_capacity(max_symbol + 1);
        let mut previous_zero = false;
        while remaining > 1 && norm.len() <= max_symbol {
            if previous_zero {
                loop {
                    let repeat = reader.read(2)?;
                    norm.resize(norm.len() + repeat as usize, 0);
                    if repeat != 3 {
                        break;
                    }
                }
                if norm.len() > max_symbol {
                    return Err(Error::Corrupt);
                }
            }
            let max = (2 * threshold - 1) - remaining;
            #[allow(clippy::cast_possible_wrap)]
            let low = reader.peek(bits - 1) as i32;
            let value = if low < max {
                reader.consume(bits - 1)?;
                low
            } else {
                #[allow(clippy::cast_possible_wrap)]
                let mut value = reader.peek(bits) as i32;
                if value >= threshold {
                    value -= max;
                }
                reader.consume(bits)?;
                value
            };
            let probability = value - 1;
            remaining -= probability.abs();
            #[allow(clippy::cast_possible_truncation)]
            norm.push(probability as i16);
            previous_zero = probability == 0;
            while remaining < threshold {
                bits -= 1;
                threshold >>= 1;
            }
        }
        // One symbol holding the whole table is no distribution (two or more symbols must
        // have nonzero probability).
        if remaining != 1 || norm.last().is_some_and(|&p| i32::from(p) == 1 << log) {
            return Err(Error::Corrupt);
        }
        let table = Self::from_distribution(&norm, log)?;
        Ok((table, reader.bytes_used()))
    }

    /// The first state, read from the stream.
    #[inline]
    pub fn init(&self, reader: &mut Backward<'_>) -> usize {
        #[allow(clippy::cast_possible_truncation)]
        let state = reader.read(self.log) as usize;
        state
    }

    #[inline]
    pub fn symbol(&self, state: usize) -> u8 {
        self.entries[state].symbol
    }

    /// The state after `state`.
    #[inline]
    pub fn update(&self, state: usize, reader: &mut Backward<'_>) -> usize {
        let entry = self.entries[state];
        #[allow(clippy::cast_possible_truncation)]
        let extra = reader.read(u32::from(entry.bits)) as usize;
        usize::from(entry.baseline) + extra
    }
}

/// The predefined literal length distribution (accuracy log 6).
pub const LITERAL_LENGTH_DEFAULT: [i16; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];
/// The predefined match length distribution (accuracy log 6).
pub const MATCH_LENGTH_DEFAULT: [i16; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
/// The predefined offset code distribution (accuracy log 5).
pub const OFFSET_DEFAULT: [i16; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predefined_tables_build() {
        for (norm, log) in [
            (&LITERAL_LENGTH_DEFAULT[..], 6),
            (&MATCH_LENGTH_DEFAULT[..], 6),
            (&OFFSET_DEFAULT[..], 5),
        ] {
            let table = Table::from_distribution(norm, log).unwrap();
            assert_eq!(table.entries.len(), 1 << log);
        }
    }
}
