//! Compressed blocks (RFC 8878 section 3.1.1.3): the literals section, the sequences
//! section, and sequence execution against the frame's history and dictionary.

use std::sync::Arc;

use crate::Error;
use crate::bits::Backward;
use crate::dictionary::Dictionary;
use crate::fse::{LITERAL_LENGTH_DEFAULT, MATCH_LENGTH_DEFAULT, OFFSET_DEFAULT, Table};
use crate::huffman::Huffman;

/// Literal length codes: baseline and extra bits.
const LITERAL_LENGTH: [(u32, u8); 36] = [
    (0, 0),
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 0),
    (12, 0),
    (13, 0),
    (14, 0),
    (15, 0),
    (16, 1),
    (18, 1),
    (20, 1),
    (22, 1),
    (24, 2),
    (28, 2),
    (32, 3),
    (40, 3),
    (48, 4),
    (64, 6),
    (128, 7),
    (256, 8),
    (512, 9),
    (1024, 10),
    (2048, 11),
    (4096, 12),
    (8192, 13),
    (16384, 14),
    (32768, 15),
    (65536, 16),
];

/// Match length codes 32 and up: baseline and extra bits (0-31 are `code + 3`, no bits).
const MATCH_LENGTH: [(u32, u8); 21] = [
    (35, 1),
    (37, 1),
    (39, 1),
    (41, 1),
    (43, 2),
    (47, 2),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 5),
    (131, 7),
    (259, 8),
    (515, 9),
    (1027, 10),
    (2051, 11),
    (4099, 12),
    (8195, 13),
    (16387, 14),
    (32771, 15),
    (65539, 16),
];

/// The largest offset code this decoder supports (as the reference decoder).
const MAX_OFFSET_CODE: u8 = 31;

/// Decoding state carried from block to block within a frame.
#[derive(Debug, Clone)]
pub struct Context {
    pub huffman: Option<Huffman>,
    pub literal_lengths: Option<Table>,
    pub offsets: Option<Table>,
    pub match_lengths: Option<Table>,
    pub repeats: [u64; 3],
    pub dictionary: Option<Arc<Dictionary>>,
    pub window_size: u64,
    pub block_max: usize,
    /// Bytes this frame has produced before the current block.
    pub produced: u64,
    /// Where the current block's output starts in the history.
    block_start: usize,
    literals: Vec<u8>,
}

impl Context {
    pub fn new(window_size: u64, dictionary: Option<Arc<Dictionary>>) -> Self {
        #[allow(clippy::cast_possible_truncation)]
        let block_max = window_size.min(128 * 1024) as usize;
        let mut context = Self {
            dictionary: None,
            huffman: None,
            literal_lengths: None,
            offsets: None,
            match_lengths: None,
            repeats: [1, 4, 8],
            window_size,
            block_max,
            produced: 0,
            block_start: 0,
            literals: Vec::new(),
        };
        if let Some(dictionary) = &dictionary {
            context.huffman.clone_from(&dictionary.huffman);
            context
                .literal_lengths
                .clone_from(&dictionary.literal_lengths);
            context.offsets.clone_from(&dictionary.offsets);
            context.match_lengths.clone_from(&dictionary.match_lengths);
            if let Some(repeats) = dictionary.repeats {
                context.repeats = repeats;
            }
        }
        context.dictionary = dictionary;
        context
    }

    /// Decode a compressed block, appending its output to `history` (which holds at
    /// least the last window of this frame's output).
    pub fn block(&mut self, data: &[u8], history: &mut Vec<u8>) -> Result<(), Error> {
        self.block_start = history.len();
        history.reserve(self.block_max);
        let used = self.literals_section(data)?;
        self.sequences(&data[used..], history)?;
        if history.len() - self.block_start > self.block_max {
            return Err(Error::Corrupt);
        }
        Ok(())
    }

    /// Decode the literals section into `self.literals`: the bytes it used.
    fn literals_section(&mut self, data: &[u8]) -> Result<usize, Error> {
        let byte = |i: usize| data.get(i).copied().map(usize::from).ok_or(Error::Corrupt);
        let b0 = byte(0)?;
        let kind = b0 & 3;
        let format = (b0 >> 2) & 3;
        self.literals.clear();
        if kind < 2 {
            let (size, header) = match format {
                0 | 2 => (b0 >> 3, 1),
                1 => ((b0 >> 4) + (byte(1)? << 4), 2),
                _ => ((b0 >> 4) + (byte(1)? << 4) + (byte(2)? << 12), 3),
            };
            if size > self.block_max {
                return Err(Error::Corrupt);
            }
            if kind == 0 {
                let raw = data.get(header..header + size).ok_or(Error::Corrupt)?;
                self.literals.extend_from_slice(raw);
                return Ok(header + size);
            }
            #[allow(clippy::cast_possible_truncation)]
            let value = byte(header)? as u8;
            self.literals.resize(size, value);
            return Ok(header + 1);
        }
        let (regenerated, compressed, header, four) = match format {
            0 | 1 => {
                let h = b0 | byte(1)? << 8 | byte(2)? << 16;
                ((h >> 4) & 0x3ff, (h >> 14) & 0x3ff, 3, format == 1)
            }
            2 => {
                let h = b0 | byte(1)? << 8 | byte(2)? << 16 | byte(3)? << 24;
                ((h >> 4) & 0x3fff, h >> 18, 4, true)
            }
            _ => {
                let h = b0 | byte(1)? << 8 | byte(2)? << 16 | byte(3)? << 24 | byte(4)? << 32;
                ((h >> 4) & 0x3ffff, (h >> 22) & 0x3ffff, 5, true)
            }
        };
        if regenerated > self.block_max || (four && regenerated < 6) {
            return Err(Error::Corrupt);
        }
        let section = data
            .get(header..header + compressed)
            .ok_or(Error::Corrupt)?;
        let streams = if kind == 2 {
            let (huffman, used) = Huffman::read(section, 11)?;
            self.huffman = Some(huffman);
            &section[used..]
        } else {
            section
        };
        let huffman = self.huffman.as_ref().ok_or(Error::Corrupt)?;
        self.literals.resize(regenerated, 0);
        huffman.decode(streams, four, &mut self.literals)?;
        Ok(header + compressed)
    }

    /// Decode and execute the sequences section.
    fn sequences(&mut self, data: &[u8], history: &mut Vec<u8>) -> Result<(), Error> {
        let byte = |i: usize| data.get(i).copied().map(usize::from).ok_or(Error::Corrupt);
        let b0 = byte(0)?;
        let (count, mut pos) = match b0 {
            0 => (0, 1),
            1..128 => (b0, 1),
            128..255 => (((b0 - 128) << 8) + byte(1)?, 2),
            _ => (byte(1)? + (byte(2)? << 8) + 0x7f00, 3),
        };
        if count == 0 {
            if pos != data.len() {
                return Err(Error::Corrupt);
            }
            history.extend_from_slice(&self.literals);
            return Ok(());
        }
        let modes = byte(pos)?;
        pos += 1;
        if modes & 3 != 0 {
            return Err(Error::Corrupt);
        }
        read_table(
            data,
            &mut pos,
            modes >> 6,
            &mut self.literal_lengths,
            (&LITERAL_LENGTH_DEFAULT, 6),
            (9, 35),
        )?;
        read_table(
            data,
            &mut pos,
            (modes >> 4) & 3,
            &mut self.offsets,
            (&OFFSET_DEFAULT, 5),
            (8, 31),
        )?;
        read_table(
            data,
            &mut pos,
            (modes >> 2) & 3,
            &mut self.match_lengths,
            (&MATCH_LENGTH_DEFAULT, 6),
            (9, 52),
        )?;
        let (Some(literal_lengths), Some(offsets), Some(match_lengths)) = (
            self.literal_lengths.take(),
            self.offsets.take(),
            self.match_lengths.take(),
        ) else {
            return Err(Error::Corrupt);
        };
        let mut reader = Backward::new(&data[pos..])?;
        let mut ll_state = literal_lengths.init(&mut reader);
        let mut of_state = offsets.init(&mut reader);
        let mut ml_state = match_lengths.init(&mut reader);
        let literals = std::mem::take(&mut self.literals);
        let mut literal_pos = 0;
        let result = (|| {
            for i in 0..count {
                let of_code = offsets.symbol(of_state);
                let ml_code = match_lengths.symbol(ml_state);
                let ll_code = literal_lengths.symbol(ll_state);
                if of_code > MAX_OFFSET_CODE {
                    return Err(Error::Corrupt);
                }
                let offset_value = (1_u64 << of_code) + reader.read(u32::from(of_code));
                let match_length = if ml_code < 32 {
                    u32::from(ml_code) + 3
                } else {
                    let (base, bits) = MATCH_LENGTH[usize::from(ml_code) - 32];
                    #[allow(clippy::cast_possible_truncation)]
                    let extra = reader.read(u32::from(bits)) as u32;
                    base + extra
                };
                let (base, bits) = LITERAL_LENGTH[usize::from(ll_code)];
                #[allow(clippy::cast_possible_truncation)]
                let literal_length = base + reader.read(u32::from(bits)) as u32;
                let offset = self.resolve_offset(offset_value, literal_length == 0)?;
                if i + 1 < count {
                    ll_state = literal_lengths.update(ll_state, &mut reader);
                    ml_state = match_lengths.update(ml_state, &mut reader);
                    of_state = offsets.update(of_state, &mut reader);
                }
                let end = literal_pos + literal_length as usize;
                let run = literals.get(literal_pos..end).ok_or(Error::Corrupt)?;
                history.extend_from_slice(run);
                literal_pos = end;
                self.copy_match(history, offset, match_length as usize)?;
            }
            if !reader.finished() {
                return Err(Error::Corrupt);
            }
            history.extend_from_slice(&literals[literal_pos..]);
            Ok(())
        })();
        self.literals = literals;
        self.literal_lengths = Some(literal_lengths);
        self.offsets = Some(offsets);
        self.match_lengths = Some(match_lengths);
        result
    }

    /// Turn an offset value into an offset, updating the repeat offsets.
    fn resolve_offset(&mut self, value: u64, no_literals: bool) -> Result<u64, Error> {
        if value > 3 {
            let offset = value - 3;
            self.repeats = [offset, self.repeats[0], self.repeats[1]];
            return Ok(offset);
        }
        #[allow(clippy::cast_possible_truncation)]
        let index = value as usize - 1 + usize::from(no_literals);
        if index == 0 {
            return Ok(self.repeats[0]);
        }
        let offset = if index == 3 {
            self.repeats[0].wrapping_sub(1)
        } else {
            self.repeats[index]
        };
        if offset == 0 {
            return Err(Error::Corrupt);
        }
        if index != 1 {
            self.repeats[2] = self.repeats[1];
        }
        self.repeats[1] = self.repeats[0];
        self.repeats[0] = offset;
        Ok(offset)
    }

    fn copy_match(&self, history: &mut Vec<u8>, offset: u64, length: usize) -> Result<(), Error> {
        // Bytes of this frame decoded so far (history holds the latest of them).
        let frame_bytes = self.produced_including(history);
        if offset <= frame_bytes {
            if offset > self.window_size {
                return Err(Error::Corrupt);
            }
            #[allow(clippy::cast_possible_truncation)]
            let start = history.len() - offset as usize;
            copy_within(history, start, length);
            return Ok(());
        }
        // Into the dictionary, while this frame's output still fits in the window.
        let dictionary = self.dictionary.as_ref().ok_or(Error::Corrupt)?;
        if frame_bytes > self.window_size {
            return Err(Error::Corrupt);
        }
        let back = offset - frame_bytes;
        let content = &dictionary.content;
        if back > content.len() as u64 {
            return Err(Error::Corrupt);
        }
        #[allow(clippy::cast_possible_truncation)]
        let from_dictionary = &content[content.len() - back as usize..];
        let n = from_dictionary.len().min(length);
        history.extend_from_slice(&from_dictionary[..n]);
        if length > n {
            // The match continues into this frame's output from its first byte.
            #[allow(clippy::cast_possible_truncation)]
            let start = history.len() - (frame_bytes as usize + n);
            copy_within(history, start, length - n);
        }
        Ok(())
    }

    /// This frame's output so far, given that `history` ends with it.
    const fn produced_including(&self, history: &[u8]) -> u64 {
        self.produced + (history.len() - self.block_start) as u64
    }
}

/// Append `length` bytes copied from `start` on, byte by byte in effect (overlapping
/// copies repeat).
fn copy_within(history: &mut Vec<u8>, start: usize, length: usize) {
    let distance = history.len() - start;
    if distance >= length {
        history.extend_from_within(start..start + length);
        return;
    }
    let mut remaining = length;
    while remaining > 0 {
        // The bytes from `start` on repeat with period `distance`; each pass doubles them.
        let n = remaining.min(history.len() - start);
        history.extend_from_within(start..start + n);
        remaining -= n;
    }
}

/// Resolve one symbol type's table for this block from its mode.
fn read_table(
    data: &[u8],
    pos: &mut usize,
    mode: usize,
    previous: &mut Option<Table>,
    (default, default_log): (&[i16], u32),
    (max_log, max_symbol): (u32, usize),
) -> Result<(), Error> {
    match mode {
        0 => *previous = Some(Table::from_distribution(default, default_log)?),
        1 => {
            let &symbol = data.get(*pos).ok_or(Error::Corrupt)?;
            if usize::from(symbol) > max_symbol {
                return Err(Error::Corrupt);
            }
            *pos += 1;
            *previous = Some(Table::rle(symbol));
        }
        2 => {
            let (table, used) =
                Table::read(data.get(*pos..).ok_or(Error::Corrupt)?, max_log, max_symbol)?;
            *pos += used;
            *previous = Some(table);
        }
        _ => {
            if previous.is_none() {
                return Err(Error::Corrupt);
            }
        }
    }
    Ok(())
}
