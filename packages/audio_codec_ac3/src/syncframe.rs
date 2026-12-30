//! Audio blocks: from their fields to transform coefficients (clause 4.3.3, and 6.1 to 6.7).

use moosicbox_audio_pipeline::Result;

use crate::{
    allocation::{self, Delta, Parameters},
    bits::BitReader,
    corrupt,
    header::Ac3Header,
    mantissas::{Dither, Mantissas},
    tables::{
        BINS, DB_PER_BIT, FAST_DECAY, FAST_GAIN, FLOOR, REMATRIX_EDGES, SLOW_DECAY, SLOW_GAIN,
    },
    transform::BLOCK,
};

/// The most full-bandwidth channels.
const FULL: usize = 5;
/// The LFE channel, among coefficients and channels.
pub const LFE: usize = FULL;
/// The coupling channel, among channels.
const COUPLING: usize = FULL + 1;
/// Channels that can be heard.
pub const AUDIBLE: usize = FULL + 1;
/// Coupling sub-bands, their first bin, and their width.
const SUB_BANDS: usize = 18;
const SUB_BAND_START: usize = 37;
const SUB_BAND_WIDTH: usize = 12;

/// One block of every channel in coded order, the LFE at [`LFE`].
pub struct Coefficients {
    pub bins: [[f64; BLOCK]; AUDIBLE],
    /// Whether a channel's block is two short transforms.
    pub split: [bool; AUDIBLE],
}

impl Coefficients {
    pub const fn new() -> Self {
        Self {
            bins: [[0.0; BLOCK]; AUDIBLE],
            split: [false; AUDIBLE],
        }
    }
}

/// What a channel, or the coupling channel, keeps from block to block.
#[derive(Debug, Clone, Copy)]
struct Channel {
    /// The first bin with an exponent.
    start: usize,
    /// The first bin without one; 0 until there are exponents.
    end: usize,
    exponents: [u8; BINS],
    pointers: [u8; BINS],
    /// The corrections last sent, and whether they apply.
    delta: Delta,
    corrected: bool,
    fine_offset: i32,
    fast_gain: i32,
}

impl Channel {
    const fn new() -> Self {
        Self {
            start: 0,
            end: 0,
            exponents: [0; BINS],
            pointers: [0; BINS],
            delta: Delta::NONE,
            corrected: false,
            fine_offset: 0,
            fast_gain: 0,
        }
    }

    /// Reads differential exponents for bins from `first`, one for `share` bins each, going
    /// on from `exponent` (clause 6.1.3).
    fn read_exponents(
        &mut self,
        bits: &mut BitReader<'_>,
        exponent: u8,
        first: usize,
        groups: usize,
        share: usize,
    ) -> Result<()> {
        let mut exponent = i32::from(exponent);
        let mut shares = self.exponents[first..].chunks_mut(share);
        for _ in 0..groups {
            let code = bits.read(7)?.cast_signed();
            if code >= 125 {
                return Err(corrupt("a reserved group of exponents"));
            }
            for change in [code / 25, code / 5 % 5, code % 5] {
                exponent += change - 2;
                let value = u8::try_from(exponent)
                    .ok()
                    .filter(|exponent| *exponent <= 24)
                    .ok_or_else(|| corrupt("an exponent out of range"))?;
                // The last group may go on past the last bin.
                if let Some(share) = shares.next() {
                    share.fill(value);
                }
            }
        }
        Ok(())
    }

    fn read_offsets(&mut self, bits: &mut BitReader<'_>) -> Result<()> {
        self.fine_offset = bits.read(4)?.cast_signed();
        self.fast_gain = FAST_GAIN[bits.index(3)?];
        Ok(())
    }

    fn read_delta(&mut self, bits: &mut BitReader<'_>) -> Result<()> {
        self.delta = Delta::NONE;
        for _ in 0..=bits.read(3)? {
            let (offset, length) = (bits.index(5)?, bits.index(4)?);
            self.delta
                .push(offset, length, bits.read(3)?.cast_signed())?;
        }
        Ok(())
    }
}

/// Which channels share the coupling channel, and how its sub-bands make bands.
#[derive(Debug, Clone, Copy)]
struct Coupling {
    channels: [bool; FULL],
    /// The first sub-band, and the first one not coupled.
    sub_bands: (usize, usize),
    /// The band of every sub-band.
    bands: [usize; SUB_BANDS],
    band_count: usize,
    phase_flags: bool,
}

impl Coupling {
    const fn start(&self) -> usize {
        SUB_BAND_START + self.sub_bands.0 * SUB_BAND_WIDTH
    }

    const fn end(&self) -> usize {
        SUB_BAND_START + self.sub_bands.1 * SUB_BAND_WIDTH
    }
}

/// Decodes the audio blocks of one syncframe. Every syncframe starts afresh.
pub struct Blocks<'a> {
    bits: BitReader<'a>,
    /// Full-bandwidth channels.
    count: usize,
    stereo: bool,
    dual_mono: bool,
    lfe: bool,
    rate_code: usize,
    /// How much of the dynamic range control applies.
    compression: f64,
    gains: [f64; 2],
    channels: [Channel; COUPLING + 1],
    coupling: Option<Coupling>,
    /// How much of the coupling channel every channel gets, by band.
    coordinates: [Option<[f64; SUB_BANDS]>; FULL],
    phases: [bool; SUB_BANDS],
    leaks: Option<(i32, i32)>,
    rematrix: Option<[bool; 4]>,
    parameters: Option<Parameters>,
    coarse_offset: Option<i32>,
}

impl<'a> Blocks<'a> {
    /// Decodes the blocks that start at `bits`.
    pub const fn new(header: &Ac3Header, bits: BitReader<'a>, compression: f64) -> Self {
        Self {
            bits,
            count: header.coded_speakers().len(),
            stereo: header.coding_mode == 2,
            dual_mono: header.dual_mono,
            lfe: header.lfe,
            rate_code: header.rate_code,
            compression,
            gains: [1.0; 2],
            channels: [Channel::new(); COUPLING + 1],
            coupling: None,
            coordinates: [None; FULL],
            phases: [false; SUB_BANDS],
            leaks: None,
            rematrix: None,
            parameters: None,
            coarse_offset: None,
        }
    }

    /// Decodes the next block.
    ///
    /// # Errors
    ///
    /// * If the block is not valid; the ones after it can't be decoded then
    pub fn next(&mut self, dither: &mut Dither, output: &mut Coefficients) -> Result<()> {
        output.split = [false; AUDIBLE];
        for split in &mut output.split[..self.count] {
            *split = self.bits.flag()?;
        }
        let mut dithered = [false; FULL];
        for dithered in &mut dithered[..self.count] {
            *dithered = self.bits.flag()?;
        }
        for gain in &mut self.gains[..=usize::from(self.dual_mono)] {
            if self.bits.flag()? {
                *gain = range_gain(self.bits.read_u8(8)?).powf(self.compression);
            }
        }
        let mut stale = self.read_coupling()?;
        if self.stereo {
            self.read_rematrixing()?;
        }
        stale |= self.read_exponents()?;
        stale |= self.read_allocation()?;
        if self.bits.flag()? {
            let bytes = self.bits.index(9)?;
            self.bits.skip(bytes * 8)?;
        }
        if stale {
            self.allocate()?;
        }
        self.read_mantissas(dithered, dither, output)
    }

    /// Coupling strategy, coordinates, and phase flags. Returns whether the bit allocation
    /// is out of date.
    fn read_coupling(&mut self) -> Result<bool> {
        let bits = &mut self.bits;
        let new = bits.flag()?;
        if new {
            let used = bits.flag()?;
            if !used {
                // Nothing of it can be used again when it comes back.
                self.coupling = None;
                self.coordinates = [None; FULL];
                self.leaks = None;
                self.channels[COUPLING].end = 0;
                self.channels[COUPLING].corrected = false;
                return Ok(true);
            }
            if self.count < 2 || self.dual_mono {
                return Err(corrupt("coupling without channels to couple"));
            }
            let mut channels = [false; FULL];
            for channel in &mut channels[..self.count] {
                *channel = bits.flag()?;
            }
            let phase_flags = self.stereo && bits.flag()?;
            let first = bits.index(4)?;
            let end = bits.index(4)? + 3;
            if first >= end {
                return Err(corrupt("coupling ends before it begins"));
            }
            let mut bands = [0; SUB_BANDS];
            let mut band = 0;
            for sub_band in &mut bands[first + 1..end] {
                band += usize::from(!bits.flag()?);
                *sub_band = band;
            }
            for (coordinates, coupled) in self.coordinates.iter_mut().zip(channels) {
                if !coupled {
                    *coordinates = None;
                }
            }
            self.coupling = Some(Coupling {
                channels,
                sub_bands: (first, end),
                bands,
                band_count: band + 1,
                phase_flags,
            });
        }
        let Some(coupling) = &self.coupling else {
            return Ok(new);
        };
        let mut any = false;
        for (coordinates, coupled) in self.coordinates.iter_mut().zip(coupling.channels) {
            if !coupled || !bits.flag()? {
                continue;
            }
            any = true;
            let shared = 3 * bits.read(2)?;
            let mut values = [0.0; SUB_BANDS];
            for value in &mut values[..coupling.band_count] {
                let (exponent, mantissa) = (bits.read(4)?, bits.read(4)?);
                let mantissa = if exponent == 15 {
                    f64::from(mantissa) / 16.0
                } else {
                    f64::from(mantissa + 16) / 32.0
                };
                *value = mantissa * 8.0 * power_of_half(exponent + shared);
            }
            *coordinates = Some(values);
        }
        if coupling.phase_flags {
            if any {
                for phase in &mut self.phases[..coupling.band_count] {
                    *phase = bits.flag()?;
                }
            }
        } else {
            self.phases = [false; SUB_BANDS];
        }
        Ok(new)
    }

    fn read_rematrixing(&mut self) -> Result<()> {
        if self.bits.flag()? {
            let mut flags = self.rematrix.unwrap_or_default();
            let count = match self.coupling.map(|coupling| coupling.sub_bands.0) {
                Some(0) => 2,
                Some(1 | 2) => 3,
                _ => 4,
            };
            for flag in &mut flags[..count] {
                *flag = self.bits.flag()?;
            }
            self.rematrix = Some(flags);
        }
        if self.rematrix.is_none() {
            return Err(missing("rematrixing flags"));
        }
        Ok(())
    }

    /// Exponent strategies, bandwidths, and exponents. Returns whether there are new ones.
    fn read_exponents(&mut self) -> Result<bool> {
        let bits = &mut self.bits;
        let coupling_strategy = if self.coupling.is_some() {
            bits.index(2)?
        } else {
            0
        };
        let mut strategies = [0; FULL];
        for strategy in &mut strategies[..self.count] {
            *strategy = bits.index(2)?;
        }
        let lfe_strategy = self.lfe && bits.flag()?;

        let mut ends = [0; FULL];
        for (channel, end) in ends.iter_mut().enumerate().take(self.count) {
            let coupling = self.coupling.filter(|coupling| coupling.channels[channel]);
            if strategies[channel] == 0 {
                continue;
            }
            *end = if let Some(coupling) = coupling {
                coupling.start()
            } else {
                let bandwidth = bits.index(6)?;
                if bandwidth > 60 {
                    return Err(corrupt("a channel beyond its bandwidth"));
                }
                (bandwidth + 12) * 3 + 37
            };
        }

        if let Some(coupling) = &self.coupling {
            let channel = &mut self.channels[COUPLING];
            if coupling_strategy > 0 {
                let share = 1 << (coupling_strategy - 1);
                (channel.start, channel.end) = (coupling.start(), coupling.end());
                let first = bits.read_u8(4)? << 1;
                let groups = (channel.end - channel.start) / (3 * share);
                channel.read_exponents(bits, first, channel.start, groups, share)?;
            } else if channel.end == 0 {
                return Err(missing("coupling exponents"));
            } else if (channel.start, channel.end) != (coupling.start(), coupling.end()) {
                return Err(corrupt("coupling moves without new exponents"));
            }
        }
        for (channel, (strategy, end)) in strategies.into_iter().zip(ends).enumerate() {
            if channel >= self.count {
                break;
            }
            let channel = &mut self.channels[channel];
            if strategy > 0 {
                let share = 1 << (strategy - 1);
                channel.end = end;
                channel.exponents[0] = bits.read_u8(4)?;
                let groups = (end - 1).div_ceil(3 * share);
                channel.read_exponents(bits, channel.exponents[0], 1, groups, share)?;
                // gainrng
                bits.skip(2)?;
            }
            if channel.end == 0 {
                return Err(missing("exponents"));
            }
        }
        if self.lfe {
            let channel = &mut self.channels[LFE];
            if lfe_strategy {
                channel.end = 7;
                channel.exponents[0] = bits.read_u8(4)?;
                channel.read_exponents(bits, channel.exponents[0], 1, 2, 1)?;
            }
            if channel.end == 0 {
                return Err(missing("LFE exponents"));
            }
        }
        Ok(lfe_strategy || coupling_strategy > 0 || strategies != [0; FULL])
    }

    /// Bit allocation parameters and deltas. Returns whether there are new ones.
    fn read_allocation(&mut self) -> Result<bool> {
        let bits = &mut self.bits;
        let mut new = false;
        if bits.flag()? {
            new = true;
            self.parameters = Some(Parameters {
                slow_decay: SLOW_DECAY[bits.index(2)?],
                fast_decay: FAST_DECAY[bits.index(2)?],
                slow_gain: SLOW_GAIN[bits.index(2)?],
                db_per_bit: DB_PER_BIT[bits.index(2)?],
                floor: FLOOR[bits.index(3)?],
            });
        }
        let coupled = self.coupling.is_some();
        // In the order of their fields: coupling, full bandwidth, LFE.
        let channels = coupled.then_some(COUPLING).into_iter().chain(0..self.count);
        if bits.flag()? {
            new = true;
            self.coarse_offset = Some(bits.read(6)?.cast_signed());
            for channel in channels.clone().chain(self.lfe.then_some(LFE)) {
                self.channels[channel].read_offsets(bits)?;
            }
        }
        if coupled {
            if bits.flag()? {
                new = true;
                let (fast, slow) = (bits.read(3)?, bits.read(3)?);
                let leak = |code: u32| (code.cast_signed() << 8) + 768;
                self.leaks = Some((leak(fast), leak(slow)));
            } else if self.leaks.is_none() {
                return Err(missing("coupling leaks"));
            }
        }
        if bits.flag()? {
            new = true;
            let mut states = [0; COUPLING + 1];
            for channel in channels.clone() {
                states[channel] = bits.read(2)?;
            }
            for channel in channels {
                let state = states[channel];
                let channel = &mut self.channels[channel];
                match state {
                    // The ones last sent, even after a block without.
                    0 => channel.corrected = true,
                    1 => {
                        channel.read_delta(bits)?;
                        channel.corrected = true;
                    }
                    2 => channel.corrected = false,
                    _ => return Err(corrupt("a reserved delta bit allocation")),
                }
            }
        }
        Ok(new)
    }

    fn allocate(&mut self) -> Result<()> {
        let (Some(parameters), Some(coarse)) = (self.parameters, self.coarse_offset) else {
            return Err(missing("bit allocation parameters"));
        };
        let used = (0..self.count)
            .chain(self.lfe.then_some(LFE))
            .chain(self.coupling.is_some().then_some(COUPLING));
        // All offsets at their lowest stand for no mantissas at all.
        let none = coarse == 0
            && used
                .clone()
                .all(|channel| self.channels[channel].fine_offset == 0);
        for index in used {
            let channel = &mut self.channels[index];
            channel.pointers = [0; BINS];
            if none {
                continue;
            }
            allocation::Channel {
                parameters,
                rate_code: self.rate_code,
                exponents: &channel.exponents,
                start: channel.start,
                end: channel.end,
                fast_gain: channel.fast_gain,
                snr_offset: (((coarse - 15) << 4) + channel.fine_offset) << 2,
                leaks: self.leaks.filter(|_| index == COUPLING),
                delta: if channel.corrected {
                    &channel.delta
                } else {
                    &Delta::NONE
                },
            }
            .allocate(&mut channel.pointers);
        }
        Ok(())
    }

    fn read_mantissas(
        &mut self,
        dithered: [bool; FULL],
        dither: &mut Dither,
        output: &mut Coefficients,
    ) -> Result<()> {
        output.bins = [[0.0; BLOCK]; AUDIBLE];
        let bits = &mut self.bits;
        let mut mantissas = Mantissas::default();
        let mut shared = [0.0; BINS];
        let mut unread = self.coupling;
        for index in (0..self.count).chain(self.lfe.then_some(LFE)) {
            let channel = &self.channels[index];
            let dithered = index < FULL && dithered[index];
            for (bin, value) in output.bins[index][..channel.end].iter_mut().enumerate() {
                let mantissa = match channel.pointers[bin] {
                    0 if dithered => dither.next(),
                    pointer => mantissas.next(bits, pointer)?,
                };
                *value = mantissa * power_of_half(channel.exponents[bin].into());
            }
            // The coupling channel follows the first one coupled.
            if let Some(coupling) = unread
                && index < FULL
                && coupling.channels[index]
            {
                unread = None;
                let channel = &self.channels[COUPLING];
                for bin in channel.start..channel.end {
                    shared[bin] = mantissas.next(bits, channel.pointers[bin])?;
                }
            }
        }
        if let Some(coupling) = &self.coupling {
            self.decouple(coupling, &shared, dithered, dither, output)?;
        }
        if let Some(flags) = self.rematrix.filter(|_| self.stereo) {
            let end = self.channels[0].end.min(self.channels[1].end);
            let [left, right, ..] = &mut output.bins;
            for (edges, _) in REMATRIX_EDGES
                .windows(2)
                .zip(flags)
                .filter(|(_, flag)| *flag)
            {
                for bin in edges[0]..edges[1].min(end) {
                    (left[bin], right[bin]) = (left[bin] + right[bin], left[bin] - right[bin]);
                }
            }
        }
        for (index, bins) in output.bins.iter_mut().enumerate() {
            let gain = self.gains[usize::from(self.dual_mono && index == 1)];
            for bin in bins {
                *bin *= gain;
            }
        }
        Ok(())
    }

    /// Gives every coupled channel its part of the coupling channel's mantissas, `shared`.
    fn decouple(
        &self,
        coupling: &Coupling,
        shared: &[f64; BINS],
        dithered: [bool; FULL],
        dither: &mut Dither,
        output: &mut Coefficients,
    ) -> Result<()> {
        let channel = &self.channels[COUPLING];
        for index in (0..self.count).filter(|index| coupling.channels[*index]) {
            let coordinates = self.coordinates[index]
                .as_ref()
                .ok_or_else(|| missing("coupling coordinates"))?;
            for bin in coupling.start()..coupling.end() {
                let band = coupling.bands[(bin - SUB_BAND_START) / SUB_BAND_WIDTH];
                // Each channel has a noise of its own.
                let mantissa = if channel.pointers[bin] == 0 && dithered[index] {
                    dither.next()
                } else {
                    shared[bin]
                };
                let inverted = index == 1 && self.phases[band];
                let coordinate = if inverted {
                    -coordinates[band]
                } else {
                    coordinates[band]
                };
                output.bins[index][bin] =
                    mantissa * coordinate * power_of_half(channel.exponents[bin].into());
            }
        }
        Ok(())
    }
}

fn missing(what: &str) -> moosicbox_audio_pipeline::PipelineError {
    corrupt(format!("the first block to need {what} has none"))
}

/// `2^-exponent`
fn power_of_half(exponent: u32) -> f64 {
    1.0 / f64::from(1_u32 << exponent.min(31))
}

/// The gain a dynamic range control word stands for (clause 6.7.2.2).
fn range_gain(word: u8) -> f64 {
    let shift = i32::from(word.cast_signed() >> 5) + 1;
    f64::from(32 + (word & 31)) / 64.0 * f64::from(shift).exp2()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::testing::{Random, Shape, Syncframe, syncframe};

    /// Decodes the blocks of `syncframe`.
    fn decode(syncframe: &Syncframe, compression: f64) -> Result<Vec<Coefficients>> {
        let mut bits = BitReader::new(&syncframe.data);
        let header = Ac3Header::read(&mut bits)?;
        let mut blocks = Blocks::new(&header, bits, compression);
        let mut dither = Dither::new();
        (0..6)
            .map(|_| {
                let mut output = Coefficients::new();
                blocks.next(&mut dither, &mut output).map(|()| output)
            })
            .collect()
    }

    #[test]
    fn every_part_of_the_syntax_decodes_to_what_was_written() {
        let mut random = Random::new(1);
        let mut written = [0; 8];
        while written.iter().any(|count| *count < 40) {
            let coding_mode = random.below(8);
            let shape = Shape {
                rate_code: random.below(3),
                size_code: 36 + random.below(2),
                coding_mode,
                lfe: random.once_in(2),
                dither: false,
                offset: 5 + random.below(20),
            };
            let Some(syncframe) = syncframe(shape, &mut random) else {
                continue;
            };
            written[coding_mode] += 1;
            let decoded = decode(&syncframe, 1.0).unwrap();
            for (block, (decoded, expected)) in decoded.iter().zip(&syncframe.blocks).enumerate() {
                assert_eq!(decoded.split, expected.split);
                for (channel, bins) in decoded.bins.iter().enumerate() {
                    for (bin, (decoded, expected)) in
                        bins.iter().zip(&expected.bins[channel]).enumerate()
                    {
                        assert!(
                            (decoded - expected).abs() < 1e-13,
                            "{shape:?}, block {block}, channel {channel}, bin {bin}: \
                             {decoded}, not {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn missing_mantissas_are_noise_where_asked_for() {
        for dither in [false, true] {
            let shape = Shape {
                rate_code: 0,
                size_code: 36,
                coding_mode: 2,
                lfe: true,
                dither,
                offset: 0,
            };
            let mut random = Random::new(3);
            let syncframe = std::iter::repeat_with(|| syncframe(shape, &mut random))
                .take(100)
                .flatten()
                .next()
                .unwrap();
            for block in decode(&syncframe, 0.0).unwrap() {
                let power = |channel: usize| block.bins[channel].iter().map(|x| x * x).sum::<f64>();
                assert_eq!(power(0) > 0.0, dither);
                assert_eq!(power(1) > 0.0, dither);
                // The LFE channel has no flag for it.
                assert!(power(LFE) <= 0.0);
                let product: f64 = block.bins[0]
                    .iter()
                    .zip(&block.bins[1])
                    .map(|(a, b)| a * b)
                    .sum();
                assert!(product.abs() <= 0.9 * (power(0) * power(1)).sqrt());
            }
        }
    }

    #[test]
    fn dynamic_range_control_applies_as_far_as_wanted() {
        for (word, gain) in [
            (0, 0.0),
            (0b0111_1111, 23.95),
            (0b1000_0000, -24.08),
            (0b1110_0000, -6.02),
            (0b0010_0000, 6.02),
        ] {
            let decibels = 20.0 * range_gain(word).log10();
            assert!((decibels - gain).abs() < 0.01, "{word}: {decibels} dB");
        }
        let shape = Shape {
            rate_code: 0,
            size_code: 36,
            coding_mode: 1,
            lfe: false,
            dither: false,
            offset: 15,
        };
        let mut random = Random::new(8);
        let syncframe = syncframe(shape, &mut random).unwrap();
        let [none, half, full] =
            [0.0, 0.5, 1.0].map(|compression| decode(&syncframe, compression).unwrap());
        let mut changed = false;
        for ((none, half), full) in none.iter().zip(&half).zip(&full) {
            for ((none, half), full) in none.bins[0].iter().zip(&half.bins[0]).zip(&full.bins[0]) {
                changed |= (none - full).abs() > 1e-9;
                assert!((none * full - half.powi(2)).abs() < 1e-12);
            }
        }
        assert!(changed);
    }

    #[test]
    fn damage_is_an_error_and_never_a_panic() {
        let mut random = Random::new(5);
        let mut errors = 0;
        let mut damaged = 0;
        while damaged < 3_000 {
            let shape = Shape {
                rate_code: random.below(3),
                size_code: 20 + random.below(18),
                coding_mode: random.below(8),
                lfe: random.once_in(2),
                dither: random.once_in(2),
                offset: random.below(20),
            };
            let Some(mut syncframe) = syncframe(shape, &mut random) else {
                continue;
            };
            for _ in 0..10 {
                let at = 8 + random.below(syncframe.data.len() - 8);
                syncframe.data[at] ^= 1 << random.below(8);
                damaged += 1;
                errors += u32::from(decode(&syncframe, 1.0).is_err());
            }
            let length = random.below(syncframe.data.len());
            syncframe.data.truncate(length);
            let _ = decode(&syncframe, 1.0);
        }
        assert!(errors > 1_000, "{errors}");
    }
}
