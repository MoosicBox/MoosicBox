//! A streaming DEFLATE decoder (RFC 1951).
//!
//! Input arrives in pieces through [`Inflater::push`]. Decoding resumes at the last whole
//! symbol: a block header or a symbol that is cut off by the end of the input is decoded
//! again once more input arrives, so no partial state beyond a bit position is kept.

use crate::Error;

const WINDOW: usize = 32 * 1024;
const MAX_BITS: usize = 15;
const FAST_BITS: u32 = 10;

/// Base lengths for length codes 257-285 (RFC 1951 section 3.2.5).
const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
/// The order code length code lengths are sent in (section 3.2.7).
const CLEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// A canonical Huffman code: a lookup table for codes of up to `FAST_BITS` bits and the
/// per-length counts and sorted symbols for longer ones (as in zlib's `puff`).
#[derive(Debug, Clone)]
struct Huffman {
    /// Indexed by the next `FAST_BITS` input bits: `symbol << 4 | length`, or 0.
    fast: Vec<u16>,
    count: [u16; MAX_BITS + 1],
    symbols: Vec<u16>,
}

impl Huffman {
    /// Build from code lengths. Incomplete codes are allowed only when they have a single
    /// code (as RFC 1951 permits for distance codes); oversubscribed codes are errors.
    #[allow(clippy::cast_possible_truncation)]
    fn new(lengths: &[u8]) -> Result<Self, Error> {
        let mut count = [0u16; MAX_BITS + 1];
        for &len in lengths {
            count[usize::from(len)] += 1;
        }
        count[0] = 0;
        let mut left: i32 = 1;
        for &c in &count[1..] {
            left <<= 1;
            left -= i32::from(c);
            if left < 0 {
                return Err(Error::InvalidHuffmanCode);
            }
        }
        let used: u16 = count[1..].iter().sum();
        if left > 0 && used > 1 {
            return Err(Error::InvalidHuffmanCode);
        }
        let mut offsets = [0u16; MAX_BITS + 2];
        for len in 1..=MAX_BITS {
            offsets[len + 1] = offsets[len] + count[len];
        }
        let mut symbols = vec![0u16; usize::from(used)];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len != 0 {
                let slot = &mut offsets[usize::from(len)];
                #[allow(clippy::cast_possible_truncation)]
                {
                    symbols[usize::from(*slot)] = symbol as u16;
                }
                *slot += 1;
            }
        }
        // The fast table: walk codes in canonical order, reversing each for LSB-first
        // lookup.
        let mut fast = vec![0u16; 1 << FAST_BITS];
        let mut code: u32 = 0;
        let mut index = 0usize;
        for len in 1..=MAX_BITS as u32 {
            for _ in 0..count[len as usize] {
                if len <= FAST_BITS {
                    let reversed = reverse(code, len);
                    let mut fill = reversed as usize;
                    while fill < fast.len() {
                        fast[fill] = (symbols[index] << 4) | len as u16;
                        fill += 1 << len;
                    }
                }
                code += 1;
                index += 1;
            }
            code <<= 1;
        }
        Ok(Self {
            fast,
            count,
            symbols,
        })
    }
}

const fn reverse(mut code: u32, len: u32) -> u32 {
    let mut out = 0;
    let mut i = 0;
    while i < len {
        out = (out << 1) | (code & 1);
        code >>= 1;
        i += 1;
    }
    out
}

/// Reads bits LSB-first from a slice, failing with `None` when it runs out.
struct Bits<'a> {
    data: &'a [u8],
    /// Position in bits.
    pos: usize,
}

impl Bits<'_> {
    fn need(&self, n: u32) -> Option<()> {
        (self.pos + n as usize <= self.data.len() * 8).then_some(())
    }

    fn peek(&self, n: u32) -> u32 {
        // Up to 32 bits, padding with zeros past the end.
        let byte = self.pos / 8;
        let mut word: u64 = 0;
        for i in 0..5 {
            word |= u64::from(*self.data.get(byte + i).unwrap_or(&0)) << (8 * i);
        }
        #[allow(clippy::cast_possible_truncation)]
        let value = (word >> (self.pos % 8)) as u32;
        if n >= 32 {
            value
        } else {
            value & ((1 << n) - 1)
        }
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        self.need(n)?;
        let value = self.peek(n);
        self.pos += n as usize;
        Some(value)
    }

    const fn available(&self) -> usize {
        self.data.len() * 8 - self.pos
    }

    /// Decode one symbol. `Ok(None)` means more input is needed.
    fn decode(&mut self, code: &Huffman) -> Result<Option<u16>, Error> {
        let entry = code.fast[self.peek(FAST_BITS) as usize];
        if entry != 0 {
            let len = usize::from(entry & 0xF);
            if len > self.available() {
                return Ok(None);
            }
            self.pos += len;
            return Ok(Some(entry >> 4));
        }
        // Slow path: canonical decoding bit by bit (codes longer than FAST_BITS, or an
        // incomplete code's unused space).
        let mut code_value: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..=MAX_BITS {
            if len > self.available() {
                return Ok(None);
            }
            code_value |=
                i32::from(self.data[(self.pos + len - 1) / 8] >> ((self.pos + len - 1) % 8) & 1);
            let count = i32::from(code.count[len]);
            if code_value - count < first {
                self.pos += len;
                #[allow(clippy::cast_sign_loss)]
                return Ok(Some(code.symbols[(index + code_value - first) as usize]));
            }
            index += count;
            first += count;
            first <<= 1;
            code_value <<= 1;
        }
        Err(Error::InvalidHuffmanCode)
    }
}

#[derive(Debug, Clone)]
enum State {
    /// Before a block header.
    Header,
    /// Inside a stored block with this many bytes left.
    Stored(u16),
    /// Inside a Huffman block.
    Huffman { literal: Huffman, distance: Huffman },
    /// After the final block.
    Done,
}

/// A streaming raw DEFLATE decoder with an output limit.
#[derive(Debug, Clone)]
pub struct Inflater {
    state: State,
    last_block: bool,
    /// Unconsumed input.
    input: Vec<u8>,
    /// Bit position within `input` (always < 8 after compaction).
    bit: usize,
    /// The last `WINDOW` bytes of output, for back-references.
    window: Vec<u8>,
    produced: u64,
    max_output: u64,
}

impl Inflater {
    /// A decoder that fails once its output passes `max_output` bytes.
    #[must_use]
    pub fn new(max_output: u64) -> Self {
        Self {
            state: State::Header,
            last_block: false,
            input: Vec::new(),
            bit: 0,
            window: Vec::with_capacity(WINDOW * 2),
            produced: 0,
            max_output,
        }
    }

    /// Whether the final block has been decoded.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        matches!(self.state, State::Done)
    }

    /// Total bytes produced so far.
    #[must_use]
    pub const fn total_out(&self) -> u64 {
        self.produced
    }

    /// Input bytes after the end of the stream (whole bytes past the final block, which
    /// ends at a byte boundary for the purpose of what follows it).
    #[must_use]
    pub fn trailing(&self) -> &[u8] {
        if self.is_done() {
            &self.input[self.bit.div_ceil(8)..]
        } else {
            &[]
        }
    }

    /// Take the bytes after the end of the stream, leaving none.
    pub fn take_trailing(&mut self) -> Vec<u8> {
        if !self.is_done() {
            return Vec::new();
        }
        let start = self.bit.div_ceil(8);
        let rest = self.input.split_off(start.min(self.input.len()));
        self.input.clear();
        self.bit = 0;
        rest
    }

    /// Fail if the stream has not ended (the input was truncated).
    ///
    /// # Errors
    ///
    /// * [`Error::Truncated`] if the final block has not been decoded
    pub const fn finish(&self) -> Result<(), Error> {
        if self.is_done() {
            Ok(())
        } else {
            Err(Error::Truncated)
        }
    }

    fn emit(&mut self, bytes: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.produced += bytes.len() as u64;
        if self.produced > self.max_output {
            return Err(Error::OutputLimit);
        }
        out.extend_from_slice(bytes);
        self.window.extend_from_slice(bytes);
        if self.window.len() >= WINDOW * 2 {
            self.window.drain(..self.window.len() - WINDOW);
        }
        Ok(())
    }

    fn copy(&mut self, distance: usize, length: usize, out: &mut Vec<u8>) -> Result<(), Error> {
        if distance > self.window.len() {
            return Err(Error::InvalidDistance);
        }
        self.produced += length as u64;
        if self.produced > self.max_output {
            return Err(Error::OutputLimit);
        }
        let start = self.window.len() - distance;
        if distance >= length {
            out.extend_from_slice(&self.window[start..start + length]);
            self.window.extend_from_within(start..start + length);
        } else {
            // Overlapping copy: byte by byte (runs repeat the last `distance` bytes).
            for i in 0..length {
                let byte = self.window[start + i];
                self.window.push(byte);
                out.push(byte);
            }
        }
        if self.window.len() >= WINDOW * 2 {
            self.window.drain(..self.window.len() - WINDOW);
        }
        Ok(())
    }

    /// Decode as much of `input` (appended to any held back) as possible, appending the
    /// output to `out`. Input past the end of the stream is kept (see
    /// [`Inflater::trailing`]).
    ///
    /// # Errors
    ///
    /// * [`Error::OutputLimit`] once the output passes the limit
    /// * [`Error::InvalidBlockType`], [`Error::InvalidStoredLength`],
    ///   [`Error::InvalidHuffmanCode`], [`Error::InvalidCodeLengths`],
    ///   [`Error::InvalidSymbol`] or [`Error::InvalidDistance`] for corrupt data
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.input.extend_from_slice(input);
        let result = self.run(out);
        // Drop consumed whole bytes.
        let consumed = self.bit / 8;
        if consumed > 0 && !self.is_done() {
            self.input.drain(..consumed);
            self.bit %= 8;
        }
        result
    }

    #[allow(clippy::too_many_lines)]
    fn run(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        loop {
            match &self.state {
                State::Done => return Ok(()),
                State::Header => {
                    let input = std::mem::take(&mut self.input);
                    let mut bits = Bits {
                        data: &input,
                        pos: self.bit,
                    };
                    let header = read_header(&mut bits);
                    let pos = bits.pos;
                    self.input = input;
                    let Some((last, state)) = header? else {
                        return Ok(());
                    };
                    self.bit = pos;
                    self.last_block = last;
                    self.state = state;
                }
                State::Stored(left) => {
                    let left = usize::from(*left);
                    if left == 0 {
                        self.end_block();
                        continue;
                    }
                    let start = self.bit / 8;
                    let take = left.min(self.input.len() - start);
                    if take == 0 {
                        return Ok(());
                    }
                    let chunk = self.input[start..start + take].to_vec();
                    self.emit(&chunk, out)?;
                    self.bit += take * 8;
                    let left = left - take;
                    if left == 0 {
                        self.end_block();
                    } else {
                        #[allow(clippy::cast_possible_truncation)]
                        {
                            self.state = State::Stored(left as u16);
                        }
                        return Ok(());
                    }
                }
                State::Huffman { .. } => {
                    let State::Huffman { literal, distance } =
                        std::mem::replace(&mut self.state, State::Header)
                    else {
                        unreachable!()
                    };
                    let input = std::mem::take(&mut self.input);
                    let result = self.huffman_block(&input, &literal, &distance, out);
                    self.input = input;
                    match result {
                        Ok(true) => self.end_block(),
                        Ok(false) => {
                            self.state = State::Huffman { literal, distance };
                            return Ok(());
                        }
                        Err(error) => {
                            self.state = State::Huffman { literal, distance };
                            return Err(error);
                        }
                    }
                }
            }
        }
    }

    fn end_block(&mut self) {
        self.state = if self.last_block {
            State::Done
        } else {
            State::Header
        };
    }

    /// Decode symbols until the end of the block (`Ok(true)`) or of the input
    /// (`Ok(false)`).
    fn huffman_block(
        &mut self,
        input: &[u8],
        literal: &Huffman,
        distance: &Huffman,
        out: &mut Vec<u8>,
    ) -> Result<bool, Error> {
        let mut bits = Bits {
            data: input,
            pos: self.bit,
        };
        let mut literals = Vec::new();
        let result = loop {
            let Some(symbol) = bits.decode(literal)? else {
                break Ok(false);
            };
            if symbol < 256 {
                #[allow(clippy::cast_possible_truncation)]
                literals.push(symbol as u8);
                if literals.len() >= 4096 {
                    self.emit(&literals, out)?;
                    literals.clear();
                }
                self.bit = bits.pos;
                continue;
            }
            if symbol == 256 {
                self.bit = bits.pos;
                break Ok(true);
            }
            let index = usize::from(symbol - 257);
            if index >= 29 {
                return Err(Error::InvalidSymbol);
            }
            let Some(extra) = bits.bits(u32::from(LENGTH_EXTRA[index])) else {
                break Ok(false);
            };
            let length = usize::from(LENGTH_BASE[index]) + extra as usize;
            let Some(dist_symbol) = bits.decode(distance)? else {
                break Ok(false);
            };
            let dist_index = usize::from(dist_symbol);
            if dist_index >= 30 {
                return Err(Error::InvalidDistance);
            }
            let Some(extra) = bits.bits(u32::from(DIST_EXTRA[dist_index])) else {
                break Ok(false);
            };
            let dist = usize::from(DIST_BASE[dist_index]) + extra as usize;
            if !literals.is_empty() {
                self.emit(&literals, out)?;
                literals.clear();
            }
            self.copy(dist, length, out)?;
            self.bit = bits.pos;
        };
        if !literals.is_empty() {
            self.emit(&literals, out)?;
        }
        result
    }
}

/// Read a block header, including a dynamic block's code tables. `Ok(None)` means more
/// input is needed (nothing is consumed).
fn read_header(bits: &mut Bits<'_>) -> Result<Option<(bool, State)>, Error> {
    let start = bits.pos;
    let result = read_header_inner(bits);
    if !matches!(result, Ok(Some(_))) {
        bits.pos = start;
    }
    result
}

fn read_header_inner(bits: &mut Bits<'_>) -> Result<Option<(bool, State)>, Error> {
    let Some(last) = bits.bits(1) else {
        return Ok(None);
    };
    let Some(kind) = bits.bits(2) else {
        return Ok(None);
    };
    let state = match kind {
        0 => {
            // Stored: skip to a byte boundary, then LEN and NLEN.
            let skip = (8 - bits.pos % 8) % 8;
            #[allow(clippy::cast_possible_truncation)]
            if bits.bits(skip as u32).is_none() {
                return Ok(None);
            }
            let (Some(len), Some(nlen)) = (bits.bits(16), bits.bits(16)) else {
                return Ok(None);
            };
            if len != !nlen & 0xFFFF {
                return Err(Error::InvalidStoredLength);
            }
            #[allow(clippy::cast_possible_truncation)]
            let len = len as u16;
            State::Stored(len)
        }
        1 => {
            let (literal, distance) = fixed_codes();
            State::Huffman { literal, distance }
        }
        2 => {
            let Some((literal, distance)) = dynamic_codes(bits)? else {
                return Ok(None);
            };
            State::Huffman { literal, distance }
        }
        _ => return Err(Error::InvalidBlockType),
    };
    Ok(Some((last == 1, state)))
}

fn fixed_codes() -> (Huffman, Huffman) {
    let mut lengths = [0u8; 288];
    lengths[..144].fill(8);
    lengths[144..256].fill(9);
    lengths[256..280].fill(7);
    lengths[280..].fill(8);
    // The fixed codes are always valid.
    let literal = Huffman::new(&lengths).unwrap_or_else(|_| unreachable!());
    let distance = Huffman::new(&[5u8; 32]).unwrap_or_else(|_| unreachable!());
    (literal, distance)
}

fn dynamic_codes(bits: &mut Bits<'_>) -> Result<Option<(Huffman, Huffman)>, Error> {
    let (Some(hlit), Some(hdist), Some(hclen)) = (bits.bits(5), bits.bits(5), bits.bits(4)) else {
        return Ok(None);
    };
    let hlit = hlit as usize + 257;
    let hdist = hdist as usize + 1;
    let hclen = hclen as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(Error::InvalidCodeLengths);
    }
    let mut clen_lengths = [0u8; 19];
    for &index in &CLEN_ORDER[..hclen] {
        let Some(len) = bits.bits(3) else {
            return Ok(None);
        };
        #[allow(clippy::cast_possible_truncation)]
        {
            clen_lengths[index] = len as u8;
        }
    }
    let clen = Huffman::new(&clen_lengths)?;
    let mut lengths = vec![0u8; hlit + hdist];
    let mut index = 0;
    while index < lengths.len() {
        let Some(symbol) = bits.decode(&clen)? else {
            return Ok(None);
        };
        let (value, repeat) = match symbol {
            0..=15 => {
                #[allow(clippy::cast_possible_truncation)]
                {
                    lengths[index] = symbol as u8;
                }
                index += 1;
                continue;
            }
            16 => {
                if index == 0 {
                    return Err(Error::InvalidCodeLengths);
                }
                let Some(extra) = bits.bits(2) else {
                    return Ok(None);
                };
                (lengths[index - 1], 3 + extra as usize)
            }
            17 => {
                let Some(extra) = bits.bits(3) else {
                    return Ok(None);
                };
                (0, 3 + extra as usize)
            }
            18 => {
                let Some(extra) = bits.bits(7) else {
                    return Ok(None);
                };
                (0, 11 + extra as usize)
            }
            _ => return Err(Error::InvalidCodeLengths),
        };
        if index + repeat > lengths.len() {
            return Err(Error::InvalidCodeLengths);
        }
        lengths[index..index + repeat].fill(value);
        index += repeat;
    }
    if lengths[256] == 0 {
        // No end-of-block code.
        return Err(Error::InvalidCodeLengths);
    }
    let literal = Huffman::new(&lengths[..hlit])?;
    let distance = Huffman::new(&lengths[hlit..])?;
    Ok(Some((literal, distance)))
}
