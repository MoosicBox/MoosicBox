//! Huffman-coded literals (RFC 8878 section 4.2): tree descriptions (direct or
//! FSE-compressed weights), decoding tables and streams.

use crate::Error;
use crate::bits::Backward;
use crate::fse::Table;

/// A literal decoding table indexed by the next `max_bits` bits: symbol and code length.
#[derive(Debug, Clone)]
pub struct Huffman {
    max_bits: u32,
    table: Vec<(u8, u8)>,
}

impl Huffman {
    /// Read a tree description from the start of `data`, with weights up to
    /// `max_weight` (11 in frames, 12 in dictionaries): the table and the bytes used.
    pub fn read(data: &[u8], max_weight: u8) -> Result<(Self, usize), Error> {
        let &header = data.first().ok_or(Error::Corrupt)?;
        let (mut weights, used) = if header < 128 {
            let size = usize::from(header);
            let body = data.get(1..1 + size).ok_or(Error::Corrupt)?;
            (fse_weights(body, max_weight)?, 1 + size)
        } else {
            let count = usize::from(header) - 127;
            let bytes = count.div_ceil(2);
            let body = data.get(1..1 + bytes).ok_or(Error::Corrupt)?;
            let weights = (0..count)
                .map(|i| {
                    let byte = body[i / 2];
                    if i % 2 == 0 { byte >> 4 } else { byte & 0xf }
                })
                .collect();
            (weights, 1 + bytes)
        };
        if weights.iter().any(|&w| w > max_weight) {
            return Err(Error::Corrupt);
        }
        Ok((Self::from_weights(&mut weights, max_weight)?, used))
    }

    /// Complete `weights` with the implied last one and build the table.
    fn from_weights(weights: &mut Vec<u8>, max_weight: u8) -> Result<Self, Error> {
        if weights.len() > 255 {
            return Err(Error::Corrupt);
        }
        let mut total = 0_u32;
        for &weight in weights.iter() {
            if weight > 0 {
                total += 1 << (weight - 1);
            }
        }
        if total == 0 {
            return Err(Error::Corrupt);
        }
        let max_bits = 32 - total.leading_zeros();
        if max_bits > u32::from(max_weight) {
            return Err(Error::Corrupt);
        }
        let rest = (1 << max_bits) - total;
        if !rest.is_power_of_two() {
            return Err(Error::Corrupt);
        }
        #[allow(clippy::cast_possible_truncation)]
        weights.push((rest.trailing_zeros() + 1) as u8);
        // At most 256 weights: no need for a faster count.
        #[allow(clippy::naive_bytecount)]
        let ones = weights.iter().filter(|&&w| w == 1).count();
        if ones < 2 || ones % 2 == 1 {
            return Err(Error::Corrupt);
        }
        let mut table = Vec::with_capacity(1 << max_bits);
        for weight in 1..=max_bits {
            #[allow(clippy::cast_possible_truncation)]
            let bits = (max_bits + 1 - weight) as u8;
            for (symbol, _) in weights
                .iter()
                .enumerate()
                .filter(|&(_, &w)| u32::from(w) == weight)
            {
                #[allow(clippy::cast_possible_truncation)]
                let entry = (symbol as u8, bits);
                table.extend(std::iter::repeat_n(entry, 1 << (weight - 1)));
            }
        }
        debug_assert_eq!(table.len(), 1 << max_bits);
        Ok(Self { max_bits, table })
    }

    /// Decode one stream of exactly `out.len()` symbols, which must use it exactly.
    pub fn decode_stream(&self, stream: &[u8], out: &mut [u8]) -> Result<(), Error> {
        let mut reader = Backward::new(stream)?;
        let mut out = out;
        // Four codes of at most 12 bits fit in each full refill.
        while out.len() >= 4 && reader.refill_full() {
            let (four, rest) = out.split_at_mut(4);
            for byte in four {
                #[allow(clippy::cast_possible_truncation)]
                let (symbol, bits) = self.table[reader.peek_buffered(self.max_bits) as usize];
                reader.consume_buffered(u32::from(bits));
                *byte = symbol;
            }
            out = rest;
        }
        for byte in out.iter_mut() {
            #[allow(clippy::cast_possible_truncation)]
            let (symbol, bits) = self.table[reader.peek(self.max_bits) as usize];
            reader.consume(u32::from(bits));
            *byte = symbol;
        }
        if reader.finished() {
            Ok(())
        } else {
            Err(Error::Corrupt)
        }
    }

    /// Decode 1 or 4 streams into `out`.
    pub fn decode(&self, streams: &[u8], four: bool, out: &mut [u8]) -> Result<(), Error> {
        if !four {
            return self.decode_stream(streams, out);
        }
        if streams.len() < 6 || out.len() < 6 {
            return Err(Error::Corrupt);
        }
        let size = |i: usize| usize::from(u16::from_le_bytes([streams[i], streams[i + 1]]));
        let sizes = [size(0), size(2), size(4)];
        let data = &streams[6..];
        let total: usize = sizes.iter().sum();
        if total > data.len() {
            return Err(Error::Corrupt);
        }
        let segment = out.len().div_ceil(4);
        let mut start = 0;
        let mut out_start = 0;
        for (i, &size) in sizes.iter().chain(&[data.len() - total]).enumerate() {
            let len = size;
            let out_len = if i < 3 {
                segment
            } else {
                out.len().checked_sub(3 * segment).ok_or(Error::Corrupt)?
            };
            self.decode_stream(
                &data[start..start + len],
                &mut out[out_start..out_start + out_len],
            )?;
            start += len;
            out_start += out_len;
        }
        Ok(())
    }
}

/// Decode FSE-compressed weights: one distribution, two interleaved states.
fn fse_weights(body: &[u8], max_weight: u8) -> Result<Vec<u8>, Error> {
    // The symbols are the weights: a description naming a larger one is corrupt even if
    // its probability is zero (as the reference decoder has it since 1.5.7).
    let (table, used) = Table::read(body, 6, usize::from(max_weight))?;
    let mut reader = Backward::new(body.get(used..).ok_or(Error::Corrupt)?)?;
    let mut first = table.init(&mut reader);
    let mut second = table.init(&mut reader);
    let mut weights = Vec::with_capacity(255);
    loop {
        if weights.len() + 2 > 255 {
            return Err(Error::Corrupt);
        }
        weights.push(table.symbol(first));
        first = table.update(first, &mut reader);
        if reader.overflowed() {
            weights.push(table.symbol(second));
            break;
        }
        weights.push(table.symbol(second));
        second = table.update(second, &mut reader);
        if reader.overflowed() {
            weights.push(table.symbol(first));
            break;
        }
    }
    Ok(weights)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_example_tree() {
        // Weights 4, 3, 2, 0, 1 (and the implied 1 for symbol 5), as direct nibbles.
        let data = [127 + 5, 0x43, 0x20, 0x10];
        let (huffman, used) = Huffman::read(&data, 11).unwrap();
        assert_eq!(used, 4);
        assert_eq!(huffman.max_bits, 4);
        // The RFC's Huffman-coded stream example. Its Table 26 swaps the codes of
        // symbols 4 and 5 relative to Table 25 (codes in symbol order within a weight,
        // as the reference decoder assigns them), so "0145" comes back as "0154".
        let mut out = [0; 4];
        huffman
            .decode_stream(&[0b0001_0000, 0b0000_1101], &mut out)
            .unwrap();
        assert_eq!(out, [0, 1, 5, 4]);
    }
}
