//! Writes syncframes for tests: random but valid ones that use every part of the syntax, with
//! the coefficients they stand for. No encoder at hand uses all of it.

pub mod enhanced;

use crate::{
    allocation::{Channel, Delta, Parameters},
    bits::crc,
    syncframe::{AUDIBLE, Coefficients},
    tables::{
        BINS, BIT_RATES, DB_PER_BIT, FAST_DECAY, FAST_GAIN, FLOOR, REMATRIX_EDGES, SLOW_DECAY,
        SLOW_GAIN,
    },
    transform::BLOCK,
};

const FULL: usize = 5;
const LFE: usize = 5;
const COUPLING: usize = 6;

/// A reproducible sequence of random numbers.
pub struct Random(u64);

impl Random {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// A number below `limit`.
    pub fn below(&mut self, limit: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % limit
    }

    /// True once in `times`.
    pub fn once_in(&mut self, times: usize) -> bool {
        self.below(times) == 0
    }
}

/// What a syncframe is to be like.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub rate_code: usize,
    pub size_code: usize,
    pub coding_mode: usize,
    pub lfe: bool,
    /// Whether every channel asks for noise in place of missing mantissas.
    pub dither: bool,
    /// The coarse SNR offset. With 0, nothing gets mantissas.
    pub offset: usize,
}

/// A syncframe and what its blocks decode to.
pub struct Syncframe {
    pub data: Vec<u8>,
    pub blocks: Vec<Coefficients>,
}

#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn put(&mut self, value: usize, count: usize) -> usize {
        assert!(value < 1 << count, "{value} in {count} bits");
        self.0
            .extend((0..count).rev().map(|bit| value >> bit & 1 == 1));
        value
    }

    fn flag(&mut self, value: bool) -> bool {
        self.put(value.into(), 1) == 1
    }
}

#[derive(Clone, Copy)]
struct Coded {
    start: usize,
    end: usize,
    exponents: [u8; BINS],
    delta: Delta,
    /// Whether there have been deltas in this syncframe, and whether they apply.
    has_delta: bool,
    corrected: bool,
    fine: usize,
    gain: usize,
}

struct Coupling {
    channels: [bool; FULL],
    first: usize,
    end: usize,
    /// The band of every sub-band from `first`.
    bands: Vec<usize>,
    phase_flags: bool,
}

/// Writes mantissas with random codes.
#[derive(Default)]
struct Mantissas {
    groups: [Vec<f64>; 3],
}

impl Mantissas {
    fn put(&mut self, pointer: u8, bits: &mut Bits, random: &mut Random) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let symmetric = |code: usize, levels: usize| (2 * code + 1) as f64 / levels as f64 - 1.0;
        let (group, levels, size, width) = match pointer {
            0 => return 0.0,
            1 => (0, 3, 3, 5),
            2 => (1, 5, 3, 7),
            4 => (2, 11, 2, 7),
            3 => return symmetric(bits.put(random.below(7), 3), 7),
            5 => return symmetric(bits.put(random.below(15), 4), 15),
            _ => {
                let width = [5, 6, 7, 8, 9, 10, 11, 12, 14, 16][usize::from(pointer) - 6];
                let code = bits.put(random.below(1 << width), width);
                let half = 1 << (width - 1);
                #[allow(clippy::cast_precision_loss)]
                let value = ((code ^ half) as f64 - half as f64) / half as f64;
                return value;
            }
        };
        let queue = &mut self.groups[group];
        if queue.is_empty() {
            let codes: Vec<_> = (0..size).map(|_| random.below(levels)).collect();
            bits.put(codes.iter().fold(0, |all, code| all * levels + code), width);
            queue.extend(codes.iter().rev().map(|code| symmetric(*code, levels)));
        }
        queue.pop().unwrap()
    }
}

/// Writes differential exponents that wander, and returns the bins' exponents.
fn put_exponents(
    channel: &mut Coded,
    absolute: usize,
    first: usize,
    groups: usize,
    share: usize,
    bits: &mut Bits,
    random: &mut Random,
) {
    let mut exponent = absolute;
    let mut bin = first;
    for _ in 0..groups {
        let mut code = 0;
        for _ in 0..3 {
            // Mostly quieter towards the top, as in music.
            let change = loop {
                let change = [0, 1, 1, 2, 2, 2, 3, 3, 3, 4][random.below(10)];
                if (2..=26).contains(&(exponent + change)) {
                    break change;
                }
            };
            exponent = exponent + change - 2;
            code = code * 5 + change;
            for _ in 0..share {
                if bin < channel.end {
                    channel.exponents[bin] = u8::try_from(exponent).unwrap();
                }
                bin += 1;
            }
        }
        bits.put(code, 7);
    }
}

/// A random syncframe; `None` if it would not fit.
#[allow(clippy::too_many_lines, clippy::cognitive_complexity)] // it follows the syntax
pub fn syncframe(shape: Shape, random: &mut Random) -> Option<Syncframe> {
    let count = [2, 1, 2, 3, 3, 4, 4, 5][shape.coding_mode];
    let (stereo, dual) = (shape.coding_mode == 2, shape.coding_mode == 0);
    let kbps = usize::from(BIT_RATES[shape.size_code / 2]);
    let words = match shape.rate_code {
        0 => kbps * 2,
        1 => kbps * 320 / 147 + shape.size_code % 2,
        _ => kbps * 3,
    };
    let mut bits = Bits::default();
    bits.put(0x0b77, 16);
    bits.put(0, 16);
    bits.put(shape.rate_code, 2);
    bits.put(shape.size_code, 6);
    bits.put(8 - random.below(3), 5);
    bits.put(0, 3);
    bits.put(shape.coding_mode, 3);
    if shape.coding_mode % 2 == 1 && shape.coding_mode > 1 {
        bits.put(1, 2);
    }
    if shape.coding_mode >= 4 {
        bits.put(1, 2);
    }
    if stereo {
        bits.put(random.below(4), 2);
    }
    bits.flag(shape.lfe);
    for _ in 0..=usize::from(dual) {
        bits.put(random.below(32), 5);
        for length in [8, 8, 7] {
            if bits.flag(random.once_in(2)) {
                bits.put(random.below(1 << length), length);
            }
        }
    }
    bits.put(random.below(4), 2);
    for _ in 0..2 {
        if bits.flag(random.once_in(4)) {
            bits.put(random.below(1 << 14), 14);
        }
    }
    if bits.flag(random.once_in(4)) {
        for _ in 0..=bits.put(random.below(4), 6) {
            bits.put(random.below(256), 8);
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
        gain: 0,
    };
    let mut channels = [empty; COUPLING + 1];
    let mut coupling: Option<Coupling> = None;
    let mut coordinates = [None; FULL];
    let mut phases = [false; 18];
    let mut leaks = None;
    let mut rematrix = [false; 4];
    let mut gains = [1.0_f64; 2];
    let mut parameters = Parameters::default();
    let mut coarse = 0;
    let mut blocks = vec![];
    for block in 0..6 {
        let first_block = block == 0;
        let mut expected = Coefficients::new();
        for split in &mut expected.split[..count] {
            *split = bits.flag(random.once_in(3));
        }
        for _ in 0..count {
            bits.flag(shape.dither);
        }
        for gain in &mut gains[..=usize::from(dual)] {
            if bits.flag(random.once_in(3)) {
                let word = bits.put(random.below(256), 8);
                // Table 6.29, and the fraction below it.
                let shifts = [1, 2, 3, 4, -3, -2, -1, 0][word >> 5];
                #[allow(clippy::cast_precision_loss)]
                let fraction = (32 + word % 32) as f64 / 64.0;
                *gain = fraction * 2.0_f64.powi(shifts);
            }
        }

        // Coupling.
        let mut newly_coupled = [false; FULL];
        let new_strategy = bits.flag(first_block || random.once_in(3));
        let was_coupled = coupling.is_some();
        if new_strategy {
            if bits.flag(count > 1 && !dual && !random.once_in(3)) {
                let mut coupled = [false; FULL];
                while coupled.iter().filter(|coupled| **coupled).count() < 2 {
                    coupled[..count].fill_with(|| !random.once_in(3));
                }
                for coupled in &coupled[..count] {
                    bits.flag(*coupled);
                }
                let phase_flags = stereo && bits.flag(random.once_in(2));
                let end = random.below(16) + 3;
                let first = random.below(end.min(16));
                bits.put(first, 4);
                bits.put(end - 3, 4);
                let mut bands = vec![0];
                for _ in first + 1..end {
                    let joined = bits.flag(random.once_in(2));
                    bands.push(bands[bands.len() - 1] + usize::from(!joined));
                }
                for channel in 0..FULL {
                    newly_coupled[channel] = coupled[channel]
                        && !coupling.as_ref().is_some_and(|old| old.channels[channel]);
                }
                coupling = Some(Coupling {
                    channels: coupled,
                    first,
                    end,
                    bands,
                    phase_flags,
                });
            } else {
                coupling = None;
            }
        }
        if let Some(coupling) = &coupling {
            let count_bands = coupling.bands[coupling.bands.len() - 1] + 1;
            let mut any = false;
            for channel in (0..count).filter(|channel| coupling.channels[*channel]) {
                // Different bands need new coordinates to mean anything.
                if !bits.flag(new_strategy || newly_coupled[channel] || random.once_in(3)) {
                    continue;
                }
                any = true;
                let shared = bits.put(random.below(4), 2);
                let mut values = [0.0; 18];
                for value in &mut values[..count_bands] {
                    let exponent = bits.put(random.below(16), 4);
                    let mantissa = bits.put(random.below(16), 4);
                    #[allow(clippy::cast_precision_loss)]
                    let mantissa = mantissa as f64;
                    let mantissa = if exponent == 15 {
                        mantissa / 16.0
                    } else {
                        (mantissa + 16.0) / 32.0
                    };
                    let shifts = i32::try_from(exponent + 3 * shared).unwrap();
                    *value = 8.0 * mantissa * 0.5_f64.powi(shifts);
                }
                coordinates[channel] = Some(values);
            }
            if coupling.phase_flags && any {
                for phase in &mut phases[..count_bands] {
                    *phase = bits.flag(random.once_in(2));
                }
            }
        }

        // Coupling sets how many flags there are. Decoders differ on those not sent.
        if stereo && bits.flag(first_block || new_strategy || random.once_in(3)) {
            let flags = match coupling.as_ref().map(|coupling| coupling.first) {
                Some(0) => 2,
                Some(1 | 2) => 3,
                _ => 4,
            };
            for flag in &mut rematrix[..flags] {
                *flag = bits.flag(random.once_in(2));
            }
        }

        // Exponents. A channel that starts or stops being coupled needs new ones here.
        let coupling_strategy = coupling.as_ref().map(|_| {
            let forced = new_strategy || !was_coupled;
            bits.put(random.below(4).max(forced.into()), 2)
        });
        let mut strategies = [0; FULL];
        for strategy in &mut strategies[..count] {
            let wanted = if random.once_in(2) {
                0
            } else {
                random.below(4)
            };
            *strategy = bits.put(wanted.max(new_strategy.into()), 2);
        }
        let lfe_strategy = shape.lfe && bits.flag(first_block || random.once_in(3));
        for channel in (0..count).filter(|channel| strategies[*channel] > 0) {
            channels[channel].end = match &coupling {
                Some(coupling) if coupling.channels[channel] => 37 + 12 * coupling.first,
                _ => (bits.put(random.below(61), 6) + 12) * 3 + 37,
            };
        }
        if let (Some(coupling), Some(strategy @ 1..)) = (&coupling, coupling_strategy) {
            let channel = &mut channels[COUPLING];
            channel.start = 37 + 12 * coupling.first;
            channel.end = 37 + 12 * coupling.end;
            let each = 1 << (strategy - 1);
            let absolute = bits.put(random.below(6), 4) * 2;
            let (start, groups) = (channel.start, (channel.end - channel.start) / 3 / each);
            put_exponents(channel, absolute, start, groups, each, &mut bits, random);
        }
        for channel in (0..count).chain(shape.lfe.then_some(LFE)) {
            let strategy = if channel == LFE {
                channels[LFE].end = 7;
                usize::from(lfe_strategy)
            } else {
                strategies[channel]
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
        if bits.flag(first_block || random.once_in(3)) {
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
        // Coupling that starts anew brings offsets of its own.
        if bits.flag(first_block || new_strategy || random.once_in(3)) {
            coarse = bits.put(shape.offset, 6);
            for channel in used.iter().copied().chain(shape.lfe.then_some(LFE)) {
                let fine = if shape.offset == 0 {
                    0
                } else {
                    random.below(16)
                };
                channels[channel].fine = bits.put(fine, 4);
                channels[channel].gain = bits.put(random.below(8), 3);
            }
        }
        if coupling.is_some() && bits.flag(!was_coupled || random.once_in(3)) {
            let mut leak = || i32::try_from(bits.put(random.below(8), 3) * 256 + 768).unwrap();
            leaks = Some((leak(), leak()));
        }
        if bits.flag(first_block || new_strategy || random.once_in(3)) {
            let states: Vec<_> = used
                .iter()
                .map(|channel| {
                    let new = first_block || new_strategy || !channels[*channel].has_delta;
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
                        let change = bits.put(random.below(8), 3);
                        delta
                            .push(offset, length, i32::try_from(change).unwrap())
                            .unwrap();
                    }
                    channels[*channel].delta = delta;
                    channels[*channel].has_delta = true;
                }
            }
        }
        if bits.flag(random.once_in(5)) {
            for _ in 0..bits.put(random.below(9), 9) {
                bits.put(random.below(256), 8);
            }
        }

        // Mantissas.
        let mut pointers = [[0; BINS]; COUPLING + 1];
        let audible = |used: &[usize]| {
            used.iter()
                .copied()
                .chain(shape.lfe.then_some(LFE))
                .collect::<Vec<_>>()
        };
        let silent = coarse == 0 && audible(&used).iter().all(|c| channels[*c].fine == 0);
        for channel in audible(&used).into_iter().filter(|_| !silent) {
            let coded = &channels[channel];
            let offset = i32::try_from(coarse * 16 + coded.fine).unwrap() - 15 * 16;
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
                hybrid: false,
            }
            .allocate(&mut pointers[channel]);
        }
        let mut mantissas = Mantissas::default();
        let mut shared = None;
        for channel in (0..count).chain(shape.lfe.then_some(LFE)) {
            let mut put = |channel: usize| {
                let coded = &channels[channel];
                let mut spectrum = [0.0; BLOCK];
                for bin in coded.start..coded.end {
                    let mantissa = mantissas.put(pointers[channel][bin], &mut bits, random);
                    spectrum[bin] = mantissa * 0.5_f64.powi(coded.exponents[bin].into());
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
            for (sub_band, band) in (coupling.first..).zip(&coupling.bands) {
                for bin in 37 + 12 * sub_band..49 + 12 * sub_band {
                    for channel in (0..count).filter(|channel| coupling.channels[*channel]) {
                        let mut value = shared[bin] * coordinates[channel].unwrap()[*band];
                        if channel == 1 && coupling.phase_flags && phases[*band] {
                            value = -value;
                        }
                        expected.bins[channel][bin] = value;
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
        for channel in 0..AUDIBLE {
            let gain = gains[usize::from(dual && channel == 1)];
            for bin in &mut expected.bins[channel] {
                *bin *= gain;
            }
        }
        blocks.push(expected);
    }

    // The last bit of the auxiliary data, a reserved bit, and the CRC.
    if bits.0.len() + 18 > words * 16 {
        return None;
    }
    bits.0.resize(words * 16, false);
    let mut data: Vec<u8> = bits
        .0
        .chunks(8)
        .map(|bits| bits.iter().fold(0, |byte, bit| byte << 1 | u8::from(*bit)))
        .collect();
    seal(&mut data);
    Some(Syncframe { data, blocks })
}

/// Sets both CRCs of an AC-3 syncframe.
pub fn seal(data: &mut [u8]) {
    let words = data.len() / 2;
    let (first, second) = data.split_at_mut((words / 2 + words / 8) * 2);
    // The first one precedes what it covers, so it is put together from what each of its bits
    // changes.
    first[2..4].fill(0);
    let mut wanted = crc(&first[2..]);
    let mut changes: Vec<(u16, u16)> = vec![];
    for bit in 0..16 {
        let mut alone = vec![0; first.len() - 2];
        alone[..2].copy_from_slice(&(1_u16 << bit).to_be_bytes());
        let (mut change, mut bits) = (crc(&alone), 1 << bit);
        for (other, other_bits) in &changes {
            if change ^ other < change {
                change ^= other;
                bits ^= other_bits;
            }
        }
        changes.push((change, bits));
        changes.sort_unstable_by(|a, b| b.cmp(a));
    }
    let mut value = 0;
    for (change, bits) in changes {
        if wanted ^ change < wanted {
            wanted ^= change;
            value ^= bits;
        }
    }
    first[2..4].copy_from_slice(&value.to_be_bytes());
    let end = second.len() - 2;
    let last = crc(&second[..end]);
    second[end..].copy_from_slice(&last.to_be_bytes());
    assert_eq!((crc(&first[2..]), crc(second)), (0, 0));
}
