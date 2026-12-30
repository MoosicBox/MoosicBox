//! The lossless extension (clause 8): `XLL`, the difference between the core and the source, or
//! the whole source where there is no core.

use std::ops::Range;

use crate::{
    DtsError,
    bits::{BitReader, crc16},
    core::CoreAudio,
    downmix::{Scale, read_lossless_factor, read_lossless_scale},
    exss::Lossless,
    fixed::{clip24, mul, round_shift},
    speakers,
    tables::REFLECTION,
};

const SYNC: u32 = 0x41a2_9547;

/// Largest peak bit rate smoothing buffer: 240 kB.
const MAX_BUFFER: usize = 240 << 10;
/// Most channels of all channel sets.
const MAX_CHANNELS: usize = 8;
/// Most samples of one channel and frequency band in a frame.
const MAX_SAMPLES: usize = 1 << 13;
/// Samples the band assembly looks back on.
const DECIMATOR_HISTORY: usize = 7;
const MAX_ORDER: usize = 15;

const SAMPLE_RATES: [u32; 16] = [
    8_000, 16_000, 32_000, 64_000, 128_000, 22_050, 44_100, 88_200, 176_400, 352_800, 12_000,
    24_000, 48_000, 96_000, 192_000, 384_000,
];

/// The common header (table 8-1).
#[derive(Debug, Clone, Copy, Default)]
struct Header {
    /// Size of the lossless frame in bytes.
    size: usize,
    sets: usize,
    segments: usize,
    /// Base two logarithm of the samples in a segment.
    segment_log2: u32,
    /// Bits of the sizes in the navigation table.
    size_bits: u32,
    /// Which band data ends with a check word (table 8-2).
    band_checks: u32,
    split: bool,
    mask_bits: u32,
    /// Width of the low part, if it is the same for all channels.
    fixed_split: u32,
}

/// The coding parameters of one frequency band of a channel set (table 8-4).
#[derive(Debug, Clone, Default)]
struct Band {
    /// The original position of each channel, if channels were paired.
    order: Option<Vec<usize>>,
    /// The decorrelation factor of each pair, in eighths.
    pairs: Vec<i32>,
    adaptive: Vec<usize>,
    fixed: Vec<u32>,
    /// Quantized reflection coefficients of each channel.
    reflections: Vec<Vec<i32>>,
    /// Whether channels were mixed into others in this band.
    mixed: bool,
    /// Bytes of the low parts at the end of each segment.
    low_size: usize,
    /// Bits of each channel's low part.
    low_bits: Vec<u32>,
    /// Bits each channel lost when the stream was authored.
    dropped_bits: Vec<u32>,
}

impl Band {
    fn highest_order(&self) -> usize {
        self.adaptive.iter().copied().max().unwrap_or_default()
    }

    /// The weight of the high part, as a shift.
    fn split(&self, header: &Header, channel: usize) -> u32 {
        let (low, dropped) = (self.low_bits[channel], self.dropped_bits[channel]);
        if header.fixed_split > 0 {
            header.fixed_split
        } else if low > 0 && dropped > 0 {
            low + dropped - 1
        } else {
            low + dropped
        }
    }
}

/// How the samples of a segment are packed.
#[derive(Debug, Clone, Default)]
struct SegmentCoding {
    common: bool,
    channels: Vec<ChannelCoding>,
}

#[derive(Debug, Clone, Copy, Default)]
struct ChannelCoding {
    rice: bool,
    /// Bits of isolated samples among Rice codes, or zero without them.
    isolated: u32,
    /// Bits and number of the samples before adaptive prediction starts.
    first: u32,
    first_count: usize,
    rest: u32,
}

/// A channel set (table 8-4).
#[derive(Debug, Clone, Default)]
struct ChannelSet {
    channels: usize,
    /// One bit for each channel that doesn't build on the core.
    independent: u32,
    /// Bits per sample of the source.
    resolution: u32,
    /// Sampling rate of the whole set.
    rate: u32,
    /// Whether this set was mixed into the ones before it.
    mixed: bool,
    /// Channels in the sets before this one.
    base: usize,
    scales: Vec<Scale>,
    /// For each channel before this set, the factors of this set's channels.
    factors: Vec<i32>,
    speakers: Vec<u8>,
    /// Bits of the coding parameters in band data.
    parameter_bits: u32,
    bands: Vec<Band>,
}

/// The samples of one frequency band.
#[derive(Debug, Default)]
struct BandSamples {
    high: Vec<Vec<i32>>,
    low: Vec<Vec<i32>>,
}

/// The decoded frame. Samples are integers of `resolution` bits.
#[derive(Debug, Default)]
pub struct LosslessAudio {
    pub rate: u32,
    pub samples: usize,
    /// The channels with their speakers and resolutions.
    pub channels: Vec<LosslessChannel>,
}

#[derive(Debug, Default)]
pub struct LosslessChannel {
    pub speaker: u8,
    pub resolution: u32,
    pub samples: Vec<i32>,
}

/// Decodes the lossless extension, including the smoothing buffer that spreads large frames
/// over several substreams.
#[derive(Debug, Default)]
pub struct Xll {
    stream: Option<u32>,
    buffer: Vec<u8>,
    /// Frames to wait before the buffer holds a complete frame.
    delay: u32,
    header: Header,
    sets: Vec<ChannelSet>,
    samples: Vec<[BandSamples; 2]>,
    /// The last base band samples of the frame before, for each channel of each set.
    history: Vec<Vec<[i32; DECIMATOR_HISTORY]>>,
    audio: LosslessAudio,
}

/// Whether a packet completed a lossless frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Complete,
    /// The decoder has to buffer more before lossless decoding starts.
    Waiting,
}

impl Xll {
    fn clear_buffer(&mut self) {
        self.buffer.clear();
        self.delay = 0;
    }

    /// Whether this frame builds on a core synthesized with twice its sampling rate. That goes for
    /// frames that don't use the core as well, for the sake of the filter banks' state.
    pub fn needs_wide_core(&self, core_rate: u32) -> bool {
        self.band_rate() == 2 * core_rate
    }

    /// Whether any channel holds only the difference to the core.
    pub fn needs_core(&self) -> bool {
        self.sets
            .iter()
            .any(|set| set.independent.count_ones() as usize != set.channels)
    }

    /// Sampling rate of the base band.
    fn band_rate(&self) -> u32 {
        self.sets.first().map_or(0, |set| {
            set.rate / u32::try_from(set.bands.len()).unwrap_or(1)
        })
    }

    /// Reads the lossless component of a substream.
    pub fn parse(
        &mut self,
        data: &[u8],
        asset: &Lossless,
        one_to_one: bool,
    ) -> Result<Progress, DtsError> {
        if self.stream != Some(asset.stream) {
            self.clear_buffer();
            self.stream = Some(asset.stream);
        }
        let result = if self.buffer.is_empty() {
            self.parse_direct(data, asset, one_to_one)
        } else {
            self.parse_buffered(data, one_to_one)
        };
        if result.is_err() {
            self.clear_buffer();
        }
        result
    }

    fn parse_direct(
        &mut self,
        mut data: &[u8],
        asset: &Lossless,
        one_to_one: bool,
    ) -> Result<Progress, DtsError> {
        let mut result = self.parse_frame(data, one_to_one);
        if let Some((offset, delay)) = asset.sync
            && (matches!(result, Err(DtsError::NoSync))
                || matches!(result, Err(DtsError::Truncated)) && delay > 0)
        {
            // The packet starts in the middle of a frame that began before the first packet, or
            // its frame goes on in the packets that follow.
            data = data.get(offset..).ok_or(DtsError::Truncated)?;
            if delay > 0 {
                self.buffer.extend_from_slice(data);
                self.delay = delay;
                return Ok(Progress::Waiting);
            }
            result = self.parse_frame(data, one_to_one);
        }
        result?;
        // What follows is the start of the next frame.
        self.buffer.extend_from_slice(&data[self.header.size..]);
        Ok(Progress::Complete)
    }

    fn parse_buffered(&mut self, data: &[u8], one_to_one: bool) -> Result<Progress, DtsError> {
        if self.buffer.len() + data.len() > MAX_BUFFER {
            return Err(DtsError::Invalid("smoothing buffer"));
        }
        self.buffer.extend_from_slice(data);
        self.delay = self.delay.saturating_sub(1);
        if self.delay > 0 {
            return Ok(Progress::Waiting);
        }
        let buffer = std::mem::take(&mut self.buffer);
        let result = self.parse_frame(&buffer, one_to_one);
        self.buffer = buffer;
        result?;
        self.buffer.drain(..self.header.size);
        Ok(Progress::Complete)
    }

    /// Reads one lossless frame. `data` can go on after it.
    fn parse_frame(&mut self, data: &[u8], one_to_one: bool) -> Result<(), DtsError> {
        self.sets.clear();
        let mut bits = BitReader::new(data);
        self.header = read_header(&mut bits, data)?;
        let frame = &data[..self.header.size];
        let mut bits = BitReader::new(frame);
        bits.seek(data_offset(frame)? * 8)?;

        let mut base = 0;
        for _ in 0..self.header.sets {
            let start = bits.position() / 8;
            let size = bits.clone().read_usize(10)? + 1;
            let set_data = frame.get(start..start + size).ok_or(DtsError::Truncated)?;
            if crc16(set_data) != 0 {
                return Err(DtsError::Invalid("channel set header"));
            }
            let set = read_set(
                &mut BitReader::new(set_data),
                &self.header,
                &self.sets,
                base,
                one_to_one,
            )?;
            base += set.channels;
            self.sets.push(set);
            bits.seek((start + size) * 8)?;
        }
        chain_scales(&mut self.sets);

        // The navigation table: the size of every channel set's data in every segment.
        let start = bits.position() / 8;
        let bands = self.sets.iter().map(|set| set.bands.len()).max();
        let mut sizes = Vec::new();
        for band in 0..bands.unwrap_or_default() {
            for segment in 0..self.header.segments {
                for (index, set) in self.sets.iter().enumerate() {
                    if set.bands.len() > band {
                        let size = bits.read_usize(self.header.size_bits)? + 1;
                        sizes.push((band, segment, index, size));
                    }
                }
            }
        }
        bits.align(8)?;
        bits.skip(16)?;
        let mut offset = bits.position() / 8;
        if crc16(&frame[start..offset]) != 0 {
            return Err(DtsError::Invalid("navigation table"));
        }

        self.prepare_samples();
        let mut codings = vec![SegmentCoding::default(); self.sets.len()];
        for (band, segment, set, size) in sizes {
            let data = frame
                .get(offset..offset + size)
                .ok_or(DtsError::Truncated)?;
            read_segment(
                data,
                &self.header,
                &self.sets[set],
                &mut codings[set],
                &mut self.samples[set][band],
                &mut self.history[set],
                band,
                segment,
            )?;
            offset += size;
        }
        Ok(())
    }

    fn prepare_samples(&mut self) {
        let count = self.header.segments << self.header.segment_log2;
        self.samples.resize_with(self.sets.len(), Default::default);
        self.history.resize_with(self.sets.len(), Default::default);
        for ((set, samples), history) in self
            .sets
            .iter()
            .zip(&mut self.samples)
            .zip(&mut self.history)
        {
            history.clear();
            history.resize(set.channels, [0; DECIMATOR_HISTORY]);
            for (band, samples) in set.bands.iter().zip(samples) {
                samples.high.resize_with(set.channels, Vec::new);
                samples.low.resize_with(set.channels, Vec::new);
                for (channel, high) in samples.high.iter_mut().enumerate() {
                    high.clear();
                    high.resize(count, 0);
                    let low = &mut samples.low[channel];
                    low.clear();
                    if band.low_bits[channel] > 0 {
                        low.resize(count, 0);
                    }
                }
            }
        }
    }

    /// Turns the frame read last into samples. `core` is the frame's decoded core, if any.
    pub fn reconstruct(&mut self, core: Option<&CoreAudio>) -> Result<(), DtsError> {
        let band_rate = self.band_rate();
        for index in 0..self.sets.len() {
            let (set, after) = self.sets[index..].split_first().expect("the set exists");
            for (number, (band, samples)) in
                set.bands.iter().zip(&mut self.samples[index]).enumerate()
            {
                predict(band, &mut samples.high);
                if let Some(order) = &band.order {
                    let mut original = vec![Vec::new(); set.channels];
                    for (samples, &position) in samples.high.drain(..).zip(order) {
                        original[position] = samples;
                    }
                    samples.high = original;
                }
                if number == 0 && set.independent.count_ones() as usize != set.channels {
                    let core = core
                        .filter(|core| core.rate == band_rate)
                        .ok_or(DtsError::Invalid("missing core"))?;
                    let mixed = after.iter().find(|set| set.mixed);
                    add_core(set, &self.header, mixed, &mut samples.high, core)?;
                }
                for channel in 0..set.channels {
                    let split = band.split(&self.header, channel);
                    if split == 0 {
                        continue;
                    }
                    let high = &mut samples.high[channel];
                    if split > 31 {
                        return Err(DtsError::Invalid("sample width"));
                    }
                    for high in high.iter_mut() {
                        *high <<= split;
                    }
                    for (high, low) in high.iter_mut().zip(&samples.low[channel]) {
                        *high = high.wrapping_add(low << band.dropped_bits[channel]);
                    }
                }
            }
        }
        self.undo_downmixes();
        self.output();
        Ok(())
    }

    /// The frame as [`Self::reconstruct`] left it.
    pub const fn audio(&self) -> &LosslessAudio {
        &self.audio
    }

    fn undo_downmixes(&mut self) {
        for index in 1..self.sets.len() {
            let set = &self.sets[index];
            if !set.mixed {
                continue;
            }
            let (before, source) = self.samples.split_at_mut(index);
            let (histories, own_history) = self.history.split_at_mut(index);
            let targets = self.sets[..index]
                .iter()
                .enumerate()
                .flat_map(|(set, layout)| (0..layout.channels).map(move |channel| (set, channel)));
            for ((target_set, target), factors) in
                targets.zip(set.factors.chunks_exact(set.channels))
            {
                for (channel, &factor) in factors.iter().enumerate().filter(|(_, f)| **f != 0) {
                    let bands = set.bands.len().min(self.sets[target_set].bands.len());
                    for band in (0..bands).filter(|&band| set.bands[band].mixed) {
                        subtract(
                            &mut before[target_set][band].high[target],
                            &source[0][band].high[channel],
                            factor,
                        );
                        if band > 0 {
                            subtract(
                                &mut histories[target_set][target],
                                &own_history[0][channel],
                                factor,
                            );
                        }
                    }
                }
            }
        }
    }

    fn output(&mut self) {
        let count = self.header.segments << self.header.segment_log2;
        let audio = &mut self.audio;
        let total = self.sets.iter().map(|set| set.channels).sum();
        let bands = self.sets.first().map_or(1, |set| set.bands.len());
        audio.rate = self.sets.first().map_or(0, |set| set.rate);
        audio.samples = count * bands;
        audio.channels.resize_with(total, Default::default);
        let mut channels = audio.channels.iter_mut();
        for ((set, samples), history) in self.sets.iter().zip(&mut self.samples).zip(&self.history)
        {
            let [base, extension] = samples;
            for channel in 0..set.channels {
                let Some(out) = channels.next() else { break };
                out.speaker = set.speakers[channel];
                out.resolution = set.resolution;
                if set.bands.len() > 1 {
                    assemble_bands(
                        &history[channel],
                        &base.high[channel],
                        &mut extension.high[channel],
                        &mut out.samples,
                    );
                } else {
                    std::mem::swap(&mut out.samples, &mut base.high[channel]);
                }
            }
        }
    }
}

/// The offset of the first channel set header.
fn data_offset(frame: &[u8]) -> Result<usize, DtsError> {
    let mut bits = BitReader::new(frame);
    bits.skip(32 + 4)?;
    Ok(bits.read_usize(8)? + 1)
}

fn read_header(bits: &mut BitReader<'_>, data: &[u8]) -> Result<Header, DtsError> {
    if bits.read(32)? != SYNC {
        return Err(DtsError::NoSync);
    }
    if bits.read(4)? != 0 {
        return Err(DtsError::Unsupported("lossless stream version"));
    }
    let header_size = bits.read_usize(8)? + 1;
    if data
        .get(4..header_size)
        .is_none_or(|header| header.is_empty() || crc16(header) != 0)
    {
        return Err(DtsError::Invalid("lossless header"));
    }
    let size_bits = bits.read(5)? + 1;
    let size = bits.read_usize(size_bits)? + 1;
    if size > data.len() || size < header_size {
        return Err(DtsError::Truncated);
    }
    let sets = bits.read_usize(4)? + 1;
    let segments = 1 << bits.read(4)?;
    let segment_log2 = bits.read(4)?;
    if segments << segment_log2 > MAX_SAMPLES {
        return Err(DtsError::Invalid("segment size"));
    }
    let size_bits = bits.read(5)? + 1;
    let band_checks = bits.read(2)?;
    let split = bits.flag()?;
    let mask_bits = bits.read(5)? + 1;
    let fixed_split = if split { bits.read(4)? } else { 0 };
    Ok(Header {
        size,
        sets,
        segments,
        segment_log2,
        size_bits,
        band_checks,
        split,
        mask_bits,
        fixed_split,
    })
}

/// Maps an unsigned code to the signed value it stands for: odd codes are negative.
const fn unfold(code: u32) -> i32 {
    let half = (code >> 1).cast_signed();
    if code & 1 == 0 { half } else { -half - 1 }
}

fn read_set(
    bits: &mut BitReader<'_>,
    header: &Header,
    before: &[ChannelSet],
    base: usize,
    one_to_one: bool,
) -> Result<ChannelSet, DtsError> {
    bits.skip(10)?;
    let channels = bits.read_usize(4)? + 1;
    if base + channels > MAX_CHANNELS {
        return Err(DtsError::Unsupported("more than eight lossless channels"));
    }
    #[allow(clippy::cast_possible_truncation)]
    let independent = bits.read(channels as u32)?;
    let resolution = bits.read(5)? + 1;
    let width = bits.read(5)? + 1;
    if resolution > 24 {
        return Err(DtsError::Unsupported("more than 24 bits per sample"));
    }
    let rate = SAMPLE_RATES[bits.read_usize(4)?];
    if bits.read(2)? != 0 {
        return Err(DtsError::Unsupported("sampling rate interpolation"));
    }
    if bits.read(2)? != 0 {
        return Err(DtsError::Unsupported("replacement channel sets"));
    }
    let mut set = ChannelSet {
        channels,
        independent,
        resolution,
        rate,
        base,
        ..ChannelSet::default()
    };
    if one_to_one {
        read_speakers(bits, header, &mut set)?;
    } else {
        // Such channels carry a sound field, or two channels for headphones or matrix decoding.
        if bits.flag()? {
            return Err(DtsError::Unsupported("speaker mapping factors"));
        }
        set.speakers = default_speakers(channels)?;
    }
    if before.iter().any(|other| {
        other.rate != rate
            || other
                .speakers
                .iter()
                .any(|other| set.speakers.contains(other))
    }) {
        return Err(DtsError::Unsupported("channel set arrangement"));
    }

    let bands = if rate > 96_000 {
        if rate > 192_000 {
            return Err(DtsError::Unsupported("sampling rates above 192 kHz"));
        }
        if bits.flag()? {
            return Err(DtsError::Unsupported("more than two frequency bands"));
        }
        2
    } else {
        1
    };
    set.parameter_bits = match width {
        ..=8 => 3,
        9..=16 => 4,
        _ => 5,
    };
    if (header.sets > 1 || bands > 1) && set.parameter_bits < 5 {
        set.parameter_bits += 1;
    }
    for number in 0..bands {
        let band = read_band(bits, header, &set, number)?;
        set.bands.push(band);
    }
    Ok(set)
}

fn read_speakers(
    bits: &mut BitReader<'_>,
    header: &Header,
    set: &mut ChannelSet,
) -> Result<(), DtsError> {
    let primary = bits.flag()?;
    if primary != (set.base == 0) {
        return Err(DtsError::Unsupported("channel set hierarchy"));
    }
    let factors = bits.flag()?;
    let embedded = factors && bits.flag()?;
    let downmix = if factors && primary {
        bits.read_usize(3)?
    } else {
        0
    };
    if !bits.flag()? {
        return Err(DtsError::Unsupported("parallel channel sets"));
    }
    if factors {
        if primary {
            // How to mix the primary channels to fewer, which the decoder never does.
            const OUTPUTS: [usize; 8] = [1, 2, 2, 3, 3, 4, 4, 0];
            bits.skip(9 * OUTPUTS[downmix] * set.channels)?;
        } else {
            for _ in 0..set.base {
                let scale = read_lossless_scale(bits)?;
                set.scales.push(scale);
                for _ in 0..set.channels {
                    set.factors.push(read_lossless_factor(bits, scale)?);
                }
            }
            set.mixed = embedded;
        }
    }
    set.speakers = if bits.flag()? {
        speakers::iter(bits.read(header.mask_bits)?).collect()
    } else {
        // Positions in polar coordinates.
        bits.skip(25 * set.channels)?;
        default_speakers(set.channels)?
    };
    if set.speakers.len() != set.channels {
        return Err(DtsError::Invalid("speaker mask"));
    }
    Ok(())
}

/// The arrangement of channels that come without one.
fn default_speakers(channels: usize) -> Result<Vec<u8>, DtsError> {
    use speakers::{CENTER, LEFT, LEFT_SURROUND, LFE, RIGHT, RIGHT_SURROUND};
    Ok(match channels {
        1 => vec![CENTER],
        2 => vec![LEFT, RIGHT],
        6 => vec![CENTER, LEFT, RIGHT, LEFT_SURROUND, RIGHT_SURROUND, LFE],
        _ => return Err(DtsError::Unsupported("channels without speakers")),
    })
}

fn read_band(
    bits: &mut BitReader<'_>,
    header: &Header,
    set: &ChannelSet,
    number: usize,
) -> Result<Band, DtsError> {
    let channels = set.channels;
    let mut band = Band {
        mixed: set.mixed,
        low_bits: vec![0; channels],
        dropped_bits: vec![0; channels],
        pairs: vec![0; channels / 2],
        ..Band::default()
    };
    if bits.flag()? {
        let order_bits = channels.next_power_of_two().trailing_zeros();
        let mut order = Vec::with_capacity(channels);
        for _ in 0..channels {
            let position = bits.read_usize(order_bits)?;
            if position >= channels || order.contains(&position) {
                return Err(DtsError::Invalid("channel order"));
            }
            order.push(position);
        }
        band.order = Some(order);
        for factor in &mut band.pairs {
            if bits.flag()? {
                *factor = unfold(bits.read(7)?);
            }
        }
    }
    for _ in 0..channels {
        band.adaptive.push(bits.read_usize(4)?);
    }
    let samples = header.segments << header.segment_log2;
    if band.highest_order() > samples.min(1 << header.segment_log2) {
        return Err(DtsError::Invalid("predictor order"));
    }
    for channel in 0..channels {
        band.fixed.push(if band.adaptive[channel] == 0 {
            bits.read(2)?
        } else {
            0
        });
    }
    for &order in &band.adaptive {
        let reflections = (0..order)
            .map(|_| Ok(unfold(bits.read(8)?)))
            .collect::<Result<_, DtsError>>()?;
        band.reflections.push(reflections);
    }
    if number > 0 && set.mixed {
        band.mixed = bits.flag()?;
    }
    let split = if number == 0 {
        header.split
    } else {
        bits.flag()?
    };
    if split {
        band.low_size = bits.read_usize(header.size_bits)?;
        if header.band_checks > 2 || (number == 0 && header.band_checks > 1) {
            // The check word of the low part.
            band.low_size += 2;
        }
        for low in &mut band.low_bits {
            *low = bits.read(4)?;
        }
    }
    let dropped = if number == 0 { split } else { bits.flag()? };
    if dropped {
        for dropped in &mut band.dropped_bits {
            *dropped = bits.read(4)?;
        }
    }
    Ok(band)
}

/// With more than one set mixed into others, the factors of a set are relative to channels that
/// the following sets scaled once more.
fn chain_scales(sets: &mut [ChannelSet]) {
    for index in (1..sets.len()).rev() {
        let (before, after) = sets.split_at_mut(index + 1);
        let set = &mut before[index];
        let Some(next) = after.iter().find(|set| set.mixed) else {
            continue;
        };
        if !set.mixed {
            continue;
        }
        for row in 0..set.base {
            let outer = next.scales[row];
            let scale = &mut set.scales[row];
            scale.factor = mul(scale.factor, outer.factor, 15);
            scale.inverse = mul(scale.inverse, outer.inverse, 16);
            for channel in 0..set.channels {
                let factor = &mut set.factors[row * set.channels + channel];
                let source = next.scales[set.base + channel].factor;
                *factor = mul(mul(*factor, outer.inverse, 16), source, 15);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn read_segment(
    data: &[u8],
    header: &Header,
    set: &ChannelSet,
    coding: &mut SegmentCoding,
    samples: &mut BandSamples,
    history: &mut [[i32; DECIMATOR_HISTORY]],
    number: usize,
    segment: usize,
) -> Result<(), DtsError> {
    let mut bits = BitReader::new(data);
    let band = &set.bands[number];
    let length = 1 << header.segment_log2;
    let span = segment * length..(segment + 1) * length;

    // Segments after the first can keep the coding parameters of the one before.
    if segment == 0 || !bits.flag()? {
        read_segment_coding(&mut bits, set, band, coding, segment == 0)?;
    } else {
        for channel in &mut coding.channels {
            channel.first_count = 0;
        }
    }
    for (channel, high) in samples.high.iter_mut().enumerate() {
        let coding = coding.channels[if coding.common { 0 } else { channel }];
        read_channel(
            &mut bits,
            coding,
            header.segment_log2,
            &mut high[span.clone()],
        )?;
    }
    if segment == 0 && number == 1 {
        let width = bits.read(5)? + 1;
        for history in history {
            for sample in history {
                *sample = bits.read_signed(width)?;
            }
        }
    }
    if band.low_size > 0 {
        let start = data
            .len()
            .checked_sub(band.low_size)
            .ok_or(DtsError::Truncated)?;
        bits.seek(start * 8)?;
        for (low, &width) in samples.low.iter_mut().zip(&band.low_bits) {
            if width > 0 {
                for sample in &mut low[span.clone()] {
                    *sample = bits.read(width)?.cast_signed();
                }
            }
        }
    }
    Ok(())
}

fn read_segment_coding(
    bits: &mut BitReader<'_>,
    set: &ChannelSet,
    band: &Band,
    coding: &mut SegmentCoding,
    first: bool,
) -> Result<(), DtsError> {
    let width = set.parameter_bits;
    coding.common = bits.flag()?;
    coding.channels.clear();
    let count = if coding.common { 1 } else { set.channels };
    for _ in 0..count {
        let rice = bits.flag()?;
        let isolated = if !coding.common && rice && bits.flag()? {
            bits.read(width)? + 1
        } else {
            0
        };
        coding.channels.push(ChannelCoding {
            rice,
            isolated,
            ..ChannelCoding::default()
        });
    }
    for (channel, parameters) in coding.channels.iter_mut().enumerate() {
        // Linear codes need one more bit for the sign.
        let sign = |value: u32| value + u32::from(!parameters.rice && value > 0);
        if first {
            parameters.first = sign(bits.read(width)?);
            parameters.first_count = if coding.common {
                band.highest_order()
            } else {
                band.adaptive[channel]
            };
        }
        parameters.rest = sign(bits.read(width)?);
    }
    Ok(())
}

fn read_rice(bits: &mut BitReader<'_>, width: u32) -> Result<i32, DtsError> {
    let high = bits.read_unary()?;
    let low = bits.read(width)?;
    Ok(unfold(high.wrapping_shl(width) | low))
}

fn read_channel(
    bits: &mut BitReader<'_>,
    coding: ChannelCoding,
    segment_log2: u32,
    samples: &mut [i32],
) -> Result<(), DtsError> {
    let (first, rest) = samples.split_at_mut(coding.first_count);
    if !coding.rice {
        for (samples, width) in [(first, coding.first), (rest, coding.rest)] {
            if width > 0 {
                for sample in samples {
                    *sample = unfold(bits.read(width)?);
                }
            }
        }
        return Ok(());
    }
    for sample in first {
        *sample = read_rice(bits, coding.first)?;
    }
    if coding.isolated == 0 {
        for sample in rest {
            *sample = read_rice(bits, coding.rest)?;
        }
        return Ok(());
    }
    for _ in 0..bits.read(segment_log2)? {
        let position = bits.read_usize(segment_log2)?;
        *rest
            .get_mut(position)
            .ok_or(DtsError::Invalid("isolated sample"))? = 1;
    }
    for sample in rest {
        *sample = if *sample == 0 {
            read_rice(bits, coding.rest)?
        } else {
            unfold(bits.read(coding.isolated)?)
        };
    }
    Ok(())
}

/// Undoes the prediction within channels and the decorrelation of pairs.
fn predict(band: &Band, channels: &mut [Vec<i32>]) {
    for (channel, samples) in channels.iter_mut().enumerate() {
        if band.adaptive[channel] > 0 {
            predict_adaptive(&band.reflections[channel], samples);
        }
        for _ in 0..band.fixed[channel] {
            let mut sum = 0_i32;
            for sample in &mut *samples {
                sum = sum.wrapping_add(*sample);
                *sample = sum;
            }
        }
    }
    if band.order.is_some() {
        for (pair, &factor) in channels.as_chunks_mut::<2>().0.iter_mut().zip(&band.pairs) {
            if factor == 0 {
                continue;
            }
            let [basis, target] = pair;
            for (target, &basis) in target.iter_mut().zip(&*basis) {
                *target = target.wrapping_add(mul(basis, factor, 3));
            }
        }
    }
}

fn predict_adaptive(reflections: &[i32], samples: &mut [i32]) {
    let order = reflections.len();
    // From reflection coefficients to direct form, newest sample first.
    let mut factors = [0_i64; MAX_ORDER];
    for (n, &index) in reflections.iter().enumerate() {
        let magnitude = REFLECTION[(index.unsigned_abs() as usize).min(127)];
        let reflection = i64::from(if index < 0 { -magnitude } else { magnitude });
        for m in 0..n.div_ceil(2) {
            let (low, high) = (factors[m], factors[n - 1 - m]);
            factors[m] = low + round_shift(reflection * high, 16);
            factors[n - 1 - m] = high + round_shift(reflection * low, 16);
        }
        factors[n] = reflection;
    }
    for n in order..samples.len() {
        let sum = factors[..order]
            .iter()
            .zip(samples[n - order..n].iter().rev())
            .map(|(&factor, &sample)| factor.wrapping_mul(i64::from(sample)))
            .fold(0_i64, i64::wrapping_add);
        let prediction = clip24(sum.wrapping_add(1 << 15) >> 16);
        samples[n] = samples[n].wrapping_sub(prediction);
    }
}

/// Adds the decoded core to the channels that hold only the difference to it.
fn add_core(
    set: &ChannelSet,
    header: &Header,
    mixed: Option<&ChannelSet>,
    channels: &mut [Vec<i32>],
    core: &CoreAudio,
) -> Result<(), DtsError> {
    for (channel, samples) in channels.iter_mut().enumerate() {
        if set.independent & (1 << channel) != 0 {
            continue;
        }
        let shift = 24 - set.resolution + set.bands[0].split(header, channel);
        if shift > 24 || core.samples != samples.len() {
            return Err(DtsError::Invalid("frame does not match its core"));
        }
        let speaker = set.speakers[channel];
        // The core can name side channels surround channels.
        let speaker = [
            speaker,
            match speaker {
                speakers::LEFT_SIDE => speakers::LEFT_SURROUND,
                speakers::RIGHT_SIDE => speakers::RIGHT_SURROUND,
                other => other,
            },
        ]
        .into_iter()
        .find(|speaker| core.speakers & (1 << speaker) != 0)
        .ok_or(DtsError::Invalid("missing core channel"))?;
        let core = &core.planes[usize::from(speaker)];
        // The core holds the scaled downmix, the lossless part the downmix before scaling.
        let scale = mixed.map(|mixed| mixed.scales[set.base + channel].inverse);
        for (sample, &core) in samples.iter_mut().zip(core) {
            let value = scale.map_or_else(
                || round_shift(i64::from(core), shift),
                |scale| {
                    let scaled = round_shift(i64::from(core) * i64::from(scale), 16);
                    i64::from(clip24(round_shift(scaled, shift)))
                },
            );
            #[allow(clippy::cast_possible_truncation)]
            let value = value as i32;
            *sample = sample.wrapping_add(value);
        }
    }
    Ok(())
}

fn subtract(target: &mut [i32], source: &[i32], factor: i32) {
    for (target, &source) in target.iter_mut().zip(source) {
        *target = target.wrapping_sub(mul(source, factor, 15));
    }
}

/// Joins two frequency bands to one of twice the sampling rate.
fn assemble_bands(
    history: &[i32; DECIMATOR_HISTORY],
    base: &[i32],
    extension: &mut [i32],
    output: &mut Vec<i32>,
) {
    const CROSS: [i32; 4] = [868_669, -5_931_642, -1_228_483, 1 << 22];
    const FACTORS: [(i32, i32); 8] = [
        (-20_577, 41_153),
        (122_631, -245_210),
        (-393_647, 785_564),
        (904_476, -1_788_164),
        (-1_696_305, 3_259_333),
        (2_825_313, -5_074_941),
        (-4_430_736, 6_928_550),
        (6_791_313, -8_204_883),
    ];
    let count = base.len();
    let mut low = Vec::with_capacity(DECIMATOR_HISTORY + count);
    low.extend_from_slice(history);
    low.extend_from_slice(base);
    let reduce = |target: &mut [i32], source: &[i32], factor: i32, bits: u32| {
        for (target, &source) in target.iter_mut().zip(source) {
            *target = target.wrapping_sub(mul(source, factor, bits));
        }
    };
    let newest = |shift: usize| -> Range<usize> {
        DECIMATOR_HISTORY - shift..DECIMATOR_HISTORY - shift + count
    };
    reduce(&mut low[newest(0)], extension, CROSS[0], 22);
    reduce(extension, &low[newest(0)], CROSS[1], 22);
    reduce(&mut low[newest(0)], extension, CROSS[2], 22);
    reduce(extension, &low[newest(0)], CROSS[3], 22);
    for (shift, (outer, inner)) in FACTORS.into_iter().enumerate() {
        reduce(&mut low[newest(shift)], extension, outer, 23);
        reduce(extension, &low[newest(shift)], inner, 23);
        reduce(&mut low[newest(shift)], extension, outer, 23);
    }
    output.clear();
    output.reserve(2 * count);
    for (&extension, &low) in extension.iter().zip(&low) {
        output.extend([extension, low]);
    }
}
