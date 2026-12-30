//! Audio blocks: from their fields to transform coefficients (clause 4.3.3, and 6.1 to 6.7;
//! E.1.2.4 and E.2 for E-AC-3).

use moosicbox_audio_pipeline::Result;

use crate::{
    allocation::{self, Delta, Parameters},
    bits::BitReader,
    corrupt,
    enhanced::{Frame, Offsets},
    extension::{Coordinates, Extension, Structure},
    header::Ac3Header,
    hybrid,
    mantissas::{Dither, Mantissas},
    tables::{
        BINS, DB_PER_BIT, ENHANCED_COUPLING_EDGES, FAST_DECAY, FAST_GAIN, FLOOR, REMATRIX_EDGES,
        SLOW_DECAY, SLOW_GAIN,
    },
    transform::BLOCK,
};

/// The most full-bandwidth channels.
pub const FULL: usize = 5;
/// The LFE channel, among coefficients and channels.
pub const LFE: usize = FULL;
/// The coupling channel, among channels.
pub const COUPLING: usize = FULL + 1;
/// Channels that can be heard.
pub const AUDIBLE: usize = FULL + 1;
/// Coupling sub-bands, their first bin, and their width.
const SUB_BANDS: usize = 18;
const SUB_BAND_START: usize = 37;
const SUB_BAND_WIDTH: usize = 12;
/// The most coupling bands, those of enhanced coupling.
const COUPLING_BANDS: usize = 22;
/// The first sub-band of enhanced coupling that can join the one before it.
const FIRST_JOINED: usize = 9;

/// Which sub-bands of coupling go with the one before them, unless the stream says so
/// (tables E.1.12 and E.1.13).
const JOINED: [bool; SUB_BANDS] = joined(0b11_1110_1101_0000_0000);
const ENHANCED_JOINED: [bool; COUPLING_BANDS] = joined(0b11_1011_1010_1010_0000_0000);

/// The bits of `set`, the lowest first.
const fn joined<const N: usize>(set: u32) -> [bool; N] {
    let mut joined = [false; N];
    let mut index = 0;
    while index < N {
        joined[index] = set >> index & 1 == 1;
        index += 1;
    }
    joined
}

/// One block of every channel in coded order, the LFE at [`LFE`].
pub struct Coefficients {
    pub bins: [[f64; BLOCK]; AUDIBLE],
    /// Whether a channel's block is two short transforms.
    pub split: [bool; AUDIBLE],
    /// The gains that dynamic range control asks for, not applied yet: that of the second
    /// channel, and that of all others.
    pub gains: [f64; 2],
}

impl Coefficients {
    pub const fn new() -> Self {
        Self {
            bins: [[0.0; BLOCK]; AUDIBLE],
            split: [false; AUDIBLE],
            gains: [1.0; 2],
        }
    }

    /// Applies `gains`.
    pub fn amplify(&mut self, gains: [f64; 2]) {
        for (index, bins) in self.bins.iter_mut().enumerate() {
            let gain = gains[usize::from(index != 1)];
            for bin in bins {
                *bin *= gain;
            }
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

/// Which channels share the coupling channel, and which bins make its bands.
#[derive(Debug, Clone, Copy)]
struct Coupling {
    channels: [bool; FULL],
    /// The first bin, and the first one not coupled.
    start: usize,
    end: usize,
    /// The band of every bin.
    bands: [u8; BINS],
    band_count: usize,
    phase_flags: bool,
    /// Whether this is enhanced coupling, whose coordinates have another format.
    enhanced: bool,
}

/// What only E-AC-3 has.
#[derive(Debug, Clone)]
struct Enhanced {
    frame: Frame,
    extension: Option<Extension>,
    extended: [Option<Coordinates>; FULL],
    /// The bands of the last strategies, which the next ones can use again.
    structure: Structure,
    joined: [bool; SUB_BANDS],
    joined_finely: [bool; COUPLING_BANDS],
    /// Mantissas of channels with a hybrid transform, all of which come in the first block.
    hybrid: [Option<Box<hybrid::Mantissas>>; COUPLING + 1],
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
    /// The number of the next block.
    block: usize,
    enhanced: Option<Enhanced>,
    /// How much of the dynamic range control applies.
    compression: f64,
    gains: [f64; 2],
    channels: [Channel; COUPLING + 1],
    coupling: Option<Coupling>,
    /// How much of the coupling channel every channel gets, by band.
    coordinates: [Option<[f64; COUPLING_BANDS]>; FULL],
    phases: [bool; COUPLING_BANDS],
    leaks: Option<(i32, i32)>,
    rematrix: Option<[bool; 4]>,
    parameters: Option<Parameters>,
    coarse_offset: Option<i32>,
}

impl<'a> Blocks<'a> {
    /// Decodes the blocks that start at `bits`.
    ///
    /// # Errors
    ///
    /// * If what an E-AC-3 syncframe says about its blocks is not valid
    pub fn new(header: &Ac3Header, mut bits: BitReader<'a>, compression: f64) -> Result<Self> {
        let enhanced = if header.enhanced {
            Some(Enhanced {
                frame: Frame::read(&mut bits, header)?,
                extension: None,
                extended: [None; FULL],
                structure: Structure::new(),
                joined: JOINED,
                joined_finely: ENHANCED_JOINED,
                hybrid: [const { None }; COUPLING + 1],
            })
        } else {
            None
        };
        Ok(Self {
            bits,
            count: header.full_bandwidth(),
            stereo: header.coding_mode == 2,
            dual_mono: header.dual_mono,
            lfe: header.lfe,
            rate_code: header.rate_code,
            block: 0,
            enhanced,
            compression,
            gains: [1.0; 2],
            channels: [Channel::new(); COUPLING + 1],
            coupling: None,
            coordinates: [None; FULL],
            phases: [false; COUPLING_BANDS],
            leaks: None,
            rematrix: None,
            parameters: None,
            coarse_offset: None,
        })
    }

    /// The transients of an E-AC-3 syncframe: where they are, and how much shorter the
    /// corrections before them are.
    pub fn transients(&self) -> [Option<(u16, u8)>; FULL] {
        self.enhanced
            .as_ref()
            .map_or([None; FULL], |enhanced| enhanced.frame.transients)
    }

    /// Decodes the next block.
    ///
    /// # Errors
    ///
    /// * If the block is not valid; the ones after it can't be decoded then
    pub fn next(&mut self, dither: &mut Dither, output: &mut Coefficients) -> Result<()> {
        let has = self.enhanced.as_ref().map(|enhanced| enhanced.frame.has);
        output.split = [false; AUDIBLE];
        if has.is_none_or(|has| has.block_switches) {
            for split in &mut output.split[..self.count] {
                *split = self.bits.flag()?;
            }
        }
        let mut dithered = [true; FULL];
        if has.is_none_or(|has| has.dither_flags) {
            for dithered in &mut dithered[..self.count] {
                *dithered = self.bits.flag()?;
            }
        }
        for gain in &mut self.gains[..=usize::from(self.dual_mono)] {
            if self.bits.flag()? {
                *gain = range_gain(self.bits.read_u8(8)?).powf(self.compression);
            }
        }
        // The second channel's, and that of all others.
        output.gains = [self.gains[usize::from(self.dual_mono)], self.gains[0]];
        self.read_extension()?;
        let mut stale = self.read_coupling()?;
        if self.stereo {
            self.read_rematrixing()?;
        }
        stale |= self.read_exponents()?;
        stale |= if has.is_some() {
            self.read_enhanced_allocation()?
        } else {
            self.read_allocation()?
        };
        if has.is_none_or(|has| has.skip) && self.bits.flag()? {
            let bytes = self.bits.index(9)?;
            self.bits.skip(bytes * 8)?;
        }
        if stale {
            self.allocate()?;
        }
        self.read_mantissas(dithered, dither, output)?;
        self.block += 1;
        Ok(())
    }

    /// Spectral extension strategy and coordinates.
    fn read_extension(&mut self) -> Result<()> {
        let Some(enhanced) = &mut self.enhanced else {
            return Ok(());
        };
        let bits = &mut self.bits;
        if self.block == 0 || bits.flag()? {
            enhanced.extension = if bits.flag()? {
                let mono = self.count == 1;
                let structure = &mut enhanced.structure;
                Some(Extension::read(bits, self.count, mono, structure)?)
            } else {
                None
            };
        }
        for (channel, coordinates) in enhanced.extended.iter_mut().enumerate() {
            let extension = enhanced.extension.as_ref();
            let Some(extension) = extension.filter(|extension| extension.channels[channel]) else {
                *coordinates = None;
                continue;
            };
            // The first ones have no flag.
            if coordinates.is_none() || bits.flag()? {
                *coordinates = Some(extension.read_coordinates(bits)?);
            }
        }
        Ok(())
    }

    /// Coupling strategy, coordinates, and phase flags. Returns whether the bit allocation
    /// is out of date.
    fn read_coupling(&mut self) -> Result<bool> {
        let strategy = if let Some(enhanced) = &self.enhanced {
            enhanced.frame.coupling[self.block]
        } else if self.bits.flag()? {
            Some(self.bits.flag()?)
        } else {
            None
        };
        match strategy {
            None => {}
            Some(false) => {
                // Nothing of it can be used again when it comes back.
                self.coupling = None;
                self.coordinates = [None; FULL];
                self.leaks = None;
                self.channels[COUPLING].end = 0;
                self.channels[COUPLING].corrected = false;
                return Ok(true);
            }
            Some(true) => {
                if self.count < 2 || self.dual_mono {
                    return Err(corrupt("coupling without channels to couple"));
                }
                let coupling = self.read_coupling_strategy()?;
                // Coordinates of the other kind mean nothing.
                let other = self
                    .coupling
                    .is_some_and(|old| old.enhanced != coupling.enhanced);
                for (coordinates, coupled) in self.coordinates.iter_mut().zip(coupling.channels) {
                    if !coupled {
                        *coordinates = None;
                    } else if other {
                        *coordinates = coordinates.map(|_| [0.0; COUPLING_BANDS]);
                    }
                }
                self.coupling = Some(coupling);
            }
        }
        let Some(coupling) = self.coupling else {
            return Ok(strategy.is_some());
        };
        if coupling.enhanced {
            self.read_amplitudes(&coupling)?;
        } else {
            self.read_coordinates(&coupling)?;
        }
        Ok(strategy.is_some())
    }

    fn read_coupling_strategy(&mut self) -> Result<Coupling> {
        let bits = &mut self.bits;
        let enhanced = self.enhanced.is_some() && bits.flag()?;
        let mut channels = [false; FULL];
        for channel in &mut channels[..self.count] {
            // E-AC-3 has no flags for two channels.
            *channel = (self.stereo && self.enhanced.is_some()) || bits.flag()?;
        }
        // Coupling ends where spectral extension starts.
        let extension = self
            .enhanced
            .as_ref()
            .and_then(|enhanced| enhanced.extension.as_ref())
            .map(|extension| extension.start);
        let mut coupling = Coupling {
            channels,
            start: 0,
            end: 0,
            bands: [0; BINS],
            band_count: 0,
            phase_flags: false,
            enhanced,
        };
        if enhanced {
            let code = bits.index(4)?;
            let first = match code {
                0..3 => code * 2,
                3..13 => code + 2,
                _ => code * 2 - 10,
            };
            let edges = ENHANCED_COUPLING_EDGES;
            let end = match extension {
                Some(bin) => edges.partition_point(|edge| *edge < bin),
                None => bits.index(4)? + 7,
            };
            if first >= end {
                return Err(corrupt("coupling ends before it begins"));
            }
            let mut stated = self.enhanced.as_mut();
            let mut last = ENHANCED_JOINED;
            let joined = stated
                .as_mut()
                .map_or(&mut last, |enhanced| &mut enhanced.joined_finely);
            if bits.flag()? {
                for joined in joined
                    .iter_mut()
                    .take(end)
                    .skip(FIRST_JOINED.max(first + 1))
                {
                    *joined = bits.flag()?;
                }
            }
            coupling.set_bands(&edges[first..=end], &joined[first..end]);
        } else {
            coupling.phase_flags = self.stereo && bits.flag()?;
            let first = bits.index(4)?;
            let end = match extension {
                Some(bin) => (bin - SUB_BAND_START) / SUB_BAND_WIDTH,
                None => bits.index(4)? + 3,
            };
            if first >= end {
                return Err(corrupt("coupling ends before it begins"));
            }
            // AC-3 always says which sub-bands go together.
            let mut stated = JOINED;
            let (joined, new) = match &mut self.enhanced {
                Some(enhanced) => (&mut enhanced.joined, bits.flag()?),
                None => (&mut stated, true),
            };
            if new {
                for joined in &mut joined[first + 1..end] {
                    *joined = bits.flag()?;
                }
            }
            let edges: [usize; SUB_BANDS + 1] =
                std::array::from_fn(|sub_band| SUB_BAND_START + sub_band * SUB_BAND_WIDTH);
            coupling.set_bands(&edges[first..=end], &joined[first..end]);
        }
        Ok(coupling)
    }

    /// Coordinates and phase flags of standard coupling.
    fn read_coordinates(&mut self, coupling: &Coupling) -> Result<()> {
        let bits = &mut self.bits;
        // E-AC-3 has no flag for the first ones.
        let implied = self.enhanced.is_some();
        let mut any = false;
        for (coordinates, coupled) in self.coordinates.iter_mut().zip(coupling.channels) {
            if !coupled || !((implied && coordinates.is_none()) || bits.flag()?) {
                continue;
            }
            any = true;
            let shared = 3 * bits.read(2)?;
            let mut values = [0.0; COUPLING_BANDS];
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
            self.phases = [false; COUPLING_BANDS];
        }
        Ok(())
    }

    /// Amplitudes of enhanced coupling (clause E.2.5.5.1).
    fn read_amplitudes(&mut self, coupling: &Coupling) -> Result<()> {
        let bits = &mut self.bits;
        self.phases = [false; COUPLING_BANDS];
        bits.skip(1)?;
        let mut first = true;
        for (coordinates, coupled) in self.coordinates.iter_mut().zip(coupling.channels) {
            if !coupled {
                continue;
            }
            // What was the phase of every channel but the first is reserved now.
            let new = coordinates.is_none();
            let amplitudes = new || bits.flag()?;
            let reserved = !first && (new || bits.flag()?);
            if amplitudes {
                let mut values = [0.0; COUPLING_BANDS];
                for value in &mut values[..coupling.band_count] {
                    *value = amplitude(bits.read(5)?);
                }
                *coordinates = Some(values);
            }
            if reserved {
                bits.skip(9 * (coupling.band_count - 1))?;
            }
            if !first {
                bits.skip(1)?;
            }
            first = false;
        }
        Ok(())
    }

    fn read_rematrixing(&mut self) -> Result<()> {
        // E-AC-3 has no flag for the first ones.
        let implied = self.enhanced.is_some() && self.rematrix.is_none();
        if implied || self.bits.flag()? {
            let mut flags = self.rematrix.unwrap_or_default();
            // Only bands with something below coupling or spectral extension have flags.
            let extension = self
                .enhanced
                .as_ref()
                .and_then(|enhanced| enhanced.extension.as_ref())
                .map(|extension| extension.start);
            let end = self.coupling.map(|coupling| coupling.start).or(extension);
            let starts = &REMATRIX_EDGES[..flags.len()];
            let count = end.map_or(flags.len(), |end| {
                starts.iter().filter(|start| **start < end).count()
            });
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
        let (coupling_strategy, strategies, lfe_strategy);
        if let Some(Enhanced { frame, .. }) = &self.enhanced {
            coupling_strategy = frame.coupling_exponents[self.block];
            strategies = frame.exponents[self.block];
            lfe_strategy = frame.lfe_exponents[self.block];
        } else {
            coupling_strategy = if self.coupling.is_some() {
                bits.index(2)?
            } else {
                0
            };
            let mut stated = [0; FULL];
            for strategy in &mut stated[..self.count] {
                *strategy = bits.index(2)?;
            }
            strategies = stated;
            lfe_strategy = self.lfe && bits.flag()?;
        }
        let extension = self
            .enhanced
            .as_ref()
            .and_then(|enhanced| enhanced.extension.as_ref());

        let mut ends = [0; FULL];
        for (channel, end) in ends.iter_mut().enumerate().take(self.count) {
            let coupling = self.coupling.filter(|coupling| coupling.channels[channel]);
            if strategies[channel] == 0 {
                continue;
            }
            *end = if let Some(coupling) = coupling {
                coupling.start
            } else if let Some(extension) =
                extension.filter(|extension| extension.channels[channel])
            {
                extension.start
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
                (channel.start, channel.end) = (coupling.start, coupling.end);
                let first = bits.read_u8(4)? << 1;
                let groups = (channel.end - channel.start) / (3 * share);
                channel.read_exponents(bits, first, channel.start, groups, share)?;
            } else if channel.end == 0 {
                return Err(missing("coupling exponents"));
            } else if (channel.start, channel.end) != (coupling.start, coupling.end) {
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

    /// Bit allocation parameters and deltas of AC-3. Returns whether there are new ones.
    fn read_allocation(&mut self) -> Result<bool> {
        let bits = &mut self.bits;
        let mut new = false;
        if bits.flag()? {
            new = true;
            self.parameters = Some(read_parameters(bits)?);
        }
        let coupled = self.coupling.is_some();
        // In the order of their fields: coupling, full bandwidth, LFE.
        let channels = coupled.then_some(COUPLING).into_iter().chain(0..self.count);
        if bits.flag()? {
            new = true;
            self.coarse_offset = Some(bits.read(6)?.cast_signed());
            for channel in channels.chain(self.lfe.then_some(LFE)) {
                self.channels[channel].read_offsets(bits)?;
            }
        }
        if coupled {
            if bits.flag()? {
                new = true;
                self.leaks = Some(read_leaks(bits)?);
            } else if self.leaks.is_none() {
                return Err(missing("coupling leaks"));
            }
        }
        Ok(self.read_deltas()? || new)
    }

    /// Bit allocation parameters and deltas of E-AC-3. Returns whether there are new ones.
    fn read_enhanced_allocation(&mut self) -> Result<bool> {
        let Some(Enhanced { frame, .. }) = &self.enhanced else {
            return Ok(false);
        };
        let (has, offsets) = (frame.has, frame.offsets);
        let bits = &mut self.bits;
        let first = self.block == 0;
        let mut new = first;
        if has.allocation {
            if bits.flag()? {
                new = true;
                self.parameters = Some(read_parameters(bits)?);
            }
        } else {
            self.parameters = Some(DEFAULT_PARAMETERS);
        }
        let coupled = self.coupling.is_some();
        // In the order of their fields: coupling, full bandwidth, LFE.
        let channels = coupled
            .then_some(COUPLING)
            .into_iter()
            .chain(0..self.count)
            .chain(self.lfe.then_some(LFE));
        if let Offsets::Frame(coarse, fine) = offsets {
            self.coarse_offset = Some(coarse);
            for channel in &mut self.channels {
                channel.fine_offset = fine;
            }
        } else if first || bits.flag()? {
            new = true;
            self.coarse_offset = Some(bits.read(6)?.cast_signed());
            if offsets == Offsets::Block {
                let fine = bits.read(4)?.cast_signed();
                for channel in &mut self.channels {
                    channel.fine_offset = fine;
                }
            } else {
                for channel in channels.clone() {
                    self.channels[channel].fine_offset = bits.read(4)?.cast_signed();
                }
            }
        }
        let stated = has.fast_gains && bits.flag()?;
        for channel in channels {
            let gain = FAST_GAIN[if stated { bits.index(3)? } else { 4 }];
            let channel = &mut self.channels[channel];
            new |= channel.fast_gain != gain;
            channel.fast_gain = gain;
        }
        if has.converter && bits.flag()? {
            // convsnroffst
            bits.skip(10)?;
        }
        // There is no flag for the first ones.
        if coupled && (self.leaks.is_none() || bits.flag()?) {
            new = true;
            self.leaks = Some(read_leaks(bits)?);
        }
        Ok((has.delta && self.read_deltas()?) || new)
    }

    /// Corrections of the bit allocation. Returns whether there are new ones.
    fn read_deltas(&mut self) -> Result<bool> {
        let bits = &mut self.bits;
        if !bits.flag()? {
            return Ok(false);
        }
        let coupling = self.coupling.map(|_| COUPLING);
        let channels = coupling.into_iter().chain(0..self.count);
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
        Ok(true)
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
        let hybrids = self.hybrids();
        for index in used {
            // A hybrid transform has all of its mantissas in the first block.
            if hybrids[index] && self.block > 0 {
                continue;
            }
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
                hybrid: hybrids[index],
            }
            .allocate(&mut channel.pointers);
        }
        Ok(())
    }

    /// The channels with an adaptive hybrid transform.
    fn hybrids(&self) -> [bool; COUPLING + 1] {
        self.enhanced
            .as_ref()
            .map_or([false; COUPLING + 1], |enhanced| enhanced.frame.hybrid)
    }

    /// Reads the mantissas of the channel `index`, 0 for those without bits, into `output`.
    fn read_channel(
        &mut self,
        index: usize,
        mantissas: &mut Mantissas,
        output: &mut [f64],
    ) -> Result<()> {
        let channel = &self.channels[index];
        let (start, end) = (channel.start, channel.end);
        let hybrid = self.hybrids()[index];
        if let Some(enhanced) = self.enhanced.as_mut().filter(|_| hybrid) {
            let stored = &mut enhanced.hybrid[index];
            if self.block == 0 {
                *stored = Some(hybrid::read(&mut self.bits, &channel.pointers, start, end)?);
            }
            if let Some(blocks) = stored {
                output[start..end].copy_from_slice(&blocks[self.block][start..end]);
            }
            return Ok(());
        }
        for bin in start..end {
            output[bin] = mantissas.next(&mut self.bits, channel.pointers[bin])?;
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
        let mut mantissas = Mantissas::default();
        let mut shared = [0.0; BINS];
        let mut unread = self.coupling;
        for index in (0..self.count).chain(self.lfe.then_some(LFE)) {
            let bins = &mut output.bins[index];
            self.read_channel(index, &mut mantissas, bins)?;
            let channel = &self.channels[index];
            let dithered = index < FULL && dithered[index];
            for (bin, value) in bins[..channel.end].iter_mut().enumerate() {
                if dithered && channel.pointers[bin] == 0 {
                    *value = dither.next();
                }
                *value *= power_of_half(channel.exponents[bin].into());
            }
            // The coupling channel follows the first one coupled.
            if let Some(coupling) = unread
                && index < FULL
                && coupling.channels[index]
            {
                unread = None;
                self.read_channel(COUPLING, &mut mantissas, &mut shared)?;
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
        if let Some(enhanced) = &self.enhanced
            && let Some(extension) = &enhanced.extension
        {
            for (channel, coordinates) in enhanced.extended.iter().enumerate() {
                if let Some(coordinates) = coordinates {
                    let attenuation = enhanced.frame.attenuation[channel];
                    extension.extend(&mut output.bins[channel], coordinates, attenuation, dither);
                }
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
            for bin in coupling.start..coupling.end {
                let band = usize::from(coupling.bands[bin]);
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

impl Coupling {
    /// Makes bands of the sub-bands between `edges`, of which some are `joined` to the one
    /// before them.
    fn set_bands(&mut self, edges: &[usize], joined: &[bool]) {
        self.start = edges[0];
        self.end = edges[edges.len() - 1];
        let mut band = 0;
        for (index, (edges, joined)) in edges.windows(2).zip(joined).enumerate() {
            band += u8::from(index > 0 && !joined);
            self.bands[edges[0]..edges[1]].fill(band);
        }
        self.band_count = usize::from(band) + 1;
    }
}

/// What E-AC-3 uses where it states no parameters (clause E.1.2.4).
const DEFAULT_PARAMETERS: Parameters = Parameters {
    slow_decay: SLOW_DECAY[2],
    fast_decay: FAST_DECAY[1],
    slow_gain: SLOW_GAIN[1],
    db_per_bit: DB_PER_BIT[2],
    floor: FLOOR[7],
};

fn read_parameters(bits: &mut BitReader<'_>) -> Result<Parameters> {
    Ok(Parameters {
        slow_decay: SLOW_DECAY[bits.index(2)?],
        fast_decay: FAST_DECAY[bits.index(2)?],
        slow_gain: SLOW_GAIN[bits.index(2)?],
        db_per_bit: DB_PER_BIT[bits.index(2)?],
        floor: FLOOR[bits.index(3)?],
    })
}

/// The fast and the slow leak.
fn read_leaks(bits: &mut BitReader<'_>) -> Result<(i32, i32)> {
    let (fast, slow) = (bits.read(3)?, bits.read(3)?);
    let leak = |code: u32| (code.cast_signed() << 8) + 768;
    Ok((leak(fast), leak(slow)))
}

/// The amplitude an enhanced coupling code stands for (table E.2.10): steps of 1.5 dB, and
/// nothing for the last.
fn amplitude(code: u32) -> f64 {
    const MANTISSAS: [f64; 4] = [27.0, 23.0, 19.0, 16.0];
    match code {
        0 => 1.0,
        31 => 0.0,
        _ => {
            let (octave, step) = ((code - 1) / 4, (code - 1) % 4);
            MANTISSAS[step as usize] / 32.0 * power_of_half(octave)
        }
    }
}

fn missing(what: &str) -> moosicbox_audio_pipeline::PipelineError {
    corrupt(format!("the first block to need {what} has none"))
}

/// `2^-exponent`
pub fn power_of_half(exponent: u32) -> f64 {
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
    use crate::{
        testing::{Random, Shape, Syncframe, enhanced, syncframe},
        transform::BLOCK,
    };

    /// Decodes the blocks of `syncframe`.
    fn decode(syncframe: &Syncframe, compression: f64) -> Result<Vec<Coefficients>> {
        let mut bits = BitReader::new(&syncframe.data);
        let header = Ac3Header::read(&mut bits)?;
        let mut blocks = Blocks::new(&header, bits, compression)?;
        let mut dither = Dither::new();
        (0..header.frames as usize / BLOCK)
            .map(|_| {
                let mut output = Coefficients::new();
                blocks.next(&mut dither, &mut output)?;
                output.amplify(output.gains);
                Ok(output)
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

    /// A shape of E-AC-3 that any syntax fits into.
    fn enhanced_shape(random: &mut Random) -> enhanced::Shape {
        enhanced::Shape {
            rate_code: random.below(3),
            blocks_code: random.below(4).max(random.below(4)),
            coding_mode: random.below(8),
            lfe: random.once_in(2),
            stream: (random.below(3), random.below(8)),
            map: None,
            offset: random.below(20),
            words: 1_024 + random.below(1_025),
            plain: random.once_in(8),
        }
    }

    #[test]
    fn every_part_of_the_enhanced_syntax_decodes_to_what_was_written() {
        let mut random = Random::new(1);
        let mut written = [0; 8];
        while written.iter().any(|count| *count < 300) {
            let shape = enhanced_shape(&mut random);
            let Some(mut syncframe) = enhanced::syncframe(shape, &mut random) else {
                continue;
            };
            for block in &mut syncframe.blocks {
                block.amplify(block.gains);
            }
            written[shape.coding_mode] += 1;
            let decoded = decode(&syncframe, 1.0).unwrap();
            assert_eq!(decoded.len(), syncframe.blocks.len());
            for (block, (decoded, expected)) in decoded.iter().zip(&syncframe.blocks).enumerate() {
                assert_eq!(decoded.split, expected.split);
                for (channel, bins) in decoded.bins.iter().enumerate() {
                    let expected = &expected.bins[channel];
                    let loudest = expected.iter().fold(0.0, |a: f64, b| a.max(b.abs()));
                    for (bin, (decoded, expected)) in bins.iter().zip(expected).enumerate() {
                        // The standard rounds the constants of hybrid transforms to 16 bits, by
                        // up to 1.5e-5, and several add up in a bin.
                        assert!(
                            (decoded - expected).abs() <= loudest * 1e-4,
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

    #[test]
    fn damage_to_enhanced_syntax_is_an_error_and_never_a_panic() {
        let mut random = Random::new(6);
        let mut errors = 0;
        let mut damaged = 0;
        while damaged < 10_000 {
            let shape = enhanced_shape(&mut random);
            let Some(mut syncframe) = enhanced::syncframe(shape, &mut random) else {
                continue;
            };
            for _ in 0..10 {
                let at = 2 + random.below(syncframe.data.len() / 2);
                let old = syncframe.data[at];
                syncframe.data[at] ^= 1 << random.below(8);
                damaged += 1;
                errors += u32::from(decode(&syncframe, 1.0).is_err());
                if random.once_in(2) {
                    syncframe.data[at] = old;
                }
            }
            let length = random.below(syncframe.data.len());
            syncframe.data.truncate(length);
            let _ = decode(&syncframe, 1.0);
        }
        assert!(errors > 1_500, "{errors}");
    }
}
