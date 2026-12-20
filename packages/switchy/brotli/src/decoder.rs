//! The Brotli stream decoder (RFC 7932 sections 9 and 10) as a resumable state machine.
//!
//! Every step (a header field group, one prefix code, one command, one literal, one
//! distance) reads all its bits before changing any state, so when the input runs out
//! inside a step the reader rewinds to the step's start and the step runs again once
//! more input has arrived.

use crate::Error;
use crate::bits::{Fail, Reader, State, Step};
use crate::dictionary::{self, MAX_TRANSFORMED, MAX_WORD, MIN_WORD};
use crate::huffman::{self, Huffman};
use crate::tables::{LUT0, LUT1, LUT2};
use crate::window::Window;

/// Block count codes: base and extra bits.
const BLOCK_COUNT: [(u32, u8); 26] = [
    (1, 2),
    (5, 2),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 3),
    (41, 3),
    (49, 4),
    (65, 4),
    (81, 4),
    (97, 4),
    (113, 5),
    (145, 5),
    (177, 5),
    (209, 5),
    (241, 6),
    (305, 6),
    (369, 7),
    (497, 8),
    (753, 9),
    (1265, 10),
    (2289, 11),
    (4337, 12),
    (8433, 13),
    (16625, 24),
];

/// Insert length codes: base and extra bits.
const INSERT: [(u32, u8); 24] = [
    (0, 0),
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 1),
    (8, 1),
    (10, 2),
    (14, 2),
    (18, 3),
    (26, 3),
    (34, 4),
    (50, 4),
    (66, 5),
    (98, 5),
    (130, 6),
    (194, 7),
    (322, 8),
    (578, 9),
    (1090, 10),
    (2114, 12),
    (6210, 14),
    (22594, 24),
];

/// Copy length codes: base and extra bits.
const COPY: [(u32, u8); 24] = [
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 1),
    (12, 1),
    (14, 2),
    (18, 2),
    (22, 3),
    (30, 3),
    (38, 4),
    (54, 4),
    (70, 5),
    (102, 5),
    (134, 6),
    (198, 7),
    (326, 8),
    (582, 9),
    (1094, 10),
    (2118, 24),
];

/// For each insert-and-copy range (symbol >> 6): insert code base, copy code base, and
/// whether the distance is an implicit 0.
const COMMAND_RANGES: [(usize, usize, bool); 11] = [
    (0, 0, true),
    (0, 8, true),
    (0, 0, false),
    (0, 8, false),
    (8, 0, false),
    (8, 8, false),
    (0, 16, false),
    (16, 0, false),
    (8, 16, false),
    (16, 8, false),
    (16, 16, false),
];

/// A block count of a category with one block type: never runs out within a meta-block.
const ENDLESS: u32 = 1 << 24;
/// The largest distance the reference decoder accepts.
const MAX_ALLOWED_DISTANCE: u64 = 0x7fff_fffc;

/// One block category's (literal, insert-and-copy or distance) switching state.
#[derive(Debug, Clone)]
struct Category {
    types: usize,
    type_code: Option<Huffman>,
    count_code: Option<Huffman>,
    /// Symbols left in the current block.
    count: u32,
    /// The current and previous block types.
    current: usize,
    previous: usize,
}

impl Category {
    const fn single() -> Self {
        Self {
            types: 1,
            type_code: None,
            count_code: None,
            count: ENDLESS,
            current: 0,
            previous: 1,
        }
    }

    /// If the block has ended, read the next block's type and count: `(type, count)`.
    /// Nothing changes until [`Category::apply`].
    #[inline]
    fn next(&self, reader: &mut Reader<'_>) -> Step<Option<(usize, u32)>> {
        if self.count > 0 {
            return Ok(None);
        }
        let (Some(type_code), Some(count_code)) = (&self.type_code, &self.count_code) else {
            return Ok(None);
        };
        let symbol = usize::from(type_code.decode(reader)?);
        let mut block_type = match symbol {
            0 => self.previous,
            1 => self.current + 1,
            _ => symbol - 2,
        };
        if block_type >= self.types {
            block_type -= self.types;
        }
        let count = read_block_count(reader, count_code)?;
        Ok(Some((block_type, count)))
    }

    /// Switch to the block `next` read (if any) and count one symbol.
    #[inline]
    const fn apply(&mut self, next: Option<(usize, u32)>) {
        if let Some((block_type, count)) = next {
            self.previous = self.current;
            self.current = block_type;
            self.count = count;
        }
        self.count = self.count.saturating_sub(1);
    }

    /// The block type in effect after `next`.
    const fn effective(&self, next: Option<(usize, u32)>) -> usize {
        match next {
            Some((block_type, _)) => block_type,
            None => self.current,
        }
    }
}

fn read_block_count(reader: &mut Reader<'_>, code: &Huffman) -> Step<u32> {
    let (base, extra) = BLOCK_COUNT[usize::from(code.decode(reader)?)];
    Ok(base + reader.read(u32::from(extra))?)
}

/// The RFC's variable-length code for 0..=255 (block type and tree counts minus one).
fn read_var_u8(reader: &mut Reader<'_>) -> Step<usize> {
    if reader.read(1)? == 0 {
        return Ok(0);
    }
    let bits = reader.read(3)?;
    if bits == 0 {
        return Ok(1);
    }
    Ok((1 << bits) + reader.read(bits)? as usize)
}

fn read_context_map(reader: &mut Reader<'_>, size: usize, trees: usize) -> Step<Vec<u8>> {
    let rle_max = if reader.read(1)? == 1 {
        reader.read(4)? as usize + 1
    } else {
        0
    };
    let code = huffman::read(reader, trees + rle_max)?;
    let mut map = vec![0_u8; size];
    let mut i = 0;
    while i < size {
        let symbol = usize::from(code.decode(reader)?);
        if symbol == 0 {
            i += 1;
        } else if symbol <= rle_max {
            #[allow(clippy::cast_possible_truncation)]
            let run = (1 << symbol) + reader.read(symbol as u32)? as usize;
            if i + run > size {
                return Err(Error::InvalidContextMap.into());
            }
            i += run;
        } else {
            #[allow(clippy::cast_possible_truncation)]
            {
                map[i] = (symbol - rle_max) as u8;
            }
            i += 1;
        }
    }
    if reader.read(1)? == 1 {
        // Inverse move-to-front.
        let mut mtf: [u8; 256] = std::array::from_fn(|i| {
            #[allow(clippy::cast_possible_truncation)]
            let i = i as u8;
            i
        });
        for value in &mut map {
            let index = usize::from(*value);
            let symbol = mtf[index];
            *value = symbol;
            mtf.copy_within(0..index, 1);
            mtf[0] = symbol;
        }
    }
    Ok(map)
}

/// A compressed meta-block's header as it is read, one step at a time.
#[derive(Debug, Clone)]
struct HeaderBuild {
    step: usize,
    length: usize,
    categories: Vec<Category>,
    postfix: u32,
    direct: u32,
    modes: Vec<u8>,
    literal_trees: usize,
    literal_map: Vec<u8>,
    distance_trees: usize,
    distance_map: Vec<u8>,
    literal: Vec<Huffman>,
    command: Vec<Huffman>,
    distance: Vec<Huffman>,
}

/// A compressed meta-block being decoded.
#[derive(Debug, Clone)]
struct MetaBlock {
    /// Output bytes left in the meta-block.
    remaining: usize,
    literal: Category,
    command: Category,
    distance: Category,
    postfix: u32,
    direct: u32,
    modes: Vec<u8>,
    literal_map: Vec<u8>,
    distance_map: Vec<u8>,
    literal_codes: Vec<Huffman>,
    command_codes: Vec<Huffman>,
    distance_codes: Vec<Huffman>,
    /// Where the current command is.
    phase: Phase,
    /// The current command's literals left, copy length and implicit-zero distance.
    insert: usize,
    copy: usize,
    implicit_zero: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Command,
    Literals,
    Distance,
}

#[derive(Debug, Clone)]
enum Stage {
    StreamHeader,
    MetaHeader,
    Metadata(usize),
    Uncompressed(usize),
    Header(Box<HeaderBuild>),
    /// A compressed meta-block's commands.
    Data(Box<MetaBlock>),
    MetaDone,
    /// After the last meta-block: the padding to the byte boundary.
    End,
    Done,
}

/// The decoder's state between pushes, apart from the buffered input.
#[derive(Debug, Clone)]
pub struct Machine {
    reader: State,
    stage: Stage,
    window: Window,
    /// The largest LZ77 distance: the window size minus 16.
    max_backward: usize,
    last_metablock: bool,
    distances: [u64; 4],
    /// Where the next distance goes in `distances`.
    distance_index: usize,
    max_output: u64,
}

impl Machine {
    pub const fn new(max_output: u64) -> Self {
        Self {
            reader: State::DEFAULT,
            stage: Stage::StreamHeader,
            window: Window::new(0),
            max_backward: 0,
            last_metablock: false,
            distances: [16, 15, 11, 4],
            distance_index: 0,
            max_output,
        }
    }

    pub const fn is_done(&self) -> bool {
        matches!(self.stage, Stage::Done)
    }

    pub const fn total_out(&self) -> u64 {
        self.window.total()
    }

    /// Whether whole input bytes remain in the bit buffer.
    pub const fn buffered(&self) -> bool {
        self.reader.buffered_bytes() > 0
    }

    pub const fn reader_mut(&mut self) -> &mut State {
        &mut self.reader
    }

    /// Decode from `input` (the bytes received and not yet dropped) into `out`.
    pub fn run(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        let mut reader = Reader::new(input, self.reader);
        let result = loop {
            match self.step(&mut reader, out) {
                Ok(true) => {}
                Ok(false) | Err(Fail::NeedInput) => break Ok(()),
                Err(Fail::Error(error)) => break Err(error),
            }
        };
        self.reader = reader.state();
        self.window.flush(out);
        result
    }

    const fn check_room(&self, n: usize) -> Result<(), Error> {
        if self.window.total() + n as u64 > self.max_output {
            Err(Error::OutputLimit)
        } else {
            Ok(())
        }
    }

    /// Run one step: `Ok(true)` to go on, `Ok(false)` when the stream has ended. A step
    /// that runs out of input has rewound the reader to where it can resume.
    fn step(&mut self, reader: &mut Reader<'_>, out: &mut Vec<u8>) -> Step<bool> {
        let stage = std::mem::replace(&mut self.stage, Stage::Done);
        let result = self.advance(stage, reader, out);
        match result {
            Ok(next) => {
                let done = matches!(next, Stage::Done);
                self.stage = next;
                Ok(!done)
            }
            Err((stage, fail)) => {
                self.stage = stage;
                Err(fail)
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn advance(
        &mut self,
        stage: Stage,
        reader: &mut Reader<'_>,
        out: &mut Vec<u8>,
    ) -> Result<Stage, (Stage, Fail)> {
        match stage {
            Stage::StreamHeader => match atomic(reader, read_window_bits) {
                Ok(bits) => {
                    self.window = Window::new(1 << bits);
                    self.max_backward = (1 << bits) - 16;
                    Ok(Stage::MetaHeader)
                }
                Err(fail) => Err((Stage::StreamHeader, fail)),
            },
            Stage::MetaHeader => atomic(reader, |reader| self.meta_header(reader))
                .map_err(|fail| (Stage::MetaHeader, fail)),
            Stage::Metadata(remaining) => {
                let mut scratch = [0; 8];
                let n = reader.take_bytes(remaining, &mut scratch).len();
                if n == remaining {
                    Ok(Stage::MetaDone)
                } else {
                    Err((Stage::Metadata(remaining - n), Fail::NeedInput))
                }
            }
            Stage::Uncompressed(remaining) => {
                let mut scratch = [0; 8];
                let bytes = reader.take_bytes(remaining.min(1 << 16), &mut scratch);
                let n = bytes.len();
                if self.window.total() + n as u64 > self.max_output {
                    return Err((Stage::Uncompressed(remaining), Error::OutputLimit.into()));
                }
                self.window.write(bytes, out);
                match remaining - n {
                    0 => Ok(Stage::MetaDone),
                    left if n == 0 => Err((Stage::Uncompressed(left), Fail::NeedInput)),
                    left => Ok(Stage::Uncompressed(left)),
                }
            }
            Stage::Header(mut build) => {
                match atomic(reader, |reader| header_step(&mut build, reader)) {
                    Ok(true) => Ok(Stage::Data(Box::new(finish_header(*build)))),
                    Ok(false) => Ok(Stage::Header(build)),
                    Err(fail) => Err((Stage::Header(build), fail)),
                }
            }
            Stage::Data(mut meta) => match self.data(&mut meta, reader, out) {
                Ok(()) => Ok(Stage::MetaDone),
                Err(fail) => Err((Stage::Data(meta), fail)),
            },
            Stage::MetaDone => Ok(if self.last_metablock {
                Stage::End
            } else {
                Stage::MetaHeader
            }),
            Stage::End => match atomic(reader, Reader::align_zero) {
                Ok(()) => Ok(Stage::Done),
                Err(fail) => Err((Stage::End, fail)),
            },
            Stage::Done => Ok(Stage::Done),
        }
    }

    fn meta_header(&mut self, reader: &mut Reader<'_>) -> Step<Stage> {
        let last = reader.read(1)? == 1;
        if last && reader.read(1)? == 1 {
            self.last_metablock = true;
            return Ok(Stage::End);
        }
        let nibbles = reader.read(2)?;
        if nibbles == 3 {
            if reader.read(1)? != 0 {
                return Err(Error::InvalidHeader.into());
            }
            let bytes = reader.read(2)?;
            let mut length = 0_usize;
            for i in 0..bytes {
                let byte = reader.read(8)?;
                if i + 1 == bytes && bytes > 1 && byte == 0 {
                    return Err(Error::InvalidHeader.into());
                }
                length |= (byte as usize) << (8 * i);
            }
            if bytes > 0 {
                length += 1;
            }
            reader.align_zero()?;
            self.last_metablock = last;
            return Ok(Stage::Metadata(length));
        }
        let nibbles = nibbles + 4;
        let mut length = 0_usize;
        for i in 0..nibbles {
            let nibble = reader.read(4)?;
            if i + 1 == nibbles && nibbles > 4 && nibble == 0 {
                return Err(Error::InvalidHeader.into());
            }
            length |= (nibble as usize) << (4 * i);
        }
        length += 1;
        let uncompressed = !last && reader.read(1)? == 1;
        if uncompressed {
            reader.align_zero()?;
        }
        self.last_metablock = last;
        Ok(if uncompressed {
            Stage::Uncompressed(length)
        } else {
            Stage::Header(Box::new(HeaderBuild {
                step: 0,
                length,
                categories: Vec::with_capacity(3),
                postfix: 0,
                direct: 0,
                modes: Vec::new(),
                literal_trees: 1,
                literal_map: Vec::new(),
                distance_trees: 1,
                distance_map: Vec::new(),
                literal: Vec::new(),
                command: Vec::new(),
                distance: Vec::new(),
            }))
        })
    }
}

/// Read the next part of a compressed meta-block header: `Ok(true)` once complete.
fn header_step(build: &mut HeaderBuild, reader: &mut Reader<'_>) -> Step<bool> {
    {
        match build.step {
            0..=2 => {
                let types = read_var_u8(reader)? + 1;
                let category = if types >= 2 {
                    let type_code = huffman::read(reader, types + 2)?;
                    let count_code = huffman::read(reader, 26)?;
                    let count = read_block_count(reader, &count_code)?;
                    Category {
                        types,
                        type_code: Some(type_code),
                        count_code: Some(count_code),
                        count,
                        current: 0,
                        previous: 1,
                    }
                } else {
                    Category::single()
                };
                build.categories.push(category);
            }
            3 => {
                let postfix = reader.read(2)?;
                let direct = reader.read(4)? << postfix;
                let mut modes = Vec::with_capacity(build.categories[0].types);
                for _ in 0..build.categories[0].types {
                    #[allow(clippy::cast_possible_truncation)]
                    modes.push(reader.read(2)? as u8);
                }
                build.postfix = postfix;
                build.direct = direct;
                build.modes = modes;
            }
            4 => {
                let trees = read_var_u8(reader)? + 1;
                let size = 64 * build.categories[0].types;
                build.literal_map = if trees >= 2 {
                    read_context_map(reader, size, trees)?
                } else {
                    vec![0; size]
                };
                build.literal_trees = trees;
            }
            5 => {
                let trees = read_var_u8(reader)? + 1;
                let size = 4 * build.categories[2].types;
                build.distance_map = if trees >= 2 {
                    read_context_map(reader, size, trees)?
                } else {
                    vec![0; size]
                };
                build.distance_trees = trees;
            }
            _ => {
                if build.literal.len() < build.literal_trees {
                    build.literal.push(huffman::read(reader, 256)?);
                } else if build.command.len() < build.categories[1].types {
                    build.command.push(huffman::read(reader, 704)?);
                } else {
                    let size = 16 + build.direct as usize + (48 << build.postfix);
                    build.distance.push(huffman::read(reader, size)?);
                }
                build.step += 1;
                return Ok(build.distance.len() == build.distance_trees);
            }
        }
        build.step += 1;
        Ok(false)
    }
}

impl Machine {
    /// Decode commands until the meta-block ends.
    fn data(
        &mut self,
        meta: &mut MetaBlock,
        reader: &mut Reader<'_>,
        out: &mut Vec<u8>,
    ) -> Step<()> {
        loop {
            match meta.phase {
                Phase::Command => {
                    atomic(reader, |reader| command(meta, reader))?;
                    meta.phase = if meta.insert > 0 {
                        Phase::Literals
                    } else {
                        Phase::Distance
                    };
                }
                Phase::Literals => {
                    self.literals(meta, reader, out)?;
                    if meta.remaining == 0 {
                        return Ok(());
                    }
                    meta.phase = Phase::Distance;
                }
                Phase::Distance => {
                    atomic(reader, |reader| self.distance(meta, reader, out))?;
                    if meta.remaining == 0 {
                        return Ok(());
                    }
                    meta.phase = Phase::Command;
                }
            }
        }
    }

    fn literals(
        &mut self,
        meta: &mut MetaBlock,
        reader: &mut Reader<'_>,
        out: &mut Vec<u8>,
    ) -> Step<()> {
        if meta.insert > meta.remaining {
            return Err(Error::InvalidLength.into());
        }
        self.check_room(meta.insert)?;
        while meta.insert > 0 {
            if meta.literal.count == 0 {
                // A block switch is a step of its own.
                let next = atomic(reader, |reader| meta.literal.next(reader))?;
                meta.literal.apply(next);
                meta.literal.count += 1;
            }
            let block_type = meta.literal.current;
            let run = meta
                .insert
                .min(meta.literal.count as usize)
                .min(self.window.chunk());
            self.window.room(run, out);
            let map = &meta.literal_map[block_type * 64..block_type * 64 + 64];
            let codes = &meta.literal_codes;
            let decoded = match meta.modes[block_type] {
                0 => literal_run(reader, &mut self.window, run, |p1, _| p1 & 0x3f, map, codes),
                1 => literal_run(reader, &mut self.window, run, |p1, _| p1 >> 2, map, codes),
                2 => literal_run(
                    reader,
                    &mut self.window,
                    run,
                    |p1, p2| LUT0[usize::from(p1)] | LUT1[usize::from(p2)],
                    map,
                    codes,
                ),
                _ => literal_run(
                    reader,
                    &mut self.window,
                    run,
                    |p1, p2| (LUT2[usize::from(p1)] << 3) | LUT2[usize::from(p2)],
                    map,
                    codes,
                ),
            };
            #[allow(clippy::cast_possible_truncation)]
            {
                meta.literal.count -= decoded as u32;
            }
            meta.insert -= decoded;
            meta.remaining -= decoded;
            if decoded < run {
                return Err(Fail::NeedInput);
            }
        }
        Ok(())
    }

    fn distance(
        &mut self,
        meta: &mut MetaBlock,
        reader: &mut Reader<'_>,
        out: &mut Vec<u8>,
    ) -> Step<()> {
        let (code, distance) = if meta.implicit_zero {
            (0, self.distances[(self.distance_index + 3) & 3])
        } else {
            let next = meta.distance.next(reader)?;
            let block_type = meta.distance.effective(next);
            let context = meta.copy.min(5) - 2;
            let tree = meta.distance_map[block_type * 4 + context];
            let code = u32::from(meta.distance_codes[usize::from(tree)].decode(reader)?);
            let distance = self.decode_distance(meta, code, reader)?;
            meta.distance.apply(next);
            (code, distance)
        };
        #[allow(clippy::cast_possible_truncation)]
        let max_distance = self.window.total().min(self.max_backward as u64);
        if distance > max_distance {
            if distance > MAX_ALLOWED_DISTANCE {
                return Err(Error::InvalidDistance.into());
            }
            if !(MIN_WORD..=MAX_WORD).contains(&meta.copy) {
                return Err(Error::InvalidDictionaryReference.into());
            }
            #[allow(clippy::cast_possible_truncation)]
            let word_id = (distance - max_distance - 1) as usize;
            let mut word = [0; MAX_TRANSFORMED];
            let length = dictionary::word(meta.copy, word_id, &mut word)
                .ok_or(Error::InvalidDictionaryReference)?;
            if length > meta.remaining {
                return Err(Error::InvalidLength.into());
            }
            self.check_room(length)?;
            self.window.write(&word[..length], out);
            meta.remaining -= length;
        } else {
            if code != 0 {
                self.distances[self.distance_index & 3] = distance;
                self.distance_index = self.distance_index.wrapping_add(1);
            }
            if meta.copy > meta.remaining {
                return Err(Error::InvalidLength.into());
            }
            self.check_room(meta.copy)?;
            #[allow(clippy::cast_possible_truncation)]
            self.window.copy(distance as usize, meta.copy, out);
            meta.remaining -= meta.copy;
        }
        Ok(())
    }

    /// The distance a distance code (and its extra bits) stands for.
    fn decode_distance(&self, meta: &MetaBlock, code: u32, reader: &mut Reader<'_>) -> Step<u64> {
        let last = |back: usize| self.distances[(self.distance_index + 4 - back) & 3];
        let special = |base: u64, delta: i64| -> Step<u64> {
            let distance = base.cast_signed() + delta;
            if distance <= 0 {
                Err(Error::InvalidDistance.into())
            } else {
                Ok(distance.cast_unsigned())
            }
        };
        Ok(match code {
            0..=3 => last(code as usize + 1),
            4..=9 => special(last(1), [-1, 1, -2, 2, -3, 3][code as usize - 4])?,
            10..=15 => special(last(2), [-1, 1, -2, 2, -3, 3][code as usize - 10])?,
            _ if code < 16 + meta.direct => u64::from(code - 15),
            _ => {
                let code = code - meta.direct - 16;
                let extra_bits = 1 + (code >> (meta.postfix + 1));
                let high = code >> meta.postfix;
                let low = code & ((1 << meta.postfix) - 1);
                let offset = ((2 + u64::from(high & 1)) << extra_bits) - 4;
                let extra = u64::from(reader.read(extra_bits)?);
                ((offset + extra) << meta.postfix) + u64::from(low) + u64::from(meta.direct) + 1
            }
        })
    }
}

/// Decode up to `run` literals of one block, each under the code `context` and `map`
/// pick: how many were decoded before the input ran out.
#[inline]
fn literal_run(
    reader: &mut Reader<'_>,
    window: &mut Window,
    run: usize,
    context: impl Fn(u8, u8) -> u8,
    map: &[u8],
    codes: &[Huffman],
) -> usize {
    let mut p1 = window.back(1);
    let mut p2 = window.back(2);
    let mut i = 0;
    // While whole words of input remain, three literals (15 bits each at most) fit in
    // one refill and cannot run out of input.
    while i < run && reader.can_refill_fully() {
        reader.refill();
        for _ in 0..3 {
            if i == run {
                break;
            }
            let code = &codes[usize::from(map[usize::from(context(p1, p2))])];
            #[allow(clippy::cast_possible_truncation)]
            let byte = code.decode_unchecked(reader) as u8;
            window.push(byte);
            p2 = p1;
            p1 = byte;
            i += 1;
        }
    }
    while i < run {
        let code = &codes[usize::from(map[usize::from(context(p1, p2))])];
        let mark = reader.mark();
        let Ok(symbol) = code.decode(reader) else {
            reader.rewind(mark);
            return i;
        };
        #[allow(clippy::cast_possible_truncation)]
        let byte = symbol as u8;
        window.push(byte);
        p2 = p1;
        p1 = byte;
        i += 1;
    }
    run
}

/// Run a step that reads all its bits before changing state, rewinding the reader if
/// the input runs out inside it.
fn atomic<'a, T>(reader: &mut Reader<'a>, f: impl FnOnce(&mut Reader<'a>) -> Step<T>) -> Step<T> {
    let mark = reader.mark();
    let result = f(reader);
    if matches!(result, Err(Fail::NeedInput)) {
        reader.rewind(mark);
    }
    result
}

fn read_window_bits(reader: &mut Reader<'_>) -> Step<u32> {
    if reader.read(1)? == 0 {
        return Ok(16);
    }
    let n = reader.read(3)?;
    if n != 0 {
        return Ok(17 + n);
    }
    match reader.read(3)? {
        0 => Ok(17),
        1 => Err(Error::InvalidWindowBits.into()),
        m => Ok(8 + m),
    }
}

fn finish_header(build: HeaderBuild) -> MetaBlock {
    let mut categories = build.categories.into_iter();
    let literal = categories.next().unwrap_or_else(Category::single);
    let command = categories.next().unwrap_or_else(Category::single);
    let distance = categories.next().unwrap_or_else(Category::single);
    MetaBlock {
        remaining: build.length,
        literal,
        command,
        distance,
        postfix: build.postfix,
        direct: build.direct,
        modes: build.modes,
        literal_map: build.literal_map,
        distance_map: build.distance_map,
        literal_codes: build.literal,
        command_codes: build.command,
        distance_codes: build.distance,
        phase: Phase::Command,
        insert: 0,
        copy: 0,
        implicit_zero: false,
    }
}

/// Read an insert-and-copy command into `meta`.
fn command(meta: &mut MetaBlock, reader: &mut Reader<'_>) -> Step<()> {
    let next = meta.command.next(reader)?;
    let block_type = meta.command.effective(next);
    let symbol = usize::from(meta.command_codes[block_type].decode(reader)?);
    let (insert_base, copy_base, implicit_zero) = COMMAND_RANGES[symbol >> 6];
    let (insert, insert_extra) = INSERT[insert_base + ((symbol >> 3) & 7)];
    let (copy, copy_extra) = COPY[copy_base + (symbol & 7)];
    let insert = insert + reader.read(u32::from(insert_extra))?;
    let copy = copy + reader.read(u32::from(copy_extra))?;
    meta.command.apply(next);
    meta.insert = insert as usize;
    meta.copy = copy as usize;
    meta.implicit_zero = implicit_zero;
    Ok(())
}
