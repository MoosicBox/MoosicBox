//! Compression (RFC 1951): LZ77 tokens under per-block Huffman codes.

// Token packing and bit output narrow values whose ranges the format bounds.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_lossless,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::many_single_char_names
)]

use crate::Format;
use crate::checksum::{Adler32, Crc32};
use crate::tables::{
    CODE_LENGTH_ORDER, CODE_LENGTH_SYMBOLS, DIST_BASE, DIST_EXTRA, DIST_SYMBOLS, END_OF_BLOCK,
    FIXED_DIST_LENGTHS, FIXED_LITLEN_LENGTHS, LENGTH_BASE, LENGTH_EXTRA, LENGTH_SYMBOL,
    LITLEN_SYMBOLS, MAX_CODE_BITS, MAX_CODE_LENGTH_BITS, MAX_DISTANCE, MAX_MATCH, MIN_MATCH,
    canonical_codes, dist_symbol, merged_codes,
};

/// How hard to look for repeated data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// No compression: stored blocks.
    Store,
    /// Runs of a repeated byte only, as matches one byte back. Filtered image rows are
    /// mostly small values and runs, so this suits PNG at a fraction of the cost of search.
    RunLength,
    /// Greedy matching with one probe per position, for data compressed on every request.
    Fast,
    /// Lazy matching over longer hash chains: zlib's default trade-off.
    Balanced,
    /// Lazy matching over the longest hash chains, as zlib's level 9: the smallest output,
    /// at several times [`Level::Balanced`]'s cost on repetitive data.
    Best,
}

#[derive(Debug, Clone, Copy)]
struct Search {
    /// Hash chain links followed per position.
    chain: usize,
    /// Stop searching at a match this long.
    nice: usize,
    /// Look for a better match at the next position only below this length.
    lazy: usize,
    /// Follow a quarter of the chain once the current match is this long.
    good: usize,
}

impl Level {
    /// The level nearest zlib's numeric `level` (0 stores; 1-3 are fast; 4-6 balanced; 7
    /// and above best).
    #[must_use]
    pub const fn from_zlib(level: u8) -> Self {
        match level {
            0 => Self::Store,
            1..=3 => Self::Fast,
            4..=6 => Self::Balanced,
            _ => Self::Best,
        }
    }

    /// Lazy matching parameters, for the levels that search hash chains.
    const fn search(self) -> Option<Search> {
        match self {
            Self::Store | Self::RunLength | Self::Fast => None,
            // miniz's level 6: 128 candidates, a quarter of them once a match reaches 32 bytes,
            // and a deferred decision on every match shorter than 128.
            Self::Balanced => Some(Search {
                chain: 128,
                nice: 258,
                lazy: 128,
                good: 32,
            }),
            // zlib's level 9: 4096 candidates, a quarter of them past 32 bytes, always lazy.
            Self::Best => Some(Search {
                chain: 4096,
                nice: 258,
                lazy: 258,
                good: 32,
            }),
        }
    }
}

const WINDOW: usize = MAX_DISTANCE;
/// Matches are only sought where a whole longest match (and a hashing word) fits.
const LOOKAHEAD: usize = MAX_MATCH + 8;
const HASH_BITS: u32 = 15;
const GREEDY_HASH_BITS: u32 = 14;
const NO_POSITION: u32 = 0;
/// A block ends once it holds this many tokens.
const BLOCK_TOKENS: usize = 1 << 15;
/// Runs shorter than this cost less as literals.
const MIN_RUN: usize = 4;
const MATCH_FLAG: u32 = 1 << 31;

/// The tokens of the block being built, with their symbol frequencies.
#[derive(Debug, Clone)]
struct Block {
    tokens: Box<[u32]>,
    len: usize,
    litlen_freq: [u32; LITLEN_SYMBOLS],
    dist_freq: [u32; DIST_SYMBOLS],
}

impl Block {
    /// A block for up to `BLOCK_TOKENS`, or fewer when the whole input is known to be small.
    fn new(expected: usize) -> Self {
        Self {
            tokens: vec![0; expected.min(BLOCK_TOKENS)].into_boxed_slice(),
            len: 0,
            litlen_freq: [0; LITLEN_SYMBOLS],
            dist_freq: [0; DIST_SYMBOLS],
        }
    }

    /// Room for at least one more token.
    #[inline]
    const fn has_room(&self) -> bool {
        self.len < self.tokens.len()
    }

    fn tokens(&self) -> &[u32] {
        &self.tokens[..self.len]
    }

    #[inline]
    fn literal(&mut self, byte: u8) {
        self.tokens[self.len] = u32::from(byte);
        self.len += 1;
        self.litlen_freq[usize::from(byte)] += 1;
    }

    #[inline]
    fn matched(&mut self, length: usize, distance: usize) {
        self.tokens[self.len] =
            MATCH_FLAG | ((distance as u32 - 1) << 9) | (length - MIN_MATCH) as u32;
        self.len += 1;
        self.litlen_freq[257 + usize::from(LENGTH_SYMBOL[length - MIN_MATCH])] += 1;
        self.dist_freq[dist_symbol(distance)] += 1;
    }

    const fn clear(&mut self) {
        self.len = 0;
        self.litlen_freq = [0; LITLEN_SYMBOLS];
        self.dist_freq = [0; DIST_SYMBOLS];
    }
}

/// Hash chains over window positions (stored plus one; zero is "none").
#[derive(Debug, Clone)]
struct Chains {
    head: Vec<u32>,
    prev: Vec<u32>,
}

/// The chain a position belongs to, from its first three bytes (the low bytes of `word`).
#[inline]
const fn hash_word(word: u32) -> usize {
    ((word & 0x00ff_ffff).wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS)) as usize
}

#[inline]
fn hash(w: &[u8], pos: usize) -> usize {
    w.get(pos..pos + 4).map_or_else(
        || {
            let third = u32::from(w[pos + 2]) << 16;
            hash_word(u32::from(w[pos]) | u32::from(w[pos + 1]) << 8 | third)
        },
        |word| hash_word(u32::from_le_bytes([word[0], word[1], word[2], word[3]])),
    )
}

impl Chains {
    fn new() -> Self {
        Self {
            head: vec![NO_POSITION; 1 << HASH_BITS],
            prev: vec![NO_POSITION; WINDOW],
        }
    }

    /// Link `pos` into its chain and return the previous head.
    #[inline]
    fn insert(&mut self, w: &[u8], pos: usize) -> u32 {
        let h = hash(w, pos);
        let head = self.head[h];
        self.prev[pos % WINDOW] = head;
        self.head[h] = pos as u32 + 1;
        head
    }

    fn slide(&mut self) {
        // Two plain loops (not one chained iterator) so each vectorizes: this runs over
        // every head and link once per window of input.
        let shift = WINDOW as u32;
        for entry in &mut self.head {
            *entry = entry.saturating_sub(shift);
        }
        for entry in &mut self.prev {
            *entry = entry.saturating_sub(shift);
        }
    }

    /// The longest match for `pos` along the chain from `candidate`, if longer than `best`.
    #[inline]
    fn longest(
        &self,
        w: &[u8],
        pos: usize,
        mut candidate: u32,
        mut best: usize,
        search: Search,
    ) -> Option<(usize, usize)> {
        let max = MAX_MATCH.min(w.len() - pos);
        if best >= max || candidate == NO_POSITION || max < 4 {
            return None;
        }
        let w = &w[..pos + max];
        let first = read_u32(w, pos) & 0x00ff_ffff;
        let mut chain = if best >= search.good {
            search.chain / 4
        } else {
            search.chain
        };
        let mut found = None;
        while candidate != NO_POSITION && chain > 0 {
            let c = candidate as usize - 1;
            if c >= pos || pos - c > MAX_DISTANCE {
                break;
            }
            // The two bytes ending where a longer match must reach reject most candidates.
            if read_u16(w, c + best - 1) == read_u16(w, pos + best - 1)
                && read_u32(w, c) & 0x00ff_ffff == first
            {
                let length = common_prefix(w, c, pos, max);
                if length > best {
                    best = length;
                    found = Some((length, pos - c));
                    if length >= search.nice || length == max {
                        break;
                    }
                }
            }
            candidate = self.prev[c % WINDOW];
            chain -= 1;
        }
        found
    }
}

#[inline]
const fn read_u32(w: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([w[i], w[i + 1], w[i + 2], w[i + 3]])
}

#[inline]
const fn read_u16(w: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([w[i], w[i + 1]])
}

#[inline]
fn read_u64(w: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(w[i..i + 8].try_into().unwrap_or([0; 8]))
}

/// How many leading bytes the strings at `a` and `b` share, up to `max` (`b + max` is
/// within `w`, and `a < b`).
#[inline]
fn common_prefix(w: &[u8], a: usize, b: usize, max: usize) -> usize {
    let mut n = 0;
    while n + 8 <= max {
        let x = read_u64(w, a + n) ^ read_u64(w, b + n);
        if x != 0 {
            return n + (x.trailing_zeros() / 8) as usize;
        }
        n += 8;
    }
    while n < max && w[a + n] == w[b + n] {
        n += 1;
    }
    n
}

/// Lazy matching state carried between calls: whether the byte before the next position
/// is still to be emitted, and the match found starting there.
#[derive(Debug, Clone, Copy, Default)]
struct Pending {
    literal: bool,
    matched: Option<(usize, usize)>,
}

/// Little-endian bit output.
#[derive(Debug, Clone, Copy, Default)]
struct BitWriter {
    bits: u64,
    count: u32,
}

impl BitWriter {
    #[inline]
    fn put(&mut self, bits: u32, n: u32, out: &mut Vec<u8>) {
        self.bits |= u64::from(bits) << self.count;
        self.count += n;
        if self.count >= 32 {
            out.extend_from_slice(&(self.bits as u32).to_le_bytes());
            self.bits >>= 32;
            self.count -= 32;
        }
    }

    fn flush(&mut self, out: &mut Vec<u8>) {
        let bytes = self.count.div_ceil(8);
        out.extend_from_slice(&self.bits.to_le_bytes()[..bytes as usize]);
        *self = Self::default();
    }
}

/// A streaming compressor: feed input with [`Deflater::write`], end with
/// [`Deflater::finish`]; both append compressed bytes to the caller's buffer.
#[derive(Debug, Clone)]
pub struct Deflater {
    format: Format,
    level: Level,
    started: bool,
    engine: Engine,
    adler: Adler32,
    crc: Crc32,
    size: u32,
}

#[derive(Debug, Clone)]
enum Engine {
    Search(Box<Lz77>),
    Runs(Box<RunCoder>),
    Store(StoreCoder),
}

impl Deflater {
    /// A compressor for `format` at `level`.
    #[must_use]
    pub fn new(format: Format, level: Level) -> Self {
        Self::with_expected_size(format, level, usize::MAX)
    }

    /// A compressor sized for about `size` bytes of input (it accepts any amount).
    #[must_use]
    pub fn with_expected_size(format: Format, level: Level, size: usize) -> Self {
        Self {
            format,
            level,
            started: false,
            engine: match level {
                Level::Store => Engine::Store(StoreCoder::default()),
                Level::RunLength => Engine::Runs(Box::new(RunCoder::new(size))),
                Level::Fast | Level::Balanced | Level::Best => {
                    Engine::Search(Box::new(Lz77::new(level, size)))
                }
            },
            adler: Adler32::new(),
            crc: Crc32::new(),
            size: 0,
        }
    }

    /// Compress `data`, appending whatever output is ready to `out`.
    pub fn write(&mut self, data: &[u8], out: &mut Vec<u8>) {
        self.header(out);
        match self.format {
            Format::Raw => {}
            Format::Zlib | Format::ZlibOrRaw => self.adler.update(data),
            Format::Gzip => {
                self.crc.update(data);
                self.size = self.size.wrapping_add(data.len() as u32);
            }
        }
        match &mut self.engine {
            Engine::Search(lz77) => lz77.write(data, out),
            Engine::Runs(runs) => runs.write(data, out),
            Engine::Store(store) => store.write(data, out),
        }
    }

    /// Compress the rest and append the end of the stream to `out`.
    pub fn finish(mut self, out: &mut Vec<u8>) {
        self.header(out);
        match &mut self.engine {
            Engine::Search(lz77) => lz77.finish(out),
            Engine::Runs(runs) => runs.finish(out),
            Engine::Store(store) => store.finish(out),
        }
        match self.format {
            Format::Raw => {}
            Format::Zlib | Format::ZlibOrRaw => {
                out.extend_from_slice(&self.adler.finish().to_be_bytes());
            }
            Format::Gzip => {
                out.extend_from_slice(&self.crc.finish().to_le_bytes());
                out.extend_from_slice(&self.size.to_le_bytes());
            }
        }
    }

    fn header(&mut self, out: &mut Vec<u8>) {
        if std::mem::replace(&mut self.started, true) {
            return;
        }
        match self.format {
            Format::Raw => {}
            // 32 KiB window; the level hint is informational.
            Format::Zlib | Format::ZlibOrRaw => out.extend_from_slice(match self.level {
                Level::Store | Level::RunLength | Level::Fast => &[0x78, 0x01],
                Level::Balanced => &[0x78, 0x9c],
                Level::Best => &[0x78, 0xda],
            }),
            // No name, time or extra fields; "unknown" operating system.
            Format::Gzip => out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff]),
        }
        if let Engine::Runs(runs) = &mut self.engine {
            runs.start(out);
        }
    }
}

/// LZ77 with hash chains: tokens buffered per block, each block in its cheapest encoding.
#[derive(Debug, Clone)]
struct Lz77 {
    level: Level,
    window: Vec<u8>,
    /// Next window position to tokenize.
    pos: usize,
    /// Window position of the first byte the current block covers, while the window still
    /// holds it (a block may only be stored while its bytes are at hand).
    block_start: Option<usize>,
    chains: Chains,
    pending: Pending,
    block: Block,
    bits: BitWriter,
}

impl Lz77 {
    fn new(level: Level, size: usize) -> Self {
        Self {
            level,
            window: Vec::with_capacity(size.min(2 * WINDOW)),
            pos: 0,
            block_start: Some(0),
            chains: if level == Level::Fast {
                Chains {
                    head: vec![NO_POSITION; 1 << GREEDY_HASH_BITS],
                    prev: Vec::new(),
                }
            } else {
                Chains::new()
            },
            pending: Pending::default(),
            block: Block::new(size.max(64)),
            bits: BitWriter::default(),
        }
    }

    fn write(&mut self, mut data: &[u8], out: &mut Vec<u8>) {
        while !data.is_empty() {
            if self.window.len() == 2 * WINDOW {
                self.tokenize(false, out);
                self.slide();
            }
            let n = data.len().min(2 * WINDOW - self.window.len());
            self.window.extend_from_slice(&data[..n]);
            data = &data[n..];
        }
    }

    fn finish(&mut self, out: &mut Vec<u8>) {
        self.tokenize(true, out);
        self.end_block(true, out);
        self.bits.flush(out);
    }

    /// Drop the older half of a full window, keeping a whole match distance of history.
    fn slide(&mut self) {
        self.window.drain(..WINDOW);
        self.pos -= WINDOW;
        self.block_start = self.block_start.and_then(|start| start.checked_sub(WINDOW));
        self.chains.slide();
    }

    /// Tokenize the window up to where lookahead runs out (everything, if `last`).
    fn tokenize(&mut self, last: bool, out: &mut Vec<u8>) {
        let end = if last {
            self.window.len()
        } else {
            self.window.len().saturating_sub(LOOKAHEAD)
        };
        while self.pos < end {
            if !self.block.has_room() {
                self.end_block(false, out);
            }
            let w = &self.window;
            self.pos = match self.level.search() {
                None => greedy(w, self.pos, end, &mut self.chains.head, &mut self.block),
                Some(search) => lazy(
                    w,
                    self.pos,
                    end,
                    &mut self.chains,
                    &mut self.block,
                    &mut self.pending,
                    search,
                ),
            };
        }
        if last {
            let pending = std::mem::take(&mut self.pending);
            match pending.matched {
                Some((length, distance)) => self.block.matched(length, distance),
                None if pending.literal => self.block.literal(self.window[self.pos - 1]),
                None => {}
            }
        }
    }

    /// Emit the tokens so far as one block, in whichever encoding is smallest.
    fn end_block(&mut self, last: bool, out: &mut Vec<u8>) {
        // Raw bytes the tokens cover: everything before pos, less a held-back byte.
        let covered = self.pos - usize::from(self.pending.literal);
        if !last && self.block.len == 0 {
            return;
        }
        let block = &mut self.block;
        block.litlen_freq[END_OF_BLOCK] = 1;
        let mut litlen_lengths = [0_u8; LITLEN_SYMBOLS];
        let mut dist_lengths = [0_u8; DIST_SYMBOLS];
        huffman_lengths(&block.litlen_freq, MAX_CODE_BITS, &mut litlen_lengths);
        huffman_lengths(&block.dist_freq, MAX_CODE_BITS, &mut dist_lengths);
        let header = DynamicHeader::new(&litlen_lengths, &dist_lengths);

        let extra: u64 = block.litlen_freq[257..]
            .iter()
            .zip(LENGTH_EXTRA)
            .chain(block.dist_freq.iter().zip(DIST_EXTRA))
            .map(|(&f, e)| u64::from(f) * u64::from(e))
            .sum();
        let cost = |litlen: &[u8], dist: &[u8]| -> u64 {
            let weigh = |freq: &[u32], lengths: &[u8]| -> u64 {
                freq.iter()
                    .zip(lengths)
                    .map(|(&f, &n)| u64::from(f) * u64::from(n))
                    .sum()
            };
            weigh(&block.litlen_freq, litlen) + weigh(&block.dist_freq, dist) + extra
        };
        let dynamic = 3 + header.bits() + cost(&litlen_lengths, &dist_lengths);
        let fixed = 3 + cost(
            &FIXED_LITLEN_LENGTHS[..LITLEN_SYMBOLS],
            &FIXED_DIST_LENGTHS[..DIST_SYMBOLS],
        );
        let raw = self.block_start.map(|start| &self.window[start..covered]);
        let stored = raw.map_or(u64::MAX, |raw| {
            let blocks = raw.len().div_ceil(0xffff).max(1) as u64;
            blocks * (3 + 7 + 32) + 8 * raw.len() as u64
        });

        let last_bit = u32::from(last);
        if let Some(raw) = raw.filter(|_| stored < dynamic.min(fixed)) {
            let mut chunks = raw.chunks(0xffff).peekable();
            if chunks.peek().is_none() {
                stored_block(&mut self.bits, &[], last_bit, out);
            }
            while let Some(chunk) = chunks.next() {
                let final_bit = if chunks.peek().is_none() { last_bit } else { 0 };
                stored_block(&mut self.bits, chunk, final_bit, out);
            }
        } else {
            let codes = if fixed <= dynamic {
                self.bits.put(last_bit | 1 << 1, 3, out);
                Codes::new(&FIXED_LITLEN_LENGTHS, &FIXED_DIST_LENGTHS)
            } else {
                self.bits.put(last_bit | 2 << 1, 3, out);
                header.write(&mut self.bits, out);
                Codes::new(&litlen_lengths, &dist_lengths)
            };
            emit(block.tokens(), &codes, &mut self.bits, out);
        }
        block.clear();
        self.block_start = Some(covered);
    }
}

/// Literal/length code lengths for the first run-length block: Huffman lengths for a model of
/// filtered image rows (signed residuals falling off geometrically, a heavy tail, and runs
/// of up to 258), as [`run_length_model`] computes them.
const RUN_LENGTH_CODE: [u8; LITLEN_SYMBOLS] = [
    3, 4, 4, 5, 5, 6, 6, 6, 7, 7, 7, 7, 7, 7, 7, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 9, 9, 9,
    9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10,
    10, 10, 10, 10, 10, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11,
    11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11,
    11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10,
    10, 10, 10, 10, 10, 10, 10, 10, 10, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 8, 8, 8, 8,
    8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 7, 7, 7, 7, 7, 7, 7, 6, 6, 6, 5, 5, 4, 4, 15, 15, 8, 8, 8, 9, 9,
    9, 9, 9, 9, 9, 10, 10, 10, 11, 11, 11, 12, 13, 13, 14, 14, 14, 14, 14, 15, 15, 14, 7,
];

/// [`RUN_LENGTH_CODE`]'s codes, merged with their lengths.
const RUN_LENGTH_CODES: [u32; LITLEN_SYMBOLS] = merged_codes(&RUN_LENGTH_CODE);
/// The size of the header announcing [`RUN_LENGTH_CODE`] and the distance code.
const RUN_LENGTH_HEADER_BITS: u64 = 435;
/// The run-length coder's distance code: symbols 0 and 1, one bit each; 0 is distance 1.
const DISTANCE_ONE: u32 = merged_codes(&[1, 1])[0];

/// Symbol frequencies the run-length code is the Huffman code of.
#[cfg(test)]
pub fn run_length_model() -> [u32; LITLEN_SYMBOLS] {
    let mut freq = [0_u32; LITLEN_SYMBOLS];
    let decay = |base: f64, ratio: f64, n: u32| {
        let mut value = base;
        for _ in 0..n {
            value *= ratio;
        }
        value
    };
    for (byte, f) in freq[..END_OF_BLOCK].iter_mut().enumerate() {
        let residual = u32::from((byte as u8 as i8).unsigned_abs());
        *f = (decay(1.0e6, 0.6, residual) + decay(1.0e5, 0.95, residual) + 2500.0) as u32;
    }
    freq[END_OF_BLOCK] = 1;
    for (i, &base) in crate::tables::LENGTH_BASE.iter().enumerate() {
        let base = usize::from(base);
        freq[257 + i] = match base {
            0..MIN_RUN => 1,
            MAX_MATCH => 60_000,
            _ => decay(4.0e4, 0.93, base as u32) as u32 + 400,
        };
    }
    freq
}

/// Bytes of input per run-length block: each block's code is the Huffman code of the
/// previous block's symbols, so the stream adapts in one pass. Input announced as no more
/// than this is held instead and coded with its own symbols' code.
const RUN_BLOCK: usize = 1 << 18;
/// The longest run-length code, so that four literals fit the bit buffer at once.
const RUN_LITERAL_BITS: u8 = 12;

/// Run-length coding: literals, and runs of zero bytes (filtered image rows'
/// commonest value) as matches one back. Each block is coded with the Huffman code of the
/// symbols of the block before it; the first with [`RUN_LENGTH_CODE`]. Input that fits one
/// block has none before it to learn from, so it is held until the end, its symbols are
/// counted, and it is written with whichever code makes it smallest, header included.
#[derive(Debug, Clone)]
struct RunCoder {
    /// The current block's codes: bits in the low half, length in the high half.
    litlen: [u32; LITLEN_SYMBOLS],
    distance_one: u32,
    /// Input not yet coded, while all of it may fit one block.
    held: Option<Vec<u8>>,
    /// Symbols of the current block: for the next block's code, or for held input's own.
    /// The literals [`Self::count_word`] counts are in `lanes` until [`Self::count_lanes`].
    freq: [u32; LITLEN_SYMBOLS],
    /// Literals counted by their position in a word. Neighbouring pixels often filter to the
    /// same bytes, and one table would make each count wait for the store of the last.
    lanes: [[u32; 256]; 8],
    /// Input bytes in the current block.
    block_bytes: usize,
    /// Zero bytes seen but not yet emitted.
    run: usize,
    acc: u64,
    count: u32,
    /// Output staged for whole-word stores, `staged` bytes of it so far.
    stage: Box<[u8; STAGE + 16]>,
    staged: usize,
}

/// Output staged before it is appended to the caller's buffer.
const STAGE: usize = 4096;

impl RunCoder {
    /// A coder for about `size` bytes of input.
    fn new(size: usize) -> Self {
        Self {
            litlen: RUN_LENGTH_CODES,
            distance_one: DISTANCE_ONE,
            held: (size <= RUN_BLOCK).then(|| Vec::with_capacity(size)),
            freq: [0; LITLEN_SYMBOLS],
            lanes: [[0; 256]; 8],
            block_bytes: 0,
            run: 0,
            acc: 0,
            count: 0,
            stage: Box::new([0; STAGE + 16]),
            staged: 0,
        }
    }

    fn use_code(&mut self, litlen_lengths: &[u8], dist_lengths: &[u8]) {
        let codes = Codes::new(litlen_lengths, dist_lengths);
        self.litlen.copy_from_slice(&codes.litlen[..LITLEN_SYMBOLS]);
        self.distance_one = codes.dist[0];
    }

    /// Open a dynamic block (the last if `last_bit` is one) announcing `header`.
    fn open_block(&mut self, last_bit: u32, header: &DynamicHeader, out: &mut Vec<u8>) {
        self.spill(out);
        let mut bits = BitWriter {
            bits: self.acc,
            count: self.count,
        };
        bits.put(last_bit | 2 << 1, 3, out);
        header.write(&mut bits, out);
        self.acc = bits.bits;
        self.count = bits.count;
        self.flush(out);
    }

    fn start(&mut self, out: &mut Vec<u8>) {
        if self.held.is_none() {
            self.open_block(0, &DynamicHeader::new(&RUN_LENGTH_CODE, &[1, 1]), out);
        }
    }

    /// Code all the input there is as one block, the last, in the smallest of its own
    /// symbols' code, the built-in one and the format's fixed one.
    fn write_held(&mut self, held: &[u8], out: &mut Vec<u8>) {
        self.encode::<true, false>(held, out);
        self.end_run::<true, false>(out);
        self.count_lanes();
        self.freq[END_OF_BLOCK] = 1;
        let matches: u64 = self.freq[END_OF_BLOCK + 1..]
            .iter()
            .map(|&f| u64::from(f))
            .sum();
        // Matches' extra bits cost the same in every code.
        let cost = |lengths: &[u8], distance_bits: u64| -> u64 {
            let symbols: u64 = self
                .freq
                .iter()
                .zip(lengths)
                .map(|(&f, &length)| u64::from(f) * u64::from(length))
                .sum();
            symbols + matches * distance_bits
        };
        let mut lengths = [0; LITLEN_SYMBOLS];
        huffman_lengths(&self.freq, RUN_LITERAL_BITS, &mut lengths);
        let fitted_header = DynamicHeader::new(&lengths, &[1, 1]);
        let fitted = fitted_header.bits() + cost(&lengths, 1);
        let built_in = RUN_LENGTH_HEADER_BITS + cost(&RUN_LENGTH_CODE, 1);
        let fixed = cost(&FIXED_LITLEN_LENGTHS, u64::from(FIXED_DIST_LENGTHS[0]));
        if fixed <= fitted.min(built_in) {
            self.put_bits(1 | 1 << 1, 3);
            self.use_code(&FIXED_LITLEN_LENGTHS, &FIXED_DIST_LENGTHS);
        } else if fitted <= built_in {
            self.open_block(1, &fitted_header, out);
            self.use_code(&lengths, &[1, 1]);
        } else {
            self.open_block(1, &DynamicHeader::new(&RUN_LENGTH_CODE, &[1, 1]), out);
        }
        out.reserve((fitted.min(built_in).min(fixed) / 8) as usize + 32);
        self.encode::<false, true>(held, out);
        self.end_run::<false, true>(out);
        self.put(self.litlen[END_OF_BLOCK]);
        self.flush(out);
    }

    /// End the block and open the next with the code of its symbols.
    fn next_block(&mut self, out: &mut Vec<u8>) {
        self.end_run::<true, true>(out);
        self.put(self.litlen[END_OF_BLOCK]);
        self.flush(out);
        self.count_lanes();
        self.freq[END_OF_BLOCK] = 1;
        // Every symbol keeps a code: the next block may use any of them.
        for f in &mut self.freq {
            *f = f.saturating_mul(4).max(1);
        }
        let mut lengths = [0; LITLEN_SYMBOLS];
        huffman_lengths(&self.freq, RUN_LITERAL_BITS, &mut lengths);
        self.open_block(0, &DynamicHeader::new(&lengths, &[1, 1]), out);
        self.use_code(&lengths, &[1, 1]);
        self.freq = [0; LITLEN_SYMBOLS];
        self.block_bytes = 0;
    }

    /// Add a merged code (bits low, length high).
    #[inline]
    fn put(&mut self, code: u32) {
        self.put_bits(u64::from(code & 0xffff), code >> 16);
    }

    #[inline]
    const fn put_bits(&mut self, bits: u64, n: u32) {
        self.acc |= bits << self.count;
        self.count += n;
    }

    /// Stage the whole bytes of the bit buffer (it holds at most 63 bits), without checking
    /// that there is room for more.
    #[allow(clippy::inline_always)] // Measured: the run coder's inner loop needs it.
    #[inline(always)]
    fn store(&mut self) {
        self.stage[self.staged..self.staged + 8].copy_from_slice(&self.acc.to_le_bytes());
        self.staged += (self.count / 8) as usize;
        self.acc >>= self.count & !7;
        self.count &= 7;
    }

    /// Stage the whole bytes of the bit buffer, leaving room for two more stores.
    #[inline]
    fn flush(&mut self, out: &mut Vec<u8>) {
        self.store();
        if self.staged >= STAGE {
            self.spill(out);
        }
    }

    /// Append the staged output.
    fn spill(&mut self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.stage[..self.staged]);
        self.staged = 0;
    }

    /// Count the low `8 - drop` bytes of `word` as literals. The `drop` bytes left out must be
    /// zero.
    #[allow(clippy::inline_always)] // Measured: the run coder's inner loop needs it.
    #[inline(always)]
    fn count_word(&mut self, word: u64, drop: usize) {
        let [a, b, c, d, e, f, g, h] = word.to_le_bytes();
        let lanes = &mut self.lanes;
        lanes[0][usize::from(a)] += 1;
        lanes[1][usize::from(b)] += 1;
        lanes[2][usize::from(c)] += 1;
        lanes[3][usize::from(d)] += 1;
        lanes[4][usize::from(e)] += 1;
        lanes[5][usize::from(f)] += 1;
        lanes[6][usize::from(g)] += 1;
        lanes[7][usize::from(h)] += 1;
        // The lanes hold at least as many zeros, not yet added.
        self.freq[0] = self.freq[0].wrapping_sub(drop as u32);
    }

    /// Move the literals counted so far from `lanes` to `freq`.
    fn count_lanes(&mut self) {
        let [a, b, c, d, e, f, g, h] = &self.lanes;
        for i in 0..256 {
            let count = a[i] + b[i] + c[i] + d[i] + e[i] + f[i] + g[i] + h[i];
            self.freq[i] = self.freq[i].wrapping_add(count);
        }
        self.lanes = [[0; 256]; 8];
    }

    /// Write the low `8 - drop` bytes of `word` as literals. The `drop` bytes left out must be
    /// zero.
    ///
    /// In two halves: four codes of at most `RUN_LITERAL_BITS` are at most 48 bits, and the
    /// buffer holds at most 7 between stores.
    #[allow(clippy::inline_always)] // Measured: the run coder's inner loop needs it.
    #[inline(always)]
    fn write_word(&mut self, word: u64, drop: usize, out: &mut Vec<u8>) {
        let codes = &self.litlen;
        let [a, b, c, d, e, f, g, h] = word.to_le_bytes();
        let (a, b) = (codes[usize::from(a)], codes[usize::from(b)]);
        let (c, d) = (codes[usize::from(c)], codes[usize::from(d)]);
        let ab = u64::from(a & 0xffff) | u64::from(b & 0xffff) << (a >> 16);
        let cd = u64::from(c & 0xffff) | u64::from(d & 0xffff) << (c >> 16);
        let first = ab | cd << ((a >> 16) + (b >> 16));
        // The codes of the bytes left out end each half: cut them off.
        let zero = codes[0] >> 16;
        let first_bits =
            ((a >> 16) + (b >> 16) + (c >> 16) + (d >> 16)) - drop.saturating_sub(4) as u32 * zero;

        self.acc |= (first & ((1 << first_bits) - 1)) << self.count;
        self.count += first_bits;
        if drop >= 4 {
            self.flush(out);
            return;
        }
        self.store();
        let codes = &self.litlen;
        let (e, f) = (codes[usize::from(e)], codes[usize::from(f)]);
        let (g, h) = (codes[usize::from(g)], codes[usize::from(h)]);
        let ef = u64::from(e & 0xffff) | u64::from(f & 0xffff) << (e >> 16);
        let gh = u64::from(g & 0xffff) | u64::from(h & 0xffff) << (g >> 16);
        let second = ef | gh << ((e >> 16) + (f >> 16));
        let second_bits = ((e >> 16) + (f >> 16) + (g >> 16) + (h >> 16)) - drop as u32 * zero;
        self.acc |= (second & ((1 << second_bits) - 1)) << self.count;
        self.count += second_bits;
        self.flush(out);
    }

    /// Up to four zeros as literals.
    #[allow(clippy::inline_always)] // Measured: the run coder's inner loop needs it.
    #[inline(always)]
    fn zeros<const COUNT: bool, const EMIT: bool>(&mut self, zeros: usize, out: &mut Vec<u8>) {
        if COUNT {
            self.freq[0] = self.freq[0].wrapping_add(zeros as u32);
        }
        if EMIT {
            self.write_word(0, 8 - zeros, out);
        }
    }

    /// Emit the pending zeros: runs as matches one back after a literal zero, or literals.
    #[allow(clippy::inline_always)] // Measured: the run coder's inner loop needs it.
    #[inline(always)]
    fn end_run<const COUNT: bool, const EMIT: bool>(&mut self, out: &mut Vec<u8>) {
        if self.run < 1 + MIN_RUN {
            let zeros = std::mem::take(&mut self.run);
            self.zeros::<COUNT, EMIT>(zeros, out);
            return;
        }
        self.zeros::<COUNT, EMIT>(1, out);
        self.run -= 1;
        while self.run >= MIN_RUN {
            let length = self.run.min(MAX_MATCH);
            self.run -= length;
            let l = usize::from(LENGTH_SYMBOL[length - MIN_MATCH]);
            if COUNT {
                self.freq[257 + l] += 1;
            }
            if !EMIT {
                continue;
            }
            let code = self.litlen[257 + l];
            let n = code >> 16;
            let extra = (length - usize::from(crate::tables::LENGTH_BASE[l])) as u32;
            self.put_bits(
                u64::from(code & 0xffff | extra << n),
                n + u32::from(LENGTH_EXTRA[l]),
            );
            self.put(self.distance_one);
            self.flush(out);
        }
        let rest = std::mem::take(&mut self.run);
        self.zeros::<COUNT, EMIT>(rest, out);
    }

    fn write(&mut self, data: &[u8], out: &mut Vec<u8>) {
        if let Some(held) = &mut self.held {
            if data.len() <= RUN_BLOCK - held.len() {
                held.extend_from_slice(data);
                return;
            }
            // More than was announced: code it as it comes after all.
            let held = self.held.take().unwrap_or_default();
            self.start(out);
            self.write_blocks(&held, out);
        }
        self.write_blocks(data, out);
        self.spill(out);
    }

    /// Code `data` as it comes, each block with the code of the one before it.
    fn write_blocks(&mut self, mut data: &[u8], out: &mut Vec<u8>) {
        loop {
            // Whole words fill a block; one more word starts the next.
            let room = RUN_BLOCK
                .saturating_sub(self.block_bytes)
                .next_multiple_of(8);
            if data.len() < room + 8 {
                self.encode::<true, true>(data, out);
                self.block_bytes += data.len();
                return;
            }
            let (block, rest) = data.split_at(room);
            self.encode::<true, true>(block, out);
            self.next_block(out);
            data = rest;
        }
    }

    /// Take `data` apart into literals and runs, which are counted (for a code), written in
    /// the current code, or both.
    fn encode<const COUNT: bool, const EMIT: bool>(&mut self, data: &[u8], out: &mut Vec<u8>) {
        let (words, rest) = data.as_chunks::<8>();
        if let Some((first, later)) = words.split_first() {
            let mut word = u64::from_le_bytes(*first);
            for next in later {
                let next = u64::from_le_bytes(*next);
                self.word::<COUNT, EMIT>(word, next, out);
                word = next;
            }
            // What follows is not known here: zeros at the end stay pending.
            self.word::<COUNT, EMIT>(word, 0, out);
        }
        for &byte in rest {
            if byte == 0 {
                self.run += 1;
            } else {
                self.end_run::<COUNT, EMIT>(out);
                self.literals::<COUNT, EMIT>(u64::from(byte), 7, out);
            }
        }
    }

    /// Take one word apart, knowing the `next`.
    #[allow(clippy::inline_always)] // Measured: the run coder's inner loop needs it.
    #[inline(always)]
    fn word<const COUNT: bool, const EMIT: bool>(
        &mut self,
        word: u64,
        next: u64,
        out: &mut Vec<u8>,
    ) {
        if word == 0 {
            self.run += 8;
            return;
        }
        // Zero bytes before the first nonzero one continue the run. Those after the last
        // nonzero one start the next, unless the next word shows them too few for one.
        let leading = (word.trailing_zeros() / 8) as usize;
        let trailing = (word.leading_zeros() / 8) as usize;
        let run_ahead = trailing + (next.trailing_zeros() / 8) as usize > MIN_RUN;
        let pending = trailing * usize::from(run_ahead);
        if self.run + leading > MIN_RUN {
            self.run += leading;
            self.end_run::<COUNT, EMIT>(out);
            self.literals::<COUNT, EMIT>(word >> (8 * leading), leading + pending, out);
        } else {
            // Too few zeros for a run: they are literals ahead of the rest.
            if self.run > 0 {
                self.zeros::<COUNT, EMIT>(self.run, out);
            }
            self.literals::<COUNT, EMIT>(word, pending, out);
        }
        self.run = pending;
    }

    /// The low `8 - drop` bytes of `word` as literals, the rest being zero.
    #[allow(clippy::inline_always)] // Measured: the run coder's inner loop needs it.
    #[inline(always)]
    fn literals<const COUNT: bool, const EMIT: bool>(
        &mut self,
        word: u64,
        drop: usize,
        out: &mut Vec<u8>,
    ) {
        if COUNT {
            self.count_word(word, drop);
        }
        if EMIT {
            self.write_word(word, drop, out);
        }
    }

    fn finish(&mut self, out: &mut Vec<u8>) {
        if let Some(held) = self.held.take() {
            self.write_held(&held, out);
        } else {
            self.end_run::<true, true>(out);
            self.put(self.litlen[END_OF_BLOCK]);
            self.flush(out);
            // An empty final block: fixed code, end of block.
            self.put_bits(1 | 1 << 1, 3);
            self.put_bits(0, 7);
            self.flush(out);
        }
        self.spill(out);
        if self.count > 0 {
            out.push(self.acc as u8);
            self.acc = 0;
            self.count = 0;
        }
    }
}

/// Stored blocks only: input passes through in blocks of up to 65535 bytes.
#[derive(Debug, Clone, Default)]
struct StoreCoder {
    buffer: Vec<u8>,
}

impl StoreCoder {
    const BLOCK: usize = 0xffff;

    /// A full block is written once more input shows it is not the last.
    fn write(&mut self, mut data: &[u8], out: &mut Vec<u8>) {
        while !data.is_empty() {
            if self.buffer.len() == Self::BLOCK {
                stored_block(&mut BitWriter::default(), &self.buffer, 0, out);
                self.buffer.clear();
            }
            let n = data.len().min(Self::BLOCK - self.buffer.len());
            self.buffer.extend_from_slice(&data[..n]);
            data = &data[n..];
        }
    }

    fn finish(&mut self, out: &mut Vec<u8>) {
        stored_block(&mut BitWriter::default(), &self.buffer, 1, out);
        self.buffer.clear();
    }
}

/// The size of `len` bytes in stored blocks, framing included.
#[must_use]
pub fn stored_size(format: Format, len: usize) -> usize {
    let framing = match format {
        Format::Raw => 0,
        Format::Zlib | Format::ZlibOrRaw => 6,
        Format::Gzip => 18,
    };
    framing + len + 5 * len.div_ceil(StoreCoder::BLOCK).max(1)
}

/// Greedy matching with a single probe per position, inlined for speed: the first match
/// found is taken, and the positions it covers are not hashed.
/// Greedy matching with a single probe per position: the first match found is taken, and
/// the positions it covers are not hashed. A small table of the latest position per hash
/// stays in the fastest cache.
fn greedy(w: &[u8], mut pos: usize, end: usize, head: &mut [u32], block: &mut Block) -> usize {
    while pos < end && block.has_room() {
        if pos + 4 > w.len() {
            block.literal(w[pos]);
            pos += 1;
            continue;
        }
        let word = read_u32(w, pos);
        let h =
            ((word & 0x00ff_ffff).wrapping_mul(0x9e37_79b1) >> (32 - GREEDY_HASH_BITS)) as usize;
        let candidate = head[h];
        head[h] = pos as u32 + 1;
        if candidate != NO_POSITION {
            let c = candidate as usize - 1;
            if c < pos && pos - c <= MAX_DISTANCE && (read_u32(w, c) ^ word).trailing_zeros() >= 24
            {
                let max = MAX_MATCH.min(w.len() - pos);
                let length =
                    MIN_MATCH + common_prefix(w, c + MIN_MATCH, pos + MIN_MATCH, max - MIN_MATCH);
                block.matched(length, pos - c);
                pos += length;
                continue;
            }
        }
        block.literal(w[pos]);
        pos += 1;
    }
    pos
}

fn lazy(
    w: &[u8],
    mut pos: usize,
    end: usize,
    chains: &mut Chains,
    block: &mut Block,
    pending: &mut Pending,
    search: Search,
) -> usize {
    while pos < end && block.has_room() {
        let current = if pos + MIN_MATCH <= w.len() {
            let head = chains.insert(w, pos);
            let previous = pending.matched.map_or(MIN_MATCH - 1, |(length, _)| length);
            if previous < search.lazy {
                chains
                    .longest(w, pos, head, previous, search)
                    // A three-byte match far back costs more than its literals.
                    .filter(|&(length, distance)| length > MIN_MATCH || distance < 8192)
            } else {
                None
            }
        } else {
            None
        };
        match (pending.matched.take(), current) {
            (Some((length, distance)), better) if better.is_none_or(|(l, _)| l <= length) => {
                // The match at pos - 1 stands; hash the positions it covers.
                block.matched(length, distance);
                for p in pos + 1..(pos - 1 + length).min(w.len() + 1 - MIN_MATCH) {
                    chains.insert(w, p);
                }
                pending.literal = false;
                pos = pos - 1 + length;
            }
            (_, found) => {
                if std::mem::replace(&mut pending.literal, true) {
                    block.literal(w[pos - 1]);
                }
                pending.matched = found;
                pos += 1;
            }
        }
    }
    pos
}

fn stored_block(bits: &mut BitWriter, bytes: &[u8], final_bit: u32, out: &mut Vec<u8>) {
    bits.put(final_bit, 3, out);
    bits.flush(out);
    let len = bytes.len() as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// A block's codes, merged with their lengths: code in the low 16 bits, length above.
struct Codes {
    litlen: [u32; 288],
    dist: [u32; 32],
}

impl Codes {
    fn new(litlen_lengths: &[u8], dist_lengths: &[u8]) -> Self {
        let mut litlen_codes = [0_u16; 288];
        let mut dist_codes = [0_u16; 32];
        canonical_codes(litlen_lengths, &mut litlen_codes[..litlen_lengths.len()]);
        canonical_codes(dist_lengths, &mut dist_codes[..dist_lengths.len()]);
        let merge = |code: u16, length: u8| u32::from(code) | u32::from(length) << 16;
        let mut codes = Self {
            litlen: [0; 288],
            dist: [0; 32],
        };
        for (i, &length) in litlen_lengths.iter().enumerate() {
            codes.litlen[i] = merge(litlen_codes[i], length);
        }
        for (i, &length) in dist_lengths.iter().enumerate() {
            codes.dist[i] = merge(dist_codes[i], length);
        }
        codes
    }
}

fn emit(tokens: &[u32], codes: &Codes, bits: &mut BitWriter, out: &mut Vec<u8>) {
    // At most 48 bits per token: write whole words into room made up front, advancing by
    // the whole bytes each token completes.
    let start = out.len();
    out.resize(start + tokens.len() * 6 + 16, 0);
    let buf = &mut out[start..];
    let (mut acc, mut count, mut at) = (bits.bits, bits.count, 0);
    for &token in tokens {
        if token & MATCH_FLAG == 0 {
            let c = codes.litlen[token as usize];
            acc |= u64::from(c & 0xffff) << count;
            count += c >> 16;
        } else {
            let length = (token & 0x1ff) as usize + MIN_MATCH;
            let distance = ((token >> 9) & 0x7fff) as usize + 1;
            let l = usize::from(LENGTH_SYMBOL[length - MIN_MATCH]);
            let c = codes.litlen[257 + l];
            let n = c >> 16;
            let extra = (length - usize::from(LENGTH_BASE[l])) as u64;
            acc |= (u64::from(c & 0xffff) | extra << n) << count;
            count += n + u32::from(LENGTH_EXTRA[l]);
            let d = dist_symbol(distance);
            let c = codes.dist[d];
            let n = c >> 16;
            let extra = (distance - usize::from(DIST_BASE[d])) as u64;
            acc |= (u64::from(c & 0xffff) | extra << n) << count;
            count += n + u32::from(DIST_EXTRA[d]);
        }
        buf[at..at + 8].copy_from_slice(&acc.to_le_bytes());
        let whole = count / 8;
        at += whole as usize;
        acc = acc.checked_shr(whole * 8).unwrap_or(0);
        count -= whole * 8;
    }
    out.truncate(start + at);
    *bits = BitWriter { bits: acc, count };
    let c = codes.litlen[END_OF_BLOCK];
    bits.put(c & 0xffff, c >> 16, out);
}

/// Huffman code lengths no longer than `limit` for `freqs` (at most `LITLEN_SYMBOLS`). At least two symbols get codes
/// (zlib's rule: some decoders reject a one-code alphabet), so unused ones may be included.
fn huffman_lengths(freqs: &[u32], limit: u8, lengths: &mut [u8]) {
    lengths.fill(0);
    let mut leaves = [(0_u32, 0_u16); LITLEN_SYMBOLS];
    let mut n = 0;
    for (symbol, &freq) in freqs.iter().enumerate() {
        if freq > 0 {
            leaves[n] = (freq, symbol as u16);
            n += 1;
        }
    }
    let unused = freqs.iter().enumerate().filter(|&(_, &f)| f == 0);
    for (filler, _) in unused.take(2_usize.saturating_sub(n)) {
        leaves[n] = (0, filler as u16);
        n += 1;
    }
    let leaves = &mut leaves[..n];
    leaves.sort_unstable();
    // Two-queue Huffman construction: leaves in frequency order, merged nodes in creation
    // order (which is also frequency order). Nodes 0..n are leaves.
    let mut weight = [0_u64; 2 * LITLEN_SYMBOLS - 1];
    for (weight, &(freq, _)) in weight.iter_mut().zip(leaves.iter()) {
        *weight = u64::from(freq);
    }
    let mut parent = [0_u16; 2 * LITLEN_SYMBOLS - 1];
    let (mut next_leaf, mut next_node) = (0, n);
    for node in n..2 * n - 1 {
        let mut pick = || {
            if next_leaf < n && (next_node >= node || weight[next_leaf] <= weight[next_node]) {
                next_leaf += 1;
                next_leaf - 1
            } else {
                next_node += 1;
                next_node - 1
            }
        };
        let (a, b) = (pick(), pick());
        weight[node] = weight[a] + weight[b];
        parent[a] = node as u16;
        parent[b] = node as u16;
    }
    // Depths, root first, clamped to the limit; then repair the Kraft sum.
    let mut depth = [0_u32; 2 * LITLEN_SYMBOLS - 1];
    let mut count = [0_u32; 16];
    for node in (0..2 * n - 2).rev() {
        depth[node] = depth[usize::from(parent[node])] + 1;
    }
    for &d in &depth[..n] {
        count[d.min(u32::from(limit)) as usize] += 1;
    }
    let limit = usize::from(limit);
    let mut total: u32 = (1..=limit).map(|i| count[i] << (limit - i)).sum();
    while total > 1 << limit {
        count[limit] -= 1;
        if let Some(i) = (1..limit).rev().find(|&i| count[i] != 0) {
            count[i] -= 1;
            count[i + 1] += 2;
        }
        total -= 1;
    }
    // Shortest codes to the most frequent symbols.
    let mut lengths_by_rank =
        (1..=limit).flat_map(|bits| std::iter::repeat_n(bits as u8, count[bits] as usize));
    for &(_, symbol) in leaves.iter().rev() {
        lengths[usize::from(symbol)] = lengths_by_rank.next().unwrap_or(limit as u8);
    }
}

/// A dynamic block's code length header (RFC 1951 3.2.7).
struct DynamicHeader {
    litlen_count: usize,
    dist_count: usize,
    code_length_count: usize,
    /// Run-length coded code lengths: (symbol, extra bits value), `item_count` of them.
    items: [(u8, u8); LITLEN_SYMBOLS + DIST_SYMBOLS],
    item_count: usize,
    lengths: [u8; CODE_LENGTH_SYMBOLS],
    codes: [u16; CODE_LENGTH_SYMBOLS],
}

impl DynamicHeader {
    fn new(litlen: &[u8], dist: &[u8]) -> Self {
        let litlen_count = 257.max(litlen.iter().rposition(|&l| l > 0).map_or(0, |i| i + 1));
        let dist_count = 1.max(dist.iter().rposition(|&l| l > 0).map_or(0, |i| i + 1));
        let mut all = [0_u8; LITLEN_SYMBOLS + DIST_SYMBOLS];
        all[..litlen_count].copy_from_slice(&litlen[..litlen_count]);
        all[litlen_count..litlen_count + dist_count].copy_from_slice(&dist[..dist_count]);
        let all = &all[..litlen_count + dist_count];
        // No more items than lengths: an item covers at least one.
        let mut items = [(0_u8, 0_u8); LITLEN_SYMBOLS + DIST_SYMBOLS];
        let mut item_count = 0;
        let mut push = |item| {
            items[item_count] = item;
            item_count += 1;
        };
        let mut i = 0;
        while i < all.len() {
            let value = all[i];
            let run = all[i..].iter().take_while(|&&l| l == value).count();
            if value == 0 && run >= 3 {
                let n = run.min(138);
                push(if n >= 11 {
                    (18, (n - 11) as u8)
                } else {
                    (17, (n - 3) as u8)
                });
                i += n;
            } else if value != 0 && run >= 4 {
                push((value, 0));
                i += 1;
                let mut repeats = run - 1;
                while repeats >= 3 {
                    let n = repeats.min(6);
                    push((16, (n - 3) as u8));
                    i += n;
                    repeats -= n;
                }
            } else {
                push((value, 0));
                i += 1;
            }
        }
        let mut freq = [0_u32; CODE_LENGTH_SYMBOLS];
        for &(symbol, _) in &items[..item_count] {
            freq[usize::from(symbol)] += 1;
        }
        let mut lengths = [0_u8; CODE_LENGTH_SYMBOLS];
        huffman_lengths(&freq, MAX_CODE_LENGTH_BITS, &mut lengths);
        let mut codes = [0_u16; CODE_LENGTH_SYMBOLS];
        canonical_codes(&lengths, &mut codes);
        let code_length_count = 4.max(
            CODE_LENGTH_ORDER
                .iter()
                .rposition(|&s| lengths[s] > 0)
                .map_or(0, |i| i + 1),
        );
        Self {
            litlen_count,
            dist_count,
            code_length_count,
            items,
            item_count,
            lengths,
            codes,
        }
    }

    const EXTRA_BITS: [u32; 3] = [2, 3, 7];

    fn item_extra(symbol: u8) -> u32 {
        if symbol >= 16 {
            Self::EXTRA_BITS[usize::from(symbol - 16)]
        } else {
            0
        }
    }

    fn items(&self) -> &[(u8, u8)] {
        &self.items[..self.item_count]
    }

    fn bits(&self) -> u64 {
        let items: u64 = self
            .items()
            .iter()
            .map(|&(s, _)| u64::from(self.lengths[usize::from(s)]) + u64::from(Self::item_extra(s)))
            .sum();
        5 + 5 + 4 + 3 * self.code_length_count as u64 + items
    }

    fn write(&self, bits: &mut BitWriter, out: &mut Vec<u8>) {
        bits.put((self.litlen_count - 257) as u32, 5, out);
        bits.put((self.dist_count - 1) as u32, 5, out);
        bits.put((self.code_length_count - 4) as u32, 4, out);
        for &symbol in &CODE_LENGTH_ORDER[..self.code_length_count] {
            bits.put(u32::from(self.lengths[symbol]), 3, out);
        }
        for &(symbol, extra) in self.items() {
            let s = usize::from(symbol);
            bits.put(u32::from(self.codes[s]), u32::from(self.lengths[s]), out);
            bits.put(u32::from(extra), Self::item_extra(symbol), out);
        }
    }
}

/// Compress `data` in one call.
#[must_use]
pub fn compress(format: Format, level: Level, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    let mut deflater = Deflater::with_expected_size(format, level, data.len());
    deflater.write(data, &mut out);
    deflater.finish(&mut out);
    if level != Level::Store && out.len() > stored_size(format, data.len()) {
        // Run-length coding grows incompressible data; never more than storing it.
        return compress(format, Level::Store, data);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_length_code_is_the_huffman_code_of_its_model() {
        let mut lengths = [0; LITLEN_SYMBOLS];
        huffman_lengths(&run_length_model(), MAX_CODE_BITS, &mut lengths);
        assert_eq!(lengths, RUN_LENGTH_CODE);
    }

    #[test]
    fn compile_time_codes_match_the_canonical_codes() {
        let codes = Codes::new(&RUN_LENGTH_CODE, &[1, 1]);
        assert_eq!(codes.litlen[..LITLEN_SYMBOLS], RUN_LENGTH_CODES);
        assert_eq!(codes.dist[0], DISTANCE_ONE);
        let header = DynamicHeader::new(&RUN_LENGTH_CODE, &[1, 1]);
        assert_eq!(header.bits(), RUN_LENGTH_HEADER_BITS);
    }

    /// Filtered rows of a 64x64 picture: a gradient along each row, one flat channel each of
    /// the others, opaque.
    fn small_picture() -> Vec<u8> {
        (0..64_u32)
            .flat_map(|_| {
                std::iter::once(1_u8).chain((0..64_u32).flat_map(|x| {
                    if x == 0 {
                        [0, 64, 128, 255]
                    } else {
                        [1, 0, 0, 0]
                    }
                }))
            })
            .collect()
    }

    fn in_pieces(announced: usize, piece: usize, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut deflater = Deflater::with_expected_size(Format::Zlib, Level::RunLength, announced);
        for piece in data.chunks(piece) {
            deflater.write(piece, &mut out);
        }
        deflater.finish(&mut out);
        out
    }

    /// Bytes from a fixed generator, `zeros` in 256 of them zero.
    fn mixed(len: usize, zeros: u32) -> Vec<u8> {
        let mut state = 0x9e37_79b9_u32;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                if state >> 24 < zeros {
                    0
                } else {
                    (state >> 8) as u8 & 0x1f
                }
            })
            .collect()
    }

    #[test]
    fn small_input_is_coded_with_its_own_symbols_code() {
        // Three residuals and runs: the built-in code, made for photographs, takes 3 bits for
        // the commonest and a dozen for the rest.
        let picture = small_picture();
        let mut fitted = Vec::new();
        let mut deflater =
            Deflater::with_expected_size(Format::Raw, Level::RunLength, picture.len());
        deflater.write(&picture, &mut fitted);
        deflater.finish(&mut fitted);
        let mut streamed = Vec::new();
        let mut deflater = Deflater::new(Format::Raw, Level::RunLength);
        deflater.write(&picture, &mut streamed);
        deflater.finish(&mut streamed);
        assert!(
            fitted.len() * 3 < streamed.len() * 2,
            "{} bytes fitted, {} with the built-in code",
            fitted.len(),
            streamed.len()
        );
        for coded in [fitted, streamed] {
            assert_eq!(crate::inflate(&coded, 1 << 20).unwrap(), picture);
        }
    }

    #[test]
    fn small_input_never_grows_past_the_built_in_or_fixed_code() {
        for len in [0, 1, 7, 8, 9, 40, 300, 5000] {
            for zeros in [0, 128, 250, 256] {
                let data = mixed(len, zeros);
                let small = in_pieces(len, usize::MAX, &data);
                let streamed = in_pieces(usize::MAX, usize::MAX, &data);
                assert!(small.len() <= streamed.len(), "{len} bytes, {zeros} zeros");
                // The fixed code takes at most nine bits a byte.
                assert!(small.len() <= 2 + 4 + (10 + 9 * len).div_ceil(8));
                assert_eq!(crate::zlib_decompress(&small, 1 << 20).unwrap(), data);
            }
        }
    }

    #[test]
    fn small_output_does_not_depend_on_how_the_input_is_split() {
        let data = mixed(20_000, 200);
        let whole = in_pieces(data.len(), usize::MAX, &data);
        for piece in [1, 5, 8, 257, 4096] {
            assert_eq!(in_pieces(data.len(), piece, &data), whole);
        }
    }

    #[test]
    fn input_past_what_was_announced_or_held_round_trips() {
        for len in [
            RUN_BLOCK - 1,
            RUN_BLOCK,
            RUN_BLOCK + 1,
            RUN_BLOCK + 9,
            2 * RUN_BLOCK + 17,
        ] {
            let data = mixed(len, 220);
            for announced in [0, 100, RUN_BLOCK, usize::MAX] {
                for piece in [1021, 100_000, usize::MAX] {
                    let coded = in_pieces(announced, piece, &data);
                    assert!(
                        crate::zlib_decompress(&coded, 1 << 24).unwrap() == data,
                        "{len} bytes announced as {announced} in pieces of {piece}"
                    );
                }
            }
        }
    }
}
