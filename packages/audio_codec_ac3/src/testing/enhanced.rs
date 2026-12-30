//! The same for E-AC-3 (clause E.1.2).

use std::f64::consts::PI;

use super::{Bits, Coded, FULL, LFE, Mantissas, Random, Syncframe, put_exponents};
use crate::{
    allocation::{Channel, Delta, Parameters},
    bits::crc,
    enhanced::STRATEGIES,
    hybrid::{BITS, has_gain},
    syncframe::{COUPLING, Coefficients},
    tables::{
        BINS, DB_PER_BIT, ENHANCED_COUPLING_EDGES, FAST_DECAY, FAST_GAIN, FLOOR, REMATRIX_EDGES,
        SLOW_DECAY, SLOW_GAIN,
    },
    transform::BLOCK,
    vectors,
};

/// What a syncframe is to be like.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub rate_code: usize,
    /// The code of the number of blocks: 1, 2, 3, or 6.
    pub blocks_code: usize,
    pub coding_mode: usize,
    pub lfe: bool,
    /// `strmtyp` and `substreamid`.
    pub stream: (usize, usize),
    /// The custom channel map of a dependent stream.
    pub map: Option<usize>,
    pub offset: usize,
    /// The length in 16-bit words.
    pub words: usize,
    /// Whether there is nothing but what every block has.
    pub plain: bool,
}

/// Coupling of either kind.
struct Coupling {
    enhanced: bool,
    channels: [bool; FULL],
    /// The bins of every band.
    bands: Vec<(usize, usize)>,
    phase_flags: bool,
}

impl Coupling {
    fn start(&self) -> usize {
        self.bands[0].0
    }

    fn end(&self) -> usize {
        self.bands[self.bands.len() - 1].1
    }
}

struct Extension {
    channels: [bool; FULL],
    source: usize,
    bands: Vec<(usize, usize)>,
}

/// Bands from the edges of sub-bands and whether each goes with the one before it.
fn bands(edges: &[usize], joined: &[bool]) -> Vec<(usize, usize)> {
    let mut bands: Vec<(usize, usize)> = vec![];
    for (index, edges) in edges.windows(2).enumerate() {
        match bands.last_mut() {
            Some(last) if joined[index] => last.1 = edges[1],
            _ => bands.push((edges[0], edges[1])),
        }
    }
    bands
}

#[allow(clippy::cast_precision_loss)]
const fn real(value: usize) -> f64 {
    value as f64
}

/// Writes the header after the sync word.
fn put_header(shape: Shape, bits: &mut Bits, random: &mut Random) {
    let dual = shape.coding_mode == 0;
    let (kind, number) = shape.stream;
    let six = shape.blocks_code == 3;
    bits.put(kind, 2);
    bits.put(number, 3);
    bits.put(shape.words - 1, 11);
    bits.put(shape.rate_code, 2);
    bits.put(shape.blocks_code, 2);
    bits.put(shape.coding_mode, 3);
    bits.flag(shape.lfe);
    bits.put(11 + random.below(6), 5);
    for _ in 0..=usize::from(dual) {
        bits.put(random.below(32), 5);
        optional(bits, random, &[8]);
    }
    if kind == 1 && bits.flag(shape.map.is_some()) {
        bits.put(shape.map.unwrap(), 16);
    }
    if bits.flag(random.once_in(2)) {
        if shape.coding_mode > 2 {
            bits.put(random.below(4), 2);
            if shape.coding_mode % 2 == 1 {
                bits.put(random.below(64), 6);
            }
            if shape.coding_mode > 3 {
                bits.put(random.below(64), 6);
            }
        }
        if shape.lfe {
            optional(bits, random, &[5]);
        }
        if kind == 0 {
            for _ in 0..2 + usize::from(dual) {
                optional(bits, random, &[6]);
            }
            match bits.put(random.below(4), 2) {
                0 => {}
                1 => _ = bits.put(random.below(32), 5),
                2 => _ = bits.put(random.below(4_096), 12),
                _ => {
                    for _ in 0..bits.put(random.below(32), 5) + 2 {
                        bits.put(random.below(256), 8);
                    }
                }
            }
            if shape.coding_mode < 2 {
                for _ in 0..=usize::from(dual) {
                    optional(bits, random, &[8, 6]);
                }
            }
            if bits.flag(random.once_in(2)) {
                if shape.blocks_code == 0 {
                    bits.put(random.below(32), 5);
                } else {
                    for _ in 0..[1, 2, 3, 6][shape.blocks_code] {
                        optional(bits, random, &[5]);
                    }
                }
            }
        }
    }
    if bits.flag(random.once_in(2)) {
        bits.put(random.below(32), 5);
        match shape.coding_mode {
            2 => _ = bits.put(random.below(16), 4),
            6 | 7 => _ = bits.put(random.below(4), 2),
            _ => {}
        }
        for _ in 0..=usize::from(dual) {
            optional(bits, random, &[5, 2, 1]);
        }
        bits.put(random.below(2), 1);
    }
    if kind == 0 && !six {
        bits.put(random.below(2), 1);
    }
    if kind == 2 && (six || bits.flag(random.once_in(2))) {
        bits.put(random.below(38), 6);
    }
    if bits.flag(random.once_in(4)) {
        for _ in 0..=bits.put(random.below(4), 6) {
            bits.put(random.below(256), 8);
        }
    }
}

/// Writes a flag and, half of the time, fields with `widths`.
fn optional(bits: &mut Bits, random: &mut Random, widths: &[usize]) {
    if bits.flag(random.once_in(2)) {
        for width in widths {
            bits.put(random.below(1 << width), *width);
        }
    }
}

/// Writes a channel's mantissas of six blocks, and returns them.
fn put_hybrid(
    pointers: &[u8; BINS],
    (start, end): (usize, usize),
    bits: &mut Bits,
    random: &mut Random,
) -> [[f64; BINS]; 6] {
    let mode = bits.put(random.below(4), 2);
    let with_gain: Vec<_> = (start..end)
        .filter(|bin| has_gain(pointers[*bin], u32::try_from(mode).unwrap()))
        .collect();
    let mut gains = [0; BINS];
    if mode == 3 {
        for group in with_gain.chunks(3) {
            let codes: [usize; 3] = std::array::from_fn(|_| random.below(3));
            bits.put(codes[0] * 9 + codes[1] * 3 + codes[2], 5);
            for (bin, code) in group.iter().zip(codes) {
                gains[*bin] = code;
            }
        }
    } else {
        for bin in with_gain {
            gains[bin] = bits.put(random.below(2), 1) * mode;
        }
    }

    let mut blocks = [[0.0; BINS]; 6];
    for bin in start..end {
        let spectrum: [f64; 6] = match pointers[bin] {
            0 => continue,
            pointer @ 1..8 => {
                let (vectors, width): (&[[i16; 6]], _) = match pointer {
                    1 => (&vectors::TWO_BITS, 2),
                    2 => (&vectors::THREE_BITS, 3),
                    3 => (&vectors::FOUR_BITS, 4),
                    4 => (&vectors::FIVE_BITS, 5),
                    5 => (&vectors::SEVEN_BITS, 7),
                    6 => (&vectors::EIGHT_BITS, 8),
                    _ => (&vectors::NINE_BITS, 9),
                };
                vectors[bits.put(random.below(1 << width), width)].map(|x| f64::from(x) / 32_768.0)
            }
            pointer => {
                let width = usize::from(BITS[usize::from(pointer) - 8]);
                std::array::from_fn(|_| put_scalar(width, gains[bin], bits, random))
            }
        };
        for (block, values) in blocks.iter_mut().enumerate() {
            // The inverse of a DCT of type 2.
            let sum: f64 = (1..6)
                .map(|j| spectrum[j] * (PI * real(j * (2 * block + 1)) / 12.0).cos())
                .sum();
            values[bin] = 2.0_f64.sqrt().mul_add(sum, spectrum[0]);
        }
    }
    blocks
}

/// Writes a random mantissa of `width` bits with a gain of `2^gain`, and returns it, exact to
/// some 16 bits (table E.2.5).
fn put_scalar(width: usize, gain: usize, bits: &mut Bits, random: &mut Random) -> f64 {
    let mut signed = |magnitude: usize, width: usize, negative: bool| {
        let code = if negative && magnitude > 0 {
            (1 << width) - magnitude
        } else {
            magnitude
        };
        bits.put(code, width);
    };
    let negative = random.once_in(2);
    let sign = if negative { -1.0 } else { 1.0 };
    if gain == 0 {
        // As many levels on both sides of zero.
        let magnitude = random.below(1 << (width - 1));
        signed(magnitude, width, negative);
        return sign * 2.0 * real(magnitude) / real((1 << width) - 1);
    }
    let small = width - gain;
    if random.once_in(2) {
        let magnitude = random.below(1 << (small - 1));
        signed(magnitude, small, negative);
        return sign * real(magnitude) / real(1 << (width - 1));
    }
    // The lowest code, and then one from the edge of the small ones up to full scale.
    signed(1 << (small - 1), small, false);
    let large = width - 2 + gain;
    let half = 1 << (large - 1);
    let magnitude = random.below(half);
    if negative {
        signed(magnitude + 1, large, true);
    } else {
        signed(magnitude, large, false);
    }
    // Both edges are half a step inside the levels.
    let (first, step) = match gain {
        1 => (0.5, 1.0 / real((1 << (width - 1)) - 1)),
        _ => (0.25, 3.0 / real((1 << (width + 1)) - 2)),
    };
    sign * step.mul_add(real(magnitude), first)
}

/// A random syncframe; `None` if it would not fit. The gains of its blocks are not applied.
#[allow(clippy::too_many_lines, clippy::cognitive_complexity)] // it follows the syntax
pub fn syncframe(shape: Shape, random: &mut Random) -> Option<Syncframe> {
    let count = [2, 1, 2, 3, 3, 4, 4, 5][shape.coding_mode];
    let (stereo, dual) = (shape.coding_mode == 2, shape.coding_mode == 0);
    let block_count = [1, 2, 3, 6][shape.blocks_code];
    let six = block_count == 6;
    let independent = shape.stream.0 == 0;
    let fancy = !shape.plain;
    let mut bits = Bits::default();
    bits.put(0x0b77, 16);
    put_header(shape, &mut bits, random);

    // The audio frame.
    let every_strategy = !six || bits.flag(random.once_in(2));
    let hybrids_allowed = six && bits.flag(fancy && !random.once_in(3));
    let offsets = bits.put(random.below(3), 2);
    let transients = bits.flag(fancy && random.once_in(3));
    let has_split = bits.flag(random.once_in(2));
    // Noise can't be foretold.
    bits.flag(true);
    let has_allocation = bits.flag(random.once_in(2));
    let has_gains = bits.flag(random.once_in(2));
    let has_delta = bits.flag(random.once_in(2));
    let has_skip = bits.flag(random.once_in(3));
    let attenuations = bits.flag(fancy && random.once_in(2));

    // Exponents first, as they limit when coupling can change.
    let pick = |random: &mut Random| {
        if random.once_in(2) {
            STRATEGIES[random.below(4) * random.below(2) * 8]
        } else if every_strategy {
            let mut strategies: [usize; 6] =
                std::array::from_fn(|_| random.below(4) * random.below(2));
            strategies[0] = 1 + random.below(3);
            strategies
        } else {
            STRATEGIES[random.below(32)]
        }
    };
    let coupling_strategies = pick(random);
    let strategies: [[usize; 6]; FULL] = std::array::from_fn(|_| pick(random));
    let mut coupling_news = [None; 6];
    let mut coupled = [false; 6];
    if shape.coding_mode > 1 {
        let always = fancy && random.once_in(2);
        for block in 0..block_count {
            // Coupling needs exponents of its own when it starts or moves.
            let may = fancy && coupling_strategies[block] > 0;
            let new = block == 0 || (may && !always && random.once_in(2));
            if block > 0 {
                bits.flag(new);
            }
            if new {
                coupling_news[block] = Some(bits.flag(may && (always || random.once_in(2))));
            }
            coupled[block] = coupling_news[block].unwrap_or_else(|| coupled[block - 1]);
        }
    }
    if every_strategy {
        for block in 0..block_count {
            if coupled[block] {
                bits.put(coupling_strategies[block], 2);
            }
            for strategies in &strategies[..count] {
                bits.put(strategies[block], 2);
            }
        }
    } else {
        let code = |strategies: &[usize; 6]| STRATEGIES.iter().position(|row| row == strategies);
        if coupled.contains(&true) {
            bits.put(code(&coupling_strategies).unwrap(), 5);
        }
        for strategies in &strategies[..count] {
            bits.put(code(strategies).unwrap(), 5);
        }
    }
    let mut lfe_strategies = [false; 6];
    if shape.lfe {
        let once = random.once_in(2);
        for (block, new) in lfe_strategies[..block_count].iter_mut().enumerate() {
            *new = bits.flag(block == 0 || (!once && random.once_in(3)));
        }
    }
    if independent && (six || bits.flag(random.once_in(2))) {
        for _ in 0..count {
            bits.put(random.below(32), 5);
        }
    }
    let mut hybrid = [false; COUPLING + 1];
    if hybrids_allowed {
        let single = |news: [bool; 6]| news.iter().filter(|new| **new).count() == 1;
        let news = |block: usize| {
            coupling_news[block].is_some() || (coupled[block] && coupling_strategies[block] > 0)
        };
        if coupled == [true; 6] && single(std::array::from_fn(news)) {
            hybrid[COUPLING] = bits.flag(random.once_in(2));
        }
        for (hybrid, strategies) in hybrid.iter_mut().zip(&strategies[..count]) {
            if single(strategies.map(|strategy| strategy > 0)) {
                *hybrid = bits.flag(random.once_in(2));
            }
        }
        if shape.lfe && single(lfe_strategies) {
            hybrid[LFE] = bits.flag(random.once_in(2));
        }
    }
    let (mut coarse, mut fine) = if offsets == 0 {
        let coarse = bits.put(shape.offset, 6);
        (coarse, [bits.put(random.below(16), 4); COUPLING + 1])
    } else {
        (0, [0; COUPLING + 1])
    };
    if transients {
        for _ in 0..count {
            optional(&mut bits, random, &[10, 8]);
        }
    }
    let mut attenuation = [None; FULL];
    if attenuations {
        for attenuation in &mut attenuation[..count] {
            if bits.flag(random.once_in(2)) {
                *attenuation = Some(bits.put(random.below(32), 5));
            }
        }
    }
    if block_count > 1 && bits.flag(random.once_in(3)) {
        let width = 4 + (0..12).find(|power| 1 << power >= shape.words).unwrap();
        for _ in 1..block_count {
            for _ in 0..width {
                bits.put(random.below(2), 1);
            }
        }
    }

    let empty = Coded {
        start: 0,
        end: 0,
        exponents: [0; BINS],
        delta: Delta::NONE,
        has_delta: false,
        corrected: false,
        fine: 0,
        gain: 4,
    };
    let mut channels = [empty; COUPLING + 1];
    let mut coupling: Option<Coupling> = None;
    let mut coordinates: [Option<Vec<f64>>; FULL] = [const { None }; FULL];
    let mut phases = [false; 22];
    let mut leaks = None;
    let mut extension: Option<Extension> = None;
    let mut levels: [Option<Vec<f64>>; FULL] = [const { None }; FULL];
    // The structures that stand where none is sent.
    let mut extension_joined: Vec<bool> = (0..17).map(|n| n >= 8 && n % 2 == 0).collect();
    let mut coupling_joined: Vec<bool> = (0..18)
        .map(|n| n > 12 || [8, 10, 11].contains(&n))
        .collect();
    let mut enhanced_joined: Vec<bool> = (0..22)
        .map(|n| [9, 11, 13, 15, 16, 17, 19, 20, 21].contains(&n))
        .collect();
    let mut rematrix = [false; 4];
    let mut gains = [1.0_f64; 2];
    let mut parameters = Parameters {
        slow_decay: SLOW_DECAY[2],
        fast_decay: FAST_DECAY[1],
        slow_gain: SLOW_GAIN[1],
        db_per_bit: DB_PER_BIT[2],
        floor: FLOOR[7],
    };
    let mut pointers = [[0; BINS]; COUPLING + 1];
    let mut hybrids = vec![None; COUPLING + 1];
    let mut blocks = vec![];
    for block in 0..block_count {
        let first_block = block == 0;
        let mut expected = Coefficients::new();
        if has_split {
            for split in &mut expected.split[..count] {
                *split = bits.flag(random.once_in(3));
            }
        }
        for _ in 0..count {
            bits.flag(false);
        }
        for gain in &mut gains[..=usize::from(dual)] {
            if bits.flag(random.once_in(3)) {
                // Table 6.29, and the fraction below it.
                let word = bits.put(random.below(256), 8);
                let shifts = [1, 2, 3, 4, -3, -2, -1, 0][word >> 5];
                *gain = real(32 + word % 32) / 64.0 * 2.0_f64.powi(shifts);
            }
        }

        // Spectral extension.
        let new_coupling = coupling_news[block].is_some();
        let new_extension = first_block || (new_coupling && random.once_in(2));
        if !first_block {
            bits.flag(new_extension);
        }
        if new_extension {
            if bits.flag(fancy && random.once_in(2)) {
                let mut extended = [count == 1, false, false, false, false];
                if count > 1 {
                    for extended in &mut extended[..count] {
                        *extended = bits.flag(!random.once_in(3));
                    }
                }
                let begin = random.below(8);
                let first = if begin < 6 { begin + 2 } else { begin * 2 - 3 };
                let source = bits.put(random.below(first.min(4)), 2);
                bits.put(begin, 3);
                let (end, code) = loop {
                    let code = random.below(8);
                    let end = if code < 3 { code + 5 } else { code * 2 + 3 };
                    if end > first {
                        break (end, code);
                    }
                };
                bits.put(code, 3);
                // A lone last sub-band this high up would get noise, whatever is asked for.
                let noisy = end >= 15 && !extension_joined[end - 1];
                if bits.flag(noisy || random.once_in(2)) {
                    for (left, joined) in extension_joined[first + 1..end]
                        .iter_mut()
                        .rev()
                        .enumerate()
                        .rev()
                    {
                        *joined = bits.flag((end >= 15 && left == 0) || random.once_in(2));
                    }
                }
                let edges: Vec<_> = (first..=end).map(|n| 25 + 12 * n).collect();
                extension = Some(Extension {
                    channels: extended,
                    source: 25 + 12 * source,
                    bands: bands(&edges, &extension_joined[first..end]),
                });
            } else {
                extension = None;
            }
        }
        for channel in 0..FULL {
            let Some(extension) = extension.as_ref().filter(|e| e.channels[channel]) else {
                levels[channel] = None;
                continue;
            };
            // Different bands need new levels to mean anything.
            let first = levels[channel].is_none();
            if !first && !bits.flag(new_extension || random.once_in(3)) {
                continue;
            }
            // The least noise there is.
            bits.put(31, 5);
            let shared = bits.put(random.below(4), 2);
            let level = |_: &_| {
                let (exponent, mantissa) = (random.below(16), random.below(4));
                bits.put(exponent, 4);
                bits.put(mantissa, 2);
                let mantissa = if exponent == 15 {
                    real(mantissa) / 4.0
                } else {
                    real(mantissa + 4) / 8.0
                };
                32.0 * mantissa * 0.5_f64.powi(i32::try_from(exponent + 3 * shared).unwrap())
            };
            levels[channel] = Some(extension.bands.iter().map(level).collect());
        }

        // Coupling.
        let was = coupling.as_ref().map(|coupling| coupling.enhanced);
        match coupling_news[block] {
            None => {}
            Some(false) => {
                coupling = None;
                coordinates = [const { None }; FULL];
                leaks = None;
            }
            Some(true) => {
                let enhanced = bits.flag(random.once_in(2));
                let mut coupled = [stereo, stereo, false, false, false];
                if !stereo {
                    while coupled.iter().filter(|coupled| **coupled).count() < 2 {
                        coupled[..count].fill_with(|| !random.once_in(3));
                    }
                    for coupled in &coupled[..count] {
                        bits.flag(*coupled);
                    }
                }
                let limit = extension.as_ref().map(|extension| extension.bands[0].0);
                let phase_flags = !enhanced && stereo && bits.flag(random.once_in(2));
                let (edges, structure) = if enhanced {
                    (ENHANCED_COUPLING_EDGES.to_vec(), &mut enhanced_joined)
                } else {
                    let edges = (0..19).map(|n| 37 + 12 * n).collect();
                    (edges, &mut coupling_joined)
                };
                let starts = |code: usize| match code {
                    _ if !enhanced => code,
                    0..3 => code * 2,
                    3..13 => code + 2,
                    _ => code * 2 - 10,
                };
                let least = if enhanced { 7 } else { 3 };
                let end_code = random.below(16);
                let end = limit.map_or(end_code + least, |limit| {
                    edges.iter().position(|edge| *edge == limit).unwrap()
                });
                let first_code = loop {
                    let code = random.below(16);
                    if starts(code) < end {
                        break code;
                    }
                };
                bits.put(first_code, 4);
                if limit.is_none() {
                    bits.put(end_code, 4);
                }
                let first = starts(first_code);
                if bits.flag(random.once_in(2)) {
                    let from = if enhanced {
                        9.max(first + 1)
                    } else {
                        first + 1
                    };
                    for joined in structure[..end].iter_mut().skip(from) {
                        *joined = bits.flag(random.once_in(2));
                    }
                }
                for (coordinates, coupled) in coordinates.iter_mut().zip(coupled) {
                    if !coupled {
                        *coordinates = None;
                    }
                }
                coupling = Some(Coupling {
                    enhanced,
                    channels: coupled,
                    bands: bands(&edges[first..=end], &structure[first..end]),
                    phase_flags,
                });
            }
        }
        if let Some(coupling) = &coupling {
            if coupling.enhanced {
                bits.flag(random.once_in(2));
            }
            let mut any = false;
            let mut leader = true;
            for channel in (0..count).filter(|channel| coupling.channels[*channel]) {
                let first = coordinates[channel].is_none();
                let changed = new_coupling || was != Some(coupling.enhanced);
                let new = first || bits.flag(changed || random.once_in(3));
                if coupling.enhanced {
                    let reserved = !leader && (first || bits.flag(random.once_in(3)));
                    if new {
                        let amplitude = |_: &_| match bits.put(random.below(32), 5) {
                            31 => 0.0,
                            0 => 1.0,
                            code => {
                                let mantissa = [16, 27, 23, 19][code % 4];
                                let shifts = i32::try_from((code - 1) / 4).unwrap();
                                f64::from(mantissa) / 32.0 * 0.5_f64.powi(shifts)
                            }
                        };
                        coordinates[channel] = Some(coupling.bands.iter().map(amplitude).collect());
                    }
                    if reserved {
                        for _ in 1..coupling.bands.len() {
                            bits.put(random.below(512), 9);
                        }
                    }
                    if !leader {
                        bits.flag(random.once_in(2));
                    }
                    leader = false;
                } else if new {
                    any = true;
                    let shared = bits.put(random.below(4), 2);
                    let coordinate = |_: &_| {
                        let exponent = bits.put(random.below(16), 4);
                        let mantissa = bits.put(random.below(16), 4);
                        let mantissa = if exponent == 15 {
                            real(mantissa) / 16.0
                        } else {
                            real(mantissa + 16) / 32.0
                        };
                        let shifts = i32::try_from(exponent + 3 * shared).unwrap();
                        8.0 * mantissa * 0.5_f64.powi(shifts)
                    };
                    coordinates[channel] = Some(coupling.bands.iter().map(coordinate).collect());
                }
            }
            if !coupling.phase_flags {
                phases = [false; 22];
            } else if any {
                for phase in &mut phases[..coupling.bands.len()] {
                    *phase = bits.flag(random.once_in(2));
                }
            }
        }

        if stereo {
            let changed = new_coupling || new_extension;
            if first_block || bits.flag(changed || random.once_in(3)) {
                // Clause E.2.3.2, by the first bin that is not the channels' own.
                let end = match (&coupling, &extension) {
                    (Some(coupling), _) => coupling.start(),
                    (_, Some(extension)) => extension.bands[0].0,
                    _ => BINS,
                };
                let flags = match end {
                    ..=13 => 0,
                    14..=25 => 1,
                    26..=37 => 2,
                    38..=61 => 3,
                    _ => 4,
                };
                for flag in &mut rematrix[..flags] {
                    *flag = bits.flag(random.once_in(2));
                }
            }
        }

        // Exponents.
        for channel in (0..count).filter(|channel| strategies[*channel][block] > 0) {
            let coupled = coupling.as_ref().filter(|c| c.channels[channel]);
            let extended = extension.as_ref().filter(|e| e.channels[channel]);
            channels[channel].end = match (coupled, extended) {
                (Some(coupling), _) => coupling.start(),
                (_, Some(extension)) => extension.bands[0].0,
                _ => (bits.put(random.below(61), 6) + 12) * 3 + 37,
            };
        }
        if let (Some(coupling), strategy @ 1..) = (&coupling, coupling_strategies[block]) {
            let channel = &mut channels[COUPLING];
            (channel.start, channel.end) = (coupling.start(), coupling.end());
            let each = 1 << (strategy - 1);
            let absolute = bits.put(random.below(6), 4) * 2;
            let (start, groups) = (channel.start, (channel.end - channel.start) / 3 / each);
            put_exponents(channel, absolute, start, groups, each, &mut bits, random);
        }
        for channel in (0..count).chain(shape.lfe.then_some(LFE)) {
            let strategy = if channel == LFE {
                channels[LFE].end = 7;
                usize::from(lfe_strategies[block])
            } else {
                strategies[channel][block]
            };
            if strategy == 0 {
                continue;
            }
            let coded = &mut channels[channel];
            let each = 1 << (strategy - 1);
            let absolute = bits.put(random.below(8), 4);
            coded.exponents[0] = u8::try_from(absolute).unwrap();
            let groups = (coded.end - 1).div_ceil(3 * each);
            put_exponents(coded, absolute, 1, groups, each, &mut bits, random);
            if channel != LFE {
                bits.put(random.below(4), 2);
            }
        }

        // Bit allocation.
        if has_allocation && bits.flag(first_block || random.once_in(3)) {
            parameters = Parameters {
                slow_decay: SLOW_DECAY[bits.put(random.below(4), 2)],
                fast_decay: FAST_DECAY[bits.put(random.below(4), 2)],
                slow_gain: SLOW_GAIN[bits.put(random.below(4), 2)],
                db_per_bit: DB_PER_BIT[bits.put(random.below(4), 2)],
                floor: FLOOR[bits.put(random.below(8), 3)],
            };
        }
        let used: Vec<_> = coupling
            .is_some()
            .then_some(COUPLING)
            .into_iter()
            .chain(0..count)
            .collect();
        let all: Vec<_> = used
            .iter()
            .copied()
            .chain(shape.lfe.then_some(LFE))
            .collect();
        if offsets > 0 && (first_block || bits.flag(new_coupling || random.once_in(3))) {
            coarse = bits.put(shape.offset, 6);
            if offsets == 1 {
                fine = [bits.put(random.below(16), 4); COUPLING + 1];
            } else {
                for channel in &all {
                    fine[*channel] = bits.put(random.below(16), 4);
                }
            }
        }
        let explicit = has_gains && bits.flag(random.once_in(2));
        for channel in &all {
            channels[*channel].gain = if explicit {
                bits.put(random.below(8), 3)
            } else {
                4
            };
        }
        if independent {
            optional(&mut bits, random, &[10]);
        }
        if coupling.is_some() && (leaks.is_none() || bits.flag(random.once_in(3))) {
            let mut leak = || i32::try_from(bits.put(random.below(8), 3) * 256 + 768).unwrap();
            leaks = Some((leak(), leak()));
        }
        if has_delta && bits.flag(new_coupling || random.once_in(3)) {
            let states: Vec<_> = used
                .iter()
                .map(|channel| {
                    let new = new_coupling || !channels[*channel].has_delta;
                    bits.put(random.below(3).max(new.into()), 2)
                })
                .collect();
            for (channel, state) in used.iter().zip(states) {
                channels[*channel].corrected = state != 2;
                if state == 1 {
                    let mut delta = Delta::NONE;
                    let segments = random.below(3);
                    bits.put(segments, 3);
                    for _ in 0..=segments {
                        let offset = bits.put(random.below(12), 5);
                        let length = bits.put(random.below(5), 4);
                        let change = i32::try_from(bits.put(random.below(8), 3)).unwrap();
                        delta.push(offset, length, change).unwrap();
                    }
                    channels[*channel].delta = delta;
                    channels[*channel].has_delta = true;
                }
            }
        }
        if coupling.is_none() {
            channels[COUPLING].corrected = false;
        }
        if has_skip && bits.flag(random.once_in(2)) {
            for _ in 0..bits.put(random.below(9), 9) {
                bits.put(random.below(256), 8);
            }
        }

        // Mantissas.
        let silent = coarse == 0 && all.iter().all(|channel| fine[*channel] == 0);
        for channel in all {
            if hybrid[channel] && !first_block {
                continue;
            }
            pointers[channel] = [0; BINS];
            if silent {
                continue;
            }
            let coded = &channels[channel];
            let offset = i32::try_from(coarse * 16 + fine[channel]).unwrap() - 15 * 16;
            Channel {
                parameters,
                rate_code: shape.rate_code,
                exponents: &coded.exponents,
                start: coded.start,
                end: coded.end,
                fast_gain: FAST_GAIN[coded.gain],
                snr_offset: offset * 4,
                leaks: leaks.filter(|_| channel == COUPLING),
                delta: if coded.corrected {
                    &coded.delta
                } else {
                    &Delta::NONE
                },
                hybrid: hybrid[channel],
            }
            .allocate(&mut pointers[channel]);
        }
        let mut mantissas = Mantissas::default();
        let mut shared = None;
        for channel in (0..count).chain(shape.lfe.then_some(LFE)) {
            let mut put = |channel: usize| {
                let coded = &channels[channel];
                let mut spectrum = [0.0; BLOCK];
                if hybrid[channel] {
                    let range = (coded.start, coded.end);
                    let hybrid = hybrids[channel].get_or_insert_with(|| {
                        put_hybrid(&pointers[channel], range, &mut bits, random)
                    });
                    spectrum[..BINS].copy_from_slice(&hybrid[block]);
                } else {
                    for bin in coded.start..coded.end {
                        spectrum[bin] = mantissas.put(pointers[channel][bin], &mut bits, random);
                    }
                }
                for (value, exponent) in spectrum.iter_mut().zip(&coded.exponents) {
                    *value *= 0.5_f64.powi((*exponent).into());
                }
                spectrum
            };
            expected.bins[channel] = put(channel);
            if let Some(coupling) = &coupling
                && channel < FULL
                && coupling.channels[channel]
                && shared.is_none()
            {
                shared = Some(put(COUPLING));
            }
        }
        if let (Some(coupling), Some(shared)) = (&coupling, shared) {
            for channel in (0..count).filter(|channel| coupling.channels[*channel]) {
                let coordinates = coordinates[channel].as_ref().unwrap();
                for (band, (start, end)) in coupling.bands.iter().enumerate() {
                    let sign = if channel == 1 && phases[band] {
                        -1.0
                    } else {
                        1.0
                    };
                    for bin in *start..*end {
                        expected.bins[channel][bin] = sign * shared[bin] * coordinates[band];
                    }
                }
            }
        }
        if stereo {
            let end = channels[0].end.min(channels[1].end);
            for (band, _) in rematrix.iter().enumerate().filter(|(_, flag)| **flag) {
                for bin in REMATRIX_EDGES[band]..REMATRIX_EDGES[band + 1].min(end) {
                    let (sum, difference) = (expected.bins[0][bin], expected.bins[1][bin]);
                    expected.bins[0][bin] = sum + difference;
                    expected.bins[1][bin] = sum - difference;
                }
            }
        }
        if let Some(extension) = &extension {
            for (channel, levels) in levels.iter().enumerate() {
                if let Some(levels) = levels {
                    extend(
                        extension,
                        levels,
                        attenuation[channel],
                        &mut expected.bins[channel],
                    );
                }
            }
        }
        // For whoever decodes this together with other substreams.
        expected.gains = [gains[usize::from(dual)], gains[0]];
        blocks.push(expected);
    }

    // The last bit of the auxiliary data, a reserved bit, and the CRC.
    if bits.0.len() + 18 > shape.words * 16 {
        return None;
    }
    bits.0.resize(shape.words * 16, false);
    let mut data: Vec<u8> = bits
        .0
        .chunks(8)
        .map(|bits| bits.iter().fold(0, |byte, bit| byte << 1 | u8::from(*bit)))
        .collect();
    seal(&mut data);
    Some(Syncframe { data, blocks })
}

/// Spectral extension without noise.
fn extend(
    extension: &Extension,
    levels: &[f64],
    attenuation: Option<usize>,
    bins: &mut [f64; BLOCK],
) {
    let border = extension.bands[0].0;
    let mut source = extension.source;
    let mut notches = vec![border];
    let mut made = vec![];
    for (start, end) in &extension.bands {
        if source + (end - start) > border {
            source = extension.source;
            notches.push(*start);
        }
        for _ in *start..*end {
            made.push(bins[source]);
            source += 1;
            if source == border {
                // The next band starts over all the same, and says so.
                source = if made.len() == end - border {
                    border
                } else {
                    extension.source
                };
            }
        }
    }
    bins[border..border + made.len()].copy_from_slice(&made);
    notches.dedup();
    if let Some(code) = attenuation {
        for start in notches {
            for (bin, power) in (start - 2..=start + 2).zip([1, 2, 3, 2, 1]) {
                bins[bin] *= 0.5_f64.powf(real(power * (code + 1)) / 15.0);
            }
        }
    }
    for ((start, end), level) in extension.bands.iter().zip(levels) {
        for bin in &mut bins[*start..*end] {
            *bin *= level;
        }
    }
}

/// Sets the CRC of an E-AC-3 syncframe.
pub fn seal(data: &mut [u8]) {
    let end = data.len() - 2;
    let value = crc(&data[2..end]);
    data[end..].copy_from_slice(&value.to_be_bytes());
}
