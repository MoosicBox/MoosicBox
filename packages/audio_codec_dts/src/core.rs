//! The core substream and the lossy extensions: 6.1 (`XCH`), more channels (`XXCH`), higher
//! bit rate (`XBR`) and 96 kHz (`X96`).

use crate::{
    DtsError,
    bits::{BitReader, crc16},
    downmix,
    fixed::{clip24, mul},
    huffman::BOOKS,
    speakers::{self, Speakers},
    subband::{
        BANDS, BLOCK, Coding, MAX_SAMPLES, Packing, Samples, Side, Step, Subframe, WIDE_BANDS,
        check_sync, copy_joint, high_frequency_vector, lookup, read_codings, read_joint_scale,
        read_samples, read_scale, read_scale_book, read_sides, read_vectors, scale_vector_sample,
        subtract_mixed,
    },
    synthesis::{LFE_HISTORY, LfeFilter, Synthesis, Window, double_lfe, interpolate_lfe},
    tables,
};

/// The sync word of a core frame.
pub const SYNC: u32 = 0x7ffe_8001;
/// The sync word of a core frame inside an extension substream.
const SYNC_IN_SUBSTREAM: u32 = 0x02b0_9261;
const SYNC_XCH: u32 = 0x5a5a_5a5a;
const SYNC_XXCH: u32 = 0x4700_4a03;
const SYNC_X96: u32 = 0x1d95_f262;
const SYNC_XBR: u32 = 0x655e_315e;

/// Smallest core frame, in bytes.
pub const MIN_FRAME: usize = 96;

/// Most channels besides LFE, with extensions.
const MAX_CHANNELS: usize = 8;
const MAX_SUBFRAMES: usize = 16;

const SAMPLE_RATES: [u32; 16] = [
    0, 8_000, 16_000, 32_000, 0, 0, 11_025, 22_050, 44_100, 0, 0, 12_000, 24_000, 48_000, 0, 0,
];

/// The speakers of the core channels by `AMODE` (table 5-4), in coding order.
const ARRANGEMENTS: [&[u8]; 10] = {
    use speakers::{BACK_CENTER, CENTER, LEFT, LEFT_SURROUND, RIGHT, RIGHT_SURROUND};
    [
        &[CENTER],
        &[LEFT, RIGHT],
        &[LEFT, RIGHT],
        &[LEFT, RIGHT],
        &[LEFT, RIGHT],
        &[CENTER, LEFT, RIGHT],
        &[LEFT, RIGHT, BACK_CENTER],
        &[CENTER, LEFT, RIGHT, BACK_CENTER],
        &[LEFT, RIGHT, LEFT_SURROUND, RIGHT_SURROUND],
        &[CENTER, LEFT, RIGHT, LEFT_SURROUND, RIGHT_SURROUND],
    ]
};

/// `AMODE` of a stereo pair coded as sum and difference.
const SUM_DIFFERENCE: usize = 3;

/// The bit stream header of a core frame (table 5-1).
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreHeader {
    /// Samples per channel at the core rate.
    pub samples: usize,
    /// Size of the core frame in bytes.
    pub size: usize,
    /// The channel arrangement (`AMODE`).
    arrangement: usize,
    /// Sampling rate of the core.
    pub rate: u32,
    lossless_steps: bool,
    crc: bool,
    dynamic_range: bool,
    time_stamp: bool,
    extended: bool,
    sync_blocks: bool,
    /// LFE samples per subsubframe divided by two (`LFF`), or zero without LFE.
    lfe: usize,
    keep_prediction: bool,
    perfect_window: bool,
    /// Whether the surround channels carry an embedded 6.1 downmix (`ES`).
    surround_matrix: bool,
    /// Bits per sample of the source.
    pub resolution: u32,
    front_sum: bool,
    surround_sum: bool,
}

impl CoreHeader {
    /// Reads the header at the start of a core frame.
    ///
    /// # Errors
    ///
    /// * If the data does not start with the header of a core frame, or is cut off
    /// * If the header holds reserved or unsupported values
    pub fn parse(data: &[u8]) -> Result<Self, DtsError> {
        Self::read(&mut BitReader::new(data))
    }

    fn read(bits: &mut BitReader<'_>) -> Result<Self, DtsError> {
        if ![SYNC, SYNC_IN_SUBSTREAM].contains(&bits.read(32)?) {
            return Err(DtsError::NoSync);
        }
        // The frame type: the padding of termination frames is left to the caller.
        bits.skip(6)?;
        let crc = bits.flag()?;
        let blocks = bits.read_usize(7)? + 1;
        let size = bits.read_usize(14)? + 1;
        let arrangement = bits.read_usize(6)?;
        let rate = SAMPLE_RATES[bits.read_usize(4)?];
        let lossless_steps = bits.read(5)? == 0x1f;
        bits.skip(1)?;
        let dynamic_range = bits.flag()?;
        let time_stamp = bits.flag()?;
        // Auxiliary data and HDCD, then the type of extension: extensions are found by their
        // sync words.
        bits.skip(5)?;
        let extended = bits.flag()?;
        let sync_blocks = bits.flag()?;
        let lfe = bits.read_usize(2)?;
        let keep_prediction = bits.flag()?;
        if crc {
            bits.skip(16)?;
        }
        let perfect_window = bits.flag()?;
        bits.skip(6)?;
        let resolution = bits.read(3)?;
        let front_sum = bits.flag()?;
        let surround_sum = bits.flag()?;
        bits.skip(4)?;

        if blocks < 6 {
            return Err(DtsError::Invalid("block count"));
        }
        if blocks % BLOCK != 0 {
            return Err(DtsError::Unsupported("partial subsubframes"));
        }
        if size < MIN_FRAME {
            return Err(DtsError::Invalid("frame size"));
        }
        if rate == 0 {
            return Err(DtsError::Invalid("sampling rate"));
        }
        if arrangement >= ARRANGEMENTS.len() {
            return Err(DtsError::Unsupported("channel arrangement"));
        }
        if lfe == 3 {
            return Err(DtsError::Invalid("LFE flag"));
        }
        Ok(Self {
            samples: blocks * 32,
            size,
            arrangement,
            rate,
            lossless_steps,
            crc,
            dynamic_range,
            time_stamp,
            extended,
            sync_blocks,
            lfe,
            keep_prediction,
            perfect_window,
            surround_matrix: resolution & 1 != 0,
            resolution: match resolution {
                0 | 1 => 16,
                2 | 3 => 20,
                _ => 24,
            },
            front_sum,
            surround_sum,
        })
    }

    /// The speakers of the core channels, with LFE.
    #[must_use]
    pub fn speakers(&self) -> Speakers {
        let mut speakers = ARRANGEMENTS[self.arrangement]
            .iter()
            .fold(0, |mask, &speaker| mask | 1 << speaker);
        if self.lfe > 0 {
            speakers |= 1 << speakers::LFE;
        }
        speakers
    }
}

/// The channels an `XXCH` extension adds.
#[derive(Debug, Clone, Default)]
struct ExtraChannels {
    /// Speakers of the core channels in the full arrangement.
    core: Speakers,
    /// Speakers of the added channels.
    added: Speakers,
    /// Factor that undoes the scaling of the embedded downmix, in Q16.
    scale: Option<i32>,
    /// For each added channel, the factors in Q15 with which it was mixed into others.
    mixed: Vec<Vec<(u8, i32)>>,
}

/// The coding parameters of one channel in the 96 kHz extension (table 6-4).
#[derive(Debug, Clone, Copy, Default)]
struct WideCoding {
    bands: usize,
    joint_source: Option<usize>,
    scale_book: u8,
    allocation_book: usize,
    select: [u8; 10],
}

#[derive(Debug, Clone, Copy)]
struct WideSide {
    prediction: [Option<u16>; WIDE_BANDS],
    allocation: [u8; WIDE_BANDS],
    scales: [i32; WIDE_BANDS],
    joint_scales: [i32; WIDE_BANDS],
}

/// The decoded core of a frame in 24-bit fixed point.
#[derive(Debug, Default)]
pub struct CoreAudio {
    pub rate: u32,
    pub samples: usize,
    pub speakers: Speakers,
    /// One plane per speaker; those not in `speakers` are stale.
    pub planes: Vec<Vec<i32>>,
}

/// Decodes core frames and the lossy extensions.
#[derive(Debug)]
pub struct Core {
    header: Option<CoreHeader>,
    /// Channels coded in the core and its channel extension, without LFE.
    channels: usize,
    back_center: bool,
    extra: Option<ExtraChannels>,
    /// Channels of the 96 kHz extension, or zero without it.
    wide_channels: usize,
    codings: [Coding; MAX_CHANNELS],
    sides: Vec<[Side; MAX_CHANNELS]>,
    /// Subsubframes of each subframe.
    subframes: Vec<usize>,
    samples: Vec<Samples>,
    wide_samples: Vec<Samples>,
    lfe: Vec<i32>,
    lfe_count: usize,
    banks: Vec<Synthesis>,
    lfe_previous: i32,
    random: u32,
    audio: CoreAudio,
}

impl Default for Core {
    fn default() -> Self {
        Self::new()
    }
}

impl Core {
    pub fn new() -> Self {
        Self {
            header: None,
            channels: 0,
            back_center: false,
            extra: None,
            wide_channels: 0,
            codings: [Coding::default(); MAX_CHANNELS],
            sides: vec![[Side::default(); MAX_CHANNELS]; MAX_SUBFRAMES],
            subframes: Vec::with_capacity(MAX_SUBFRAMES),
            samples: vec![Samples::new(BANDS); MAX_CHANNELS],
            wide_samples: Vec::new(),
            lfe: vec![0; LFE_HISTORY + 2 * MAX_SAMPLES],
            lfe_count: 0,
            banks: vec![Synthesis::new(Window::Perfect32); MAX_CHANNELS],
            lfe_previous: 0,
            random: 1,
            audio: CoreAudio {
                planes: vec![Vec::new(); 32],
                ..CoreAudio::default()
            },
        }
    }

    /// The header of the frame decoded last.
    pub const fn header(&self) -> Option<&CoreHeader> {
        self.header.as_ref()
    }

    /// The frame as [`Self::synthesize`] left it.
    pub const fn audio(&self) -> &CoreAudio {
        &self.audio
    }

    /// Reads a core frame with the extensions it contains. The frame has no sound until
    /// [`Self::synthesize`].
    pub fn decode(&mut self, data: &[u8]) -> Result<(), DtsError> {
        self.header = None;
        self.back_center = false;
        self.extra = None;
        self.wide_channels = 0;
        let mut bits = BitReader::new(data);
        let header = CoreHeader::read(&mut bits)?;
        let frame = data.get(..header.size).ok_or(DtsError::Truncated)?;

        // The primary audio coding header.
        let subframes = bits.read_usize(4)? + 1;
        self.channels = bits.read_usize(3)? + 1;
        if self.channels != ARRANGEMENTS[header.arrangement].len() {
            return Err(DtsError::Invalid("channel count"));
        }
        read_codings(&mut bits, &mut self.codings, 0..self.channels, 0)?;
        if header.crc {
            bits.skip(16)?;
        }

        if !header.keep_prediction {
            for samples in &mut self.samples {
                samples.clear_history();
            }
        }
        for samples in &mut self.samples {
            samples.clear(0..BANDS);
        }
        let result = self.read_subframes(&mut bits, &header, subframes);
        if result.is_err() {
            // The history no longer fits what the encoder predicts from.
            self.reset_history();
        }
        result?;
        self.header = Some(header);
        for samples in &mut self.samples[..self.channels] {
            samples.save_history(header.samples / 32);
        }

        if header.time_stamp {
            bits.skip(32).ok();
        }
        if header.extended {
            self.find_extensions(frame, bits.position().div_ceil(32) * 4);
        }
        Ok(())
    }

    fn reset_history(&mut self) {
        for samples in &mut self.samples {
            samples.clear_history();
        }
        for samples in &mut self.wide_samples {
            samples.clear_history();
        }
    }

    fn read_subframes(
        &mut self,
        bits: &mut BitReader<'_>,
        header: &CoreHeader,
        subframes: usize,
    ) -> Result<(), DtsError> {
        let blocks = header.samples / 32 / BLOCK;
        let range = 0..self.channels;
        self.subframes.clear();
        self.lfe
            .copy_within(self.lfe_count..self.lfe_count + LFE_HISTORY, 0);
        self.lfe_count = 0;
        let mut start = 0;
        for index in 0..subframes {
            let count = bits.read_usize(2)? + 1;
            // Partial subsubframes exist only in termination frames.
            bits.skip(3)?;
            if start + count > blocks {
                return Err(DtsError::Invalid("subframe count"));
            }
            let sides = &mut self.sides[index];
            read_sides(bits, &self.codings, sides, range.clone(), count)?;
            if header.dynamic_range {
                bits.skip(8)?;
            }
            if header.crc {
                bits.skip(16)?;
            }
            let subframe = Subframe {
                start: start * BLOCK,
                blocks: count,
                sync_blocks: header.sync_blocks,
                steps: header.steps(),
            };
            let (codings, samples) = (&self.codings, &mut self.samples);
            read_vectors(bits, codings, sides, samples, range.clone(), subframe)?;
            if header.lfe > 0 {
                let count = 2 * header.lfe * count;
                let out = &mut self.lfe[LFE_HISTORY + self.lfe_count..][..count];
                for sample in &mut *out {
                    *sample = bits.read_signed(8)?;
                }
                #[allow(clippy::cast_possible_wrap)]
                let index = bits.read(8)? as i32;
                // The quantizer step of 0.035.
                let scale = mul(4_697_620, lookup(&tables::SCALE_7BIT, index)?, 23);
                for sample in out {
                    *sample = clip24((i64::from(*sample) * i64::from(scale)) >> 4);
                }
                self.lfe_count += count;
            }
            read_samples(bits, codings, sides, samples, range.clone(), subframe)?;
            self.subframes.push(count);
            start += count;
        }
        if start != blocks {
            return Err(DtsError::Invalid("subframe count"));
        }
        Ok(())
    }

    /// Looks for the extensions at the end of a core frame, whose sync words are aligned to
    /// 32 bits. A damaged extension costs only what it adds.
    fn find_extensions(&mut self, frame: &[u8], start: usize) {
        for offset in (start..frame.len().saturating_sub(7)).step_by(4) {
            let data = &frame[offset..];
            let word = |at: usize| {
                u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
            };
            let (name, result) = match word(0) {
                // The sync words can occur in other data, so the sizes have to fit as well.
                SYNC_XCH
                    if {
                        let size = (word(4) >> 22) as usize;
                        [size, size + 1].contains(&data.len()) && word(4) >> 15 & 0x7f == 0x08
                    } =>
                {
                    ("XCH", self.read_back_center(data))
                }
                SYNC_X96 if (word(4) >> 20) as usize + 1 == data.len() => {
                    ("X96", self.read_wide(data, false))
                }
                SYNC_XXCH if header_is_intact(data) => ("XXCH", self.read_extra_channels(data)),
                _ => continue,
            };
            if let Err(error) = result {
                log::warn!("Ignoring a damaged {name} extension: {error}");
            }
            return;
        }
    }

    /// Reads the lossy extensions from an extension substream.
    pub fn decode_extensions(
        &mut self,
        extra: Option<&[u8]>,
        residual: Option<&[u8]>,
        wide: Option<&[u8]>,
    ) {
        type Read = fn(&mut Core, &[u8]) -> Result<(), DtsError>;
        let extensions: [(&str, Option<&[u8]>, Read); 3] = [
            ("XXCH", extra, Self::read_extra_channels),
            ("XBR", residual, Self::read_residual),
            ("X96", wide, |core, data| core.read_wide(data, true)),
        ];
        for (name, data, read) in extensions {
            let Some(data) = data else { continue };
            let result = if header_is_intact(data) {
                read(self, data)
            } else {
                Err(DtsError::Invalid("extension header"))
            };
            if let Err(error) = result {
                log::warn!("Ignoring a damaged {name} extension: {error}");
            }
        }
    }

    /// Reads the subframes of channels that are coded like the core.
    fn read_added_subframes(
        &mut self,
        bits: &mut BitReader<'_>,
        range: std::ops::Range<usize>,
    ) -> Result<(), DtsError> {
        let header = self.header.ok_or(DtsError::Invalid("missing core"))?;
        let mut start = 0;
        for (index, &blocks) in self.subframes.iter().enumerate() {
            let sides = &mut self.sides[index];
            read_sides(bits, &self.codings, sides, range.clone(), blocks)?;
            if header.crc {
                bits.skip(16)?;
            }
            let subframe = Subframe {
                start,
                blocks,
                sync_blocks: header.sync_blocks,
                steps: header.steps(),
            };
            let (codings, samples) = (&self.codings, &mut self.samples);
            read_vectors(bits, codings, sides, samples, range.clone(), subframe)?;
            read_samples(bits, codings, sides, samples, range.clone(), subframe)?;
            start += blocks * BLOCK;
        }
        for samples in &mut self.samples[range] {
            samples.save_history(start);
        }
        Ok(())
    }

    /// Reads the back center channel of a 6.1 stream (clause 6.4).
    fn read_back_center(&mut self, data: &[u8]) -> Result<(), DtsError> {
        let header = self.header.ok_or(DtsError::Invalid("missing core"))?;
        let base = self.channels;
        if header.speakers() & (1 << speakers::BACK_CENTER) != 0 || base >= MAX_CHANNELS {
            return Err(DtsError::Invalid("back center channel"));
        }
        let mut bits = BitReader::new(data);
        bits.skip(32 + 10 + 4)?;
        if bits.read(3)? != 0 {
            return Err(DtsError::Invalid("channel count"));
        }
        read_codings(&mut bits, &mut self.codings, base..base + 1, 0)?;
        if header.crc {
            bits.skip(16)?;
        }
        self.read_added_subframes(&mut bits, base..base + 1)?;
        self.channels += 1;
        self.back_center = true;
        Ok(())
    }

    /// Reads channels beyond the core's (clause 6.5).
    fn read_extra_channels(&mut self, data: &[u8]) -> Result<(), DtsError> {
        let mut bits = BitReader::new(data);
        if bits.read(32)? != SYNC_XXCH {
            return Err(DtsError::NoSync);
        }
        let base = self.channels;
        if self.back_center || self.extra.is_some() {
            return Err(DtsError::Invalid("repeated channel extension"));
        }
        let header_size = bits.read_usize(6)? + 1;
        let set_crc = bits.flag()?;
        let mask_bits = bits.read(5)? + 1;
        if mask_bits <= u32::from(speakers::BACK_CENTER) {
            return Err(DtsError::Invalid("speaker mask size"));
        }
        if bits.read(2)? != 0 {
            return Err(DtsError::Unsupported("more than one added channel set"));
        }
        let set_size = bits.read_usize(14)? + 1;
        let core = bits.read(mask_bits)?;
        bits.seek(header_size * 8)?;

        let set = data
            .get(header_size..header_size + set_size)
            .ok_or(DtsError::Truncated)?;
        let mut bits = BitReader::new(set);
        let set_header = bits.read_usize(7)? + 1;
        if set_crc
            && set
                .get(..set_header)
                .is_none_or(|header| crc16(header) != 0)
        {
            return Err(DtsError::Invalid("channel set header"));
        }
        let count = bits.read_usize(3)? + 1;
        if base + count > MAX_CHANNELS {
            return Err(DtsError::Unsupported("more than eight coded channels"));
        }
        let shift = u32::from(speakers::BACK_CENTER);
        let added = bits.read(mask_bits - shift)? << shift;
        if added.count_ones() as usize != count || added & core != 0 {
            return Err(DtsError::Invalid("speaker mask"));
        }
        let mut extra = ExtraChannels {
            core,
            added,
            scale: None,
            mixed: Vec::new(),
        };
        if bits.flag()? {
            let embedded = bits.flag()?;
            let scale = downmix::read_inverse_scale(&mut bits)?;
            let mut masks = [0; MAX_CHANNELS];
            for mask in &mut masks[..count] {
                *mask = bits.read(mask_bits)?;
                if *mask & !core != 0 {
                    return Err(DtsError::Invalid("downmix mask"));
                }
            }
            for &mask in &masks[..count] {
                let mut factors = Vec::with_capacity(mask.count_ones() as usize);
                for speaker in speakers::iter(mask) {
                    factors.push((speaker, downmix::read_factor(&mut bits)?));
                }
                if embedded {
                    extra.mixed.push(factors);
                }
            }
            if embedded {
                extra.scale = Some(scale);
            }
        }
        // Encoders count joint coding sources from the last core channel.
        read_codings(&mut bits, &mut self.codings, base..base + count, base - 1)?;
        bits.seek(set_header * 8)?;
        self.read_added_subframes(&mut bits, base..base + count)?;
        self.channels += count;
        self.extra = Some(extra);
        Ok(())
    }

    /// Reads the residual of the bit rate extension and adds it to the subbands (clause 6.3).
    fn read_residual(&mut self, data: &[u8]) -> Result<(), DtsError> {
        let header = self.header.ok_or(DtsError::Invalid("missing core"))?;
        let mut bits = BitReader::new(data);
        if bits.read(32)? != SYNC_XBR {
            return Err(DtsError::NoSync);
        }
        let header_size = bits.read_usize(6)? + 1;
        let sets = bits.read_usize(2)? + 1;
        let mut sizes = [0; 4];
        for size in &mut sizes[..sets] {
            *size = bits.read_usize(14)? + 1;
        }
        let transitions = bits.flag()?;
        let mut channels = [0; 4];
        let mut bands = [[0; 8]; 4];
        for (count, bands) in channels.iter_mut().zip(&mut bands).take(sets) {
            *count = bits.read_usize(3)? + 1;
            let width = bits.read(2)? + 5;
            for bands in &mut bands[..*count] {
                *bands = bits.read_usize(width)? + 1;
                if *bands > BANDS {
                    return Err(DtsError::Unsupported("residual above the core bands"));
                }
            }
        }

        let mut offset = header_size;
        let mut base = 0;
        for set in 0..sets {
            let end = offset + sizes[set];
            if base + channels[set] <= self.channels {
                let data = data.get(offset..end).ok_or(DtsError::Truncated)?;
                let mut bits = BitReader::new(data);
                let mut start = 0;
                for index in 0..self.subframes.len() {
                    self.read_residual_subframe(
                        &mut bits,
                        index,
                        base,
                        &bands[set][..channels[set]],
                        start,
                        transitions,
                        header.sync_blocks,
                    )?;
                    start += self.subframes[index] * BLOCK;
                }
            }
            offset = end;
            base += channels[set];
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn read_residual_subframe(
        &mut self,
        bits: &mut BitReader<'_>,
        index: usize,
        base: usize,
        bands: &[usize],
        start: usize,
        transitions: bool,
        sync_blocks: bool,
    ) -> Result<(), DtsError> {
        let mut widths = [0; 8];
        let mut allocations = [[0_u8; BANDS]; 8];
        let mut scales = [[[0; 2]; BANDS]; 8];
        for width in &mut widths[..bands.len()] {
            *width = bits.read(2)? + 2;
        }
        for (channel, &bands) in bands.iter().enumerate() {
            for allocation in &mut allocations[channel][..bands] {
                #[allow(clippy::cast_possible_truncation)]
                let value = bits.read(widths[channel])? as u8;
                if value > 26 {
                    return Err(DtsError::Invalid("bit allocation"));
                }
                *allocation = value;
            }
        }
        for width in &mut widths[..bands.len()] {
            *width = bits.read(3)?;
            if *width == 0 {
                return Err(DtsError::Invalid("scale factor size"));
            }
        }
        let transition = |side: &[Side; MAX_CHANNELS], channel: usize, band: usize| {
            if transitions {
                usize::from(side[base + channel].transition[band])
            } else {
                0
            }
        };
        let sides = &self.sides[index];
        for (channel, &bands) in bands.iter().enumerate() {
            let table: &[u32] = if self.codings[base + channel].scale_book == 6 {
                &tables::SCALE_7BIT
            } else {
                &tables::SCALE_6BIT
            };
            for band in 0..bands {
                if allocations[channel][band] > 0 {
                    let count = 1 + usize::from(transition(sides, channel, band) > 0);
                    for scale in &mut scales[channel][band][..count] {
                        #[allow(clippy::cast_possible_wrap)]
                        let index = bits.read(widths[channel])? as i32;
                        *scale = lookup(table, index)?;
                    }
                }
            }
        }
        let blocks = self.subframes[index];
        for block in 0..blocks {
            for (channel, &bands) in bands.iter().enumerate() {
                for band in 0..bands {
                    let allocation = allocations[channel][band];
                    if allocation == 0 {
                        continue;
                    }
                    let change = transition(sides, channel, band);
                    let scale = scales[channel][band][usize::from(change != 0 && block >= change)];
                    let step = Step::new(tables::STEP_LOSSLESS[usize::from(allocation)], scale);
                    let indices = Packing::plain(allocation).read(bits)?;
                    let out =
                        &mut self.samples[base + channel].band_mut(band)[start + block * BLOCK..];
                    for (out, index) in out.iter_mut().zip(indices) {
                        *out += step.scale(index);
                    }
                }
            }
            if sync_blocks || block == blocks - 1 {
                check_sync(bits)?;
            }
        }
        Ok(())
    }

    /// Reads the 96 kHz extension, from the core frame or an extension substream (clause 6.2).
    fn read_wide(&mut self, data: &[u8], substream: bool) -> Result<(), DtsError> {
        let header = self.header.ok_or(DtsError::Invalid("missing core"))?;
        let mut bits = BitReader::new(data);
        if bits.read(32)? != SYNC_X96 {
            return Err(DtsError::NoSync);
        }
        if self.wide_samples.is_empty() {
            self.wide_samples = vec![Samples::new(WIDE_BANDS); MAX_CHANNELS];
        }
        for samples in &mut self.wide_samples {
            if !header.keep_prediction {
                samples.clear_history();
            }
            samples.clear(0..WIDE_BANDS);
        }
        let result = if substream {
            self.read_wide_sets(data, &mut bits, &header)
        } else {
            bits.skip(12)?;
            let revision = bits.read(4)?;
            self.read_wide_set(&mut bits, &header, revision, 0..self.channels, None)
                .map(|()| self.channels)
        };
        if result.is_err() {
            for samples in &mut self.wide_samples {
                samples.clear_history();
            }
        }
        self.wide_channels = result?;
        for samples in &mut self.wide_samples {
            samples.save_history(header.samples / 32);
        }
        Ok(())
    }

    fn read_wide_sets(
        &mut self,
        data: &[u8],
        bits: &mut BitReader<'_>,
        header: &CoreHeader,
    ) -> Result<usize, DtsError> {
        let header_size = bits.read_usize(6)? + 1;
        let revision = bits.read(4)?;
        let set_crc = bits.flag()?;
        let sets = bits.read_usize(2)? + 1;
        let mut sizes = [0; 4];
        let mut channels = [0; 4];
        for size in &mut sizes[..sets] {
            *size = bits.read_usize(12)? + 1;
        }
        for count in &mut channels[..sets] {
            *count = bits.read_usize(3)? + 1;
        }
        let mut offset = header_size;
        let mut base = 0;
        for set in 0..sets {
            let end = offset + sizes[set];
            if base + channels[set] <= self.channels {
                let set_data = data.get(offset..end).ok_or(DtsError::Truncated)?;
                let mut bits = BitReader::new(set_data);
                let size = bits.read_usize(7)? + 1;
                if set_crc && set_data.get(..size).is_none_or(|header| crc16(header) != 0) {
                    return Err(DtsError::Invalid("channel set header"));
                }
                let range = base..base + channels[set];
                self.read_wide_set(&mut bits, header, revision, range, Some(size * 8))?;
                base += channels[set];
            }
            offset = end;
        }
        Ok(base)
    }

    #[allow(clippy::cast_possible_truncation)]
    fn read_wide_set(
        &mut self,
        bits: &mut BitReader<'_>,
        header: &CoreHeader,
        revision: u32,
        range: std::ops::Range<usize>,
        header_end: Option<usize>,
    ) -> Result<(), DtsError> {
        if !(1..=8).contains(&revision) {
            return Err(DtsError::Unsupported("96 kHz extension revision"));
        }
        let fine = bits.flag()?;
        let first_band = if revision < 8 {
            let band = bits.read_usize(5)?;
            if band > 27 {
                return Err(DtsError::Invalid("first subband"));
            }
            band
        } else {
            BANDS
        };
        let mut codings = [WideCoding::default(); MAX_CHANNELS];
        let set = &mut codings[range.clone()];
        for coding in &mut *set {
            coding.bands = bits.read_usize(6)? + 1;
            if coding.bands < BANDS {
                return Err(DtsError::Invalid("subband count"));
            }
        }
        for coding in &mut *set {
            // Encoders count the sources of later sets from the channel before.
            let first = range.start.saturating_sub(1);
            coding.joint_source = bits
                .read_usize(3)?
                .checked_sub(1)
                .map(|source| first + source);
            if coding
                .joint_source
                .is_some_and(|source| !range.contains(&source))
            {
                return Err(DtsError::Invalid("joint coding source"));
            }
        }
        for coding in &mut *set {
            coding.scale_book = read_scale_book(bits, 5)?;
        }
        for coding in &mut *set {
            coding.allocation_book = bits.read_usize(3)?;
        }
        for n in 0..if fine { 10 } else { 6 } {
            for coding in &mut *set {
                coding.select[n] = bits.read(match n {
                    0 => 1,
                    1..5 => 2,
                    _ => 3,
                })? as u8;
            }
        }
        if let Some(end) = header_end {
            bits.seek(end)?;
        } else if header.crc {
            bits.skip(16)?;
        }
        let mut start = 0;
        for index in 0..self.subframes.len() {
            let blocks = self.subframes[index];
            let subframe = Subframe {
                start,
                blocks,
                sync_blocks: header.sync_blocks,
                steps: header.steps(),
            };
            let sides =
                read_wide_sides(bits, &codings, range.clone(), first_band, fine, header.crc)?;
            self.read_wide_samples(bits, &codings, &sides, range.clone(), first_band, subframe)?;
            start += blocks * BLOCK;
        }
        Ok(())
    }

    fn read_wide_samples(
        &mut self,
        bits: &mut BitReader<'_>,
        codings: &[WideCoding; MAX_CHANNELS],
        sides: &[WideSide],
        range: std::ops::Range<usize>,
        first_band: usize,
        subframe: Subframe,
    ) -> Result<(), DtsError> {
        let Subframe {
            start,
            blocks,
            sync_blocks,
            steps,
        } = subframe;
        let span = start..start + blocks * BLOCK;
        for channel in range.clone() {
            let side = &sides[channel - range.start];
            for band in first_band..codings[channel].bands {
                let scale = side.scales[band];
                let out = &mut self.wide_samples[channel].band_mut(band)[span.clone()];
                match side.allocation[band] {
                    // Noise takes the place of bands that got no bits.
                    0 => {
                        for out in out {
                            *out = noise(&mut self.random, scale);
                        }
                    }
                    1 => {
                        for out in out.chunks_mut(2 * BLOCK) {
                            for (out, element) in
                                out.iter_mut().zip(high_frequency_vector(bits.read(10)?))
                            {
                                *out = scale_vector_sample(element, scale);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for block in 0..blocks {
            for channel in range.clone() {
                let side = &sides[channel - range.start];
                for band in first_band..codings[channel].bands {
                    let allocation = side.allocation[band];
                    if allocation < 2 {
                        continue;
                    }
                    let quantizer = allocation - 1;
                    let select = codings[channel].select.get(usize::from(quantizer) - 1);
                    let packing = Packing::select(quantizer, select.copied().unwrap_or_default());
                    let indices = packing.read(bits)?;
                    let step = Step::new(steps[usize::from(quantizer)], side.scales[band]);
                    let out =
                        &mut self.wide_samples[channel].band_mut(band)[start + block * BLOCK..];
                    for (out, index) in out.iter_mut().zip(indices) {
                        *out = step.scale(index);
                    }
                }
            }
            if sync_blocks || block == blocks - 1 {
                check_sync(bits)?;
            }
        }
        for channel in range.clone() {
            let prediction = &sides[channel - range.start].prediction;
            for (band, prediction) in prediction.iter().enumerate() {
                if let Some(index) = *prediction {
                    self.wide_samples[channel].predict(band, index, span.clone());
                }
            }
        }
        for channel in range.clone() {
            if let Some(source) = codings[channel].joint_source {
                let scales = &sides[channel - range.start].joint_scales;
                let bands = codings[channel].bands..codings[source].bands;
                let samples = &mut self.wide_samples;
                copy_joint(samples, source, channel, bands, span.clone(), scales);
            }
        }
        Ok(())
    }

    /// The speaker a coded channel belongs to.
    fn speaker(&self, header: &CoreHeader, channel: usize) -> Option<u8> {
        let arrangement = ARRANGEMENTS[header.arrangement];
        if let Some(&speaker) = arrangement.get(channel) {
            let Some(extra) = &self.extra else {
                return Some(speaker);
            };
            // The core's surround channels can be the side channels of a larger arrangement.
            let side = match speaker {
                speakers::LEFT_SURROUND => speakers::LEFT_SIDE,
                speakers::RIGHT_SURROUND => speakers::RIGHT_SIDE,
                other => other,
            };
            return [speaker, side]
                .into_iter()
                .find(|speaker| extra.core & (1 << speaker) != 0);
        }
        if self.back_center {
            return Some(speakers::BACK_CENTER);
        }
        speakers::iter(self.extra.as_ref()?.added).nth(channel - arrangement.len())
    }

    /// Runs the filter banks over the frame read last. With `wide`, the result has twice the
    /// core's sampling rate even without a 96 kHz extension, as lossless streams above 48 kHz
    /// need it. With `lossless`, the result is the one that lossless extensions build on.
    pub fn synthesize(&mut self, wide: bool, lossless: bool) -> Result<&CoreAudio, DtsError> {
        let header = self.header.ok_or(DtsError::Invalid("missing core"))?;
        let wide = wide || (!lossless && self.wide_channels > 0);
        let window = match (wide, header.perfect_window) {
            (true, _) => Window::Wide64,
            (false, true) => Window::Perfect32,
            (false, false) => Window::NonPerfect32,
        };
        let bands = window.bands();
        let count = header.samples / 32;
        self.audio.samples = count * bands;
        self.audio.rate = header.rate * if wide { 2 } else { 1 };
        self.audio.speakers = 0;

        for channel in 0..self.channels {
            let Some(speaker) = self.speaker(&header, channel) else {
                return Err(DtsError::Invalid("speaker mask"));
            };
            // Lossless streams code the difference to the core without its extension.
            let extension = (!lossless && channel < self.wide_channels)
                .then(|| self.wide_samples.get(channel))
                .flatten();
            let samples = &self.samples[channel];
            let bank = &mut self.banks[channel];
            bank.set_window(window);
            let plane = &mut self.audio.planes[usize::from(speaker)];
            plane.resize(count * bands, 0);
            let mut input = [0; WIDE_BANDS];
            for (n, output) in plane.chunks_exact_mut(bands).enumerate() {
                for (band, input) in input.iter_mut().enumerate().take(bands) {
                    let core = if band < BANDS {
                        samples.band(band)[n]
                    } else {
                        0
                    };
                    *input = core + extension.map_or(0, |samples| samples.band(band)[n]);
                }
                bank.process(&input[..bands], output);
            }
            self.audio.speakers |= 1 << speaker;
        }

        if header.lfe > 0 {
            let filter = match (header.lfe, lossless) {
                (1, _) => LfeFilter::By128,
                (_, true) => LfeFilter::Lossless64,
                (_, false) => LfeFilter::By64,
            };
            let plane = &mut self.audio.planes[usize::from(speakers::LFE)];
            if wide {
                let mut narrow = vec![0; header.samples];
                interpolate_lfe(&self.lfe, filter, &mut narrow);
                plane.resize(2 * header.samples, 0);
                double_lfe(&narrow, &mut self.lfe_previous, plane);
            } else {
                self.lfe_previous = 0;
                plane.resize(header.samples, 0);
                interpolate_lfe(&self.lfe, filter, plane);
            }
            self.audio.speakers |= 1 << speakers::LFE;
        }
        // Lossless streams code the difference to the channels as they are.
        if !lossless {
            self.undo_mixing(&header);
        }
        Ok(&self.audio)
    }

    fn undo_mixing(&mut self, header: &CoreHeader) {
        let planes = &mut self.audio.planes;
        if self.back_center {
            // The back center channel is mixed into the surround channels at -3 dB.
            if header.surround_matrix && self.audio.speakers & (1 << speakers::LEFT_SURROUND) != 0 {
                for speaker in [speakers::LEFT_SURROUND, speakers::RIGHT_SURROUND] {
                    let (target, source) = pair(planes, speaker, speakers::BACK_CENTER);
                    subtract_mixed(target, source, 5_931_520, 23);
                }
            }
        } else if let Some(extra) = &self.extra {
            let Some(scale) = extra.scale else { return };
            for speaker in speakers::iter(extra.core & self.audio.speakers) {
                for sample in &mut planes[usize::from(speaker)] {
                    *sample = mul(*sample, scale, 16);
                }
            }
            for (source, factors) in speakers::iter(extra.added).zip(&extra.mixed) {
                for &(speaker, factor) in factors {
                    if factor != 0 && self.audio.speakers & (1 << speaker) != 0 {
                        let (target, source) = pair(planes, speaker, source);
                        subtract_mixed(target, source, mul(factor, scale, 16), 15);
                    }
                }
            }
        } else {
            use speakers::{LEFT, LEFT_SURROUND, RIGHT, RIGHT_SURROUND};
            if header.arrangement == SUM_DIFFERENCE || (header.front_sum && header.arrangement > 0)
            {
                undo_sum(planes, LEFT, RIGHT);
            }
            if header.surround_sum && header.arrangement >= 8 {
                undo_sum(planes, LEFT_SURROUND, RIGHT_SURROUND);
            }
        }
    }
}

impl CoreHeader {
    const fn steps(&self) -> &'static [u32; 32] {
        if self.lossless_steps {
            &tables::STEP_LOSSLESS
        } else {
            &tables::STEP_LOSSY
        }
    }
}

fn read_wide_sides(
    bits: &mut BitReader<'_>,
    codings: &[WideCoding; MAX_CHANNELS],
    range: std::ops::Range<usize>,
    first_band: usize,
    fine: bool,
    crc: bool,
) -> Result<Vec<WideSide>, DtsError> {
    let codings = &codings[range.clone()];
    let mut sides = vec![
        WideSide {
            prediction: [None; WIDE_BANDS],
            allocation: [0; WIDE_BANDS],
            scales: [0; WIDE_BANDS],
            joint_scales: [0; WIDE_BANDS],
        };
        codings.len()
    ];
    for (coding, side) in codings.iter().zip(&mut sides) {
        for prediction in &mut side.prediction[first_band..coding.bands] {
            *prediction = bits.flag()?.then_some(0);
        }
    }
    for side in &mut sides {
        for index in side.prediction.iter_mut().flatten() {
            #[allow(clippy::cast_possible_truncation)]
            let value = bits.read(12)? as u16;
            *index = value;
        }
    }
    let books = &BOOKS.samples[if fine { 7 } else { 5 }];
    let limit = if fine { 15 } else { 7 };
    for (coding, side) in codings.iter().zip(&mut sides) {
        let mut value = 0;
        for allocation in &mut side.allocation[first_band..coding.bands] {
            if let Some(book) = books.get(coding.allocation_book) {
                value += book.read(bits)?;
            } else {
                #[allow(clippy::cast_possible_wrap)]
                let plain = bits.read(if fine { 4 } else { 3 })? as i32;
                value = plain;
            }
            *allocation = u8::try_from(value)
                .ok()
                .filter(|&value| value <= limit)
                .ok_or(DtsError::Invalid("bit allocation"))?;
        }
    }
    for (coding, side) in codings.iter().zip(&mut sides) {
        let mut index = 0;
        for scale in &mut side.scales[first_band..coding.bands] {
            *scale = read_scale(bits, coding.scale_book, &mut index)?;
        }
    }
    let mut joint_books = [0; MAX_CHANNELS];
    for (coding, book) in codings.iter().zip(&mut joint_books) {
        if coding.joint_source.is_some() {
            *book = read_scale_book(bits, 5)?;
        }
    }
    for ((coding, side), book) in codings.iter().zip(&mut sides).zip(joint_books) {
        if let Some(source) = coding.joint_source {
            let bands = coding.bands..codings[source - range.start].bands;
            for scale in side.joint_scales.get_mut(bands).unwrap_or_default() {
                *scale = read_joint_scale(bits, book)?;
            }
        }
    }
    if crc {
        bits.skip(16)?;
    }
    Ok(sides)
}

/// Evenly distributed noise in ±scale/2.
#[allow(clippy::cast_possible_truncation)]
fn noise(state: &mut u32, scale: i32) -> i32 {
    *state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
    let value = i64::from(*state & 0x7fff_ffff) - 0x4000_0000;
    ((value * i64::from(scale)) >> 31) as i32
}

/// Whether the header of an extension, whose size follows its sync word in six bits, passes its
/// check.
fn header_is_intact(data: &[u8]) -> bool {
    data.get(4)
        .and_then(|&size| data.get(..usize::from(size >> 2) + 1))
        .is_some_and(|header| header.len() > 6 && crc16(&header[4..]) == 0)
}

/// Two different planes at once.
fn pair(planes: &mut [Vec<i32>], target: u8, source: u8) -> (&mut [i32], &[i32]) {
    let (target, source) = (usize::from(target), usize::from(source));
    if target < source {
        let (low, high) = planes.split_at_mut(source);
        (&mut low[target], &high[0])
    } else {
        let (low, high) = planes.split_at_mut(target);
        (&mut high[0], &low[source])
    }
}

fn undo_sum(planes: &mut [Vec<i32>], left: u8, right: u8) {
    let (low, high) = planes.split_at_mut(usize::from(right));
    for (left, right) in low[usize::from(left)].iter_mut().zip(&mut high[0]) {
        (*left, *right) = (*left + *right, *left - *right);
    }
}
