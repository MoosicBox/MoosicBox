//! What a syncframe says about itself: `syncinfo` and `bsi` (clauses 4.3.1 and 4.3.2, and
//! E.1.2.1 and E.1.2.2 for E-AC-3).

use moosicbox_audio_pipeline::{
    ErrorKind, PipelineError, Result,
    models::{ChannelLayout, SampleFormat, StreamSpec},
};

use crate::{
    bits::BitReader,
    corrupt,
    speakers::{self, Speaker},
    syncframe::{AUDIBLE, LFE},
    tables::BIT_RATES,
    transform::BLOCK,
};

/// Frames per channel in an AC-3 syncframe, and the most in an E-AC-3 one.
pub const FRAMES: u32 = 1_536;

/// What a syncframe is part of. A stream can hold several programmes, and a programme more
/// channels than fit into one syncframe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Substream {
    /// A programme of up to 5.1 channels, by its number. 0 is the main one, and the only one
    /// in AC-3.
    Independent(u8),
    /// More channels, or better ones, for the independent substream before it.
    Dependent(u8),
}

/// How loud the channels are that a down-mix to stereo has no place for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixLevels {
    pub center: f64,
    pub surround: f64,
}

impl MixLevels {
    /// -3 dB for all.
    pub const HALF_POWER: Self = Self {
        center: 0.707,
        surround: 0.707,
    };
}

/// The header of an AC-3 or E-AC-3 syncframe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ac3Header {
    /// Frames per second: 48000, 44100, or 32000.
    pub sample_rate: u32,
    /// Bits per second.
    pub bit_rate: u32,
    /// The syncframe's length in bytes, this header included.
    pub frame_size: usize,
    /// Frames per channel: [`FRAMES`], or in E-AC-3 also 256, 512, or 768.
    pub frames: u32,
    /// What the syncframe is part of.
    pub substream: Substream,
    /// The kind of service (`bsmod`): 0 is a complete main programme.
    pub service: u8,
    /// The speakers, in the order of decoded audio. Two independent programmes (1+1) count
    /// as stereo.
    pub channels: ChannelLayout,
    /// Whether the two channels are independent programmes.
    pub dual_mono: bool,
    /// The level the programme's maker gives the centre channel in a stereo down-mix; -3 dB
    /// for E-AC-3 that does not say.
    pub center_mix_level: f64,
    /// The level the programme's maker gives the surround channels in a stereo down-mix; -3 dB
    /// for E-AC-3 that does not say.
    pub surround_mix_level: f64,
    /// How far dialogue is below full scale, in dB (1 to 31).
    pub dialogue_level: u8,
    /// `fscod`.
    pub(crate) rate_code: usize,
    /// `acmod`.
    pub(crate) coding_mode: u8,
    /// `lfeon`.
    pub(crate) lfe: bool,
    /// Whether the syntax is that of E-AC-3.
    pub(crate) enhanced: bool,
    /// `strmtyp`.
    pub(crate) stream_type: u8,
    /// `chanmap`.
    pub(crate) map: Option<u16>,
    /// The levels for a matrix down-mix.
    pub(crate) matrix_levels: MixLevels,
    /// The level of the LFE channel in stereo down-mixes, if it has a part in them.
    pub(crate) lfe_mix_level: Option<f64>,
}

impl Ac3Header {
    /// Bytes that are enough to tell a syncframe's length, by any version's syntax.
    pub const MIN_LEN: usize = 6;

    /// Reads the header at the start of `data`.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Decode`] if no valid syncframe starts there
    /// * [`ErrorKind::Unsupported`] if it belongs to a later version, or to E-AC-3 at half a
    ///   sample rate
    pub fn parse(data: &[u8]) -> Result<Self> {
        Self::read(&mut BitReader::new(data))
    }

    /// Reads the header, leaving `bits` at the first audio block.
    pub(crate) fn read(bits: &mut BitReader<'_>) -> Result<Self> {
        if bits.read(16)? != 0x0b77 {
            return Err(corrupt("no AC-3 sync word"));
        }
        let mut ahead = bits.clone();
        ahead.skip(24)?;
        match ahead.read(5)? {
            0..=8 => Self::read_original(bits),
            11..=16 => Self::read_enhanced(bits),
            // These have another syntax after their version.
            version => Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!("AC-3 version {version} is not supported"),
            )),
        }
    }

    /// Reads the rest of an AC-3 header.
    fn read_original(bits: &mut BitReader<'_>) -> Result<Self> {
        // crc1
        bits.skip(16)?;
        let rate_code = bits.index(2)?;
        let size_code = bits.index(6)?;
        // bsid
        bits.skip(5)?;
        let kbps = u32::from(
            *BIT_RATES
                .get(size_code / 2)
                .ok_or_else(|| corrupt("a reserved AC-3 frame size"))?,
        );
        let (sample_rate, words) = match rate_code {
            0 => (48_000, kbps * 2),
            1 => (44_100, kbps * 320 / 147 + u32::from(size_code % 2 == 1)),
            2 => (32_000, kbps * 3),
            _ => return Err(corrupt("a reserved AC-3 sample rate")),
        };

        let service = bits.read_u8(3)?;
        let coding_mode = bits.read_u8(3)?;
        let center_mix_level = if coding_mode & 1 == 1 && coding_mode != 1 {
            [0.707, 0.595, 0.5, 0.595][bits.index(2)?]
        } else {
            0.707
        };
        let surround_mix_level = if coding_mode & 4 == 0 {
            0.707
        } else {
            [0.707, 0.5, 0.0, 0.5][bits.index(2)?]
        };
        if coding_mode == 2 {
            // dsurmod
            bits.skip(2)?;
        }
        let lfe = bits.flag()?;
        let dialogue_level = programme(bits)?;
        if coding_mode == 0 {
            programme(bits)?;
        }
        // copyrightb, origbs
        bits.skip(2)?;
        for _ in 0..2 {
            // timecod1, timecod2
            if bits.flag()? {
                bits.skip(14)?;
            }
        }
        if bits.flag()? {
            // addbsi
            let length = bits.index(6)? + 1;
            bits.skip(length * 8)?;
        }

        let mut header = Self {
            sample_rate,
            bit_rate: kbps * 1_000,
            frame_size: words as usize * 2,
            frames: FRAMES,
            substream: Substream::Independent(0),
            service,
            channels: ChannelLayout::Mono,
            dual_mono: coding_mode == 0,
            center_mix_level,
            surround_mix_level,
            dialogue_level,
            rate_code,
            coding_mode,
            lfe,
            enhanced: false,
            stream_type: 0,
            map: None,
            matrix_levels: MixLevels::HALF_POWER,
            lfe_mix_level: None,
        };
        header.channels = header.layout()?;
        Ok(header)
    }

    /// Reads the rest of an E-AC-3 header.
    fn read_enhanced(bits: &mut BitReader<'_>) -> Result<Self> {
        let stream_type = bits.read_u8(2)?;
        let number = bits.read_u8(3)?;
        let frame_size = (bits.index(11)? + 1) * 2;
        let rate_code = bits.index(2)?;
        let blocks_code = bits.index(2)?;
        let sample_rate = *[48_000, 44_100, 32_000].get(rate_code).ok_or_else(|| {
            // Reserved now; an earlier edition had half the rates here, but no bit allocation
            // for them.
            PipelineError::new(
                ErrorKind::Unsupported,
                "E-AC-3 at half a sample rate is not supported",
            )
        })?;
        let blocks = [1, 2, 3, 6][blocks_code];
        let substream = match stream_type {
            0 | 2 => Substream::Independent(number),
            1 => Substream::Dependent(number),
            _ => return Err(corrupt("a reserved type of E-AC-3 stream")),
        };
        let coding_mode = bits.read_u8(3)?;
        let lfe = bits.flag()?;
        // bsid
        bits.skip(5)?;
        let dialogue_level = enhanced_programme(bits)?;
        if coding_mode == 0 {
            enhanced_programme(bits)?;
        }
        let map = if stream_type == 1 && bits.flag()? {
            Some(bits.read(16)?.to_le_bytes())
                .map(|[low, high, ..]| u16::from_le_bytes([low, high]))
        } else {
            None
        };
        #[allow(clippy::cast_possible_truncation)] // at most 1536, and 4096
        let (frames, bytes) = ((blocks * BLOCK) as u32, frame_size as u32);
        let mut header = Self {
            sample_rate,
            bit_rate: (u64::from(bytes) * 8 * u64::from(sample_rate) / u64::from(frames))
                .try_into()
                .unwrap_or(u32::MAX),
            frame_size,
            frames,
            substream,
            service: 0,
            channels: ChannelLayout::Mono,
            dual_mono: coding_mode == 0,
            center_mix_level: MixLevels::HALF_POWER.center,
            surround_mix_level: MixLevels::HALF_POWER.surround,
            dialogue_level,
            rate_code,
            coding_mode,
            lfe,
            enhanced: true,
            stream_type,
            map,
            matrix_levels: MixLevels::HALF_POWER,
            lfe_mix_level: None,
        };
        header.channels = header.layout()?;
        if bits.flag()? {
            header.read_mixing(bits, blocks)?;
        }
        if bits.flag()? {
            header.read_information(bits)?;
        }
        if stream_type == 0 && blocks < 6 {
            // convsync
            bits.skip(1)?;
        }
        if stream_type == 2 && (blocks == 6 || bits.flag()?) {
            // frmsizecod
            bits.skip(6)?;
        }
        if bits.flag()? {
            // addbsi
            let length = bits.index(6)? + 1;
            bits.skip(length * 8)?;
        }
        Ok(header)
    }

    /// Reads the levels for mixing this programme down, and passes over those for mixing it
    /// with others.
    fn read_mixing(&mut self, bits: &mut BitReader<'_>, blocks: usize) -> Result<()> {
        const LEVELS: [f64; 8] = [1.414, 1.189, 1.0, 0.841, 0.707, 0.595, 0.5, 0.0];
        if self.coding_mode > 2 {
            // dmixmod
            bits.skip(2)?;
            if self.coding_mode & 1 == 1 {
                self.matrix_levels.center = LEVELS[bits.index(3)?];
                self.center_mix_level = LEVELS[bits.index(3)?];
            }
            if self.coding_mode & 4 != 0 {
                // The loudest three are reserved, to be taken as the next.
                self.matrix_levels.surround = LEVELS[bits.index(3)?.max(3)];
                self.surround_mix_level = LEVELS[bits.index(3)?.max(3)];
            }
        }
        if self.lfe && bits.flag()? {
            let decibels = 10.0 - f64::from(bits.read_u8(5)?);
            // Clause E.2.9: 4.5 dB less for each of the two channels.
            self.lfe_mix_level = Some(10.0_f64.powf((decibels - 4.5) / 20.0));
        }
        if self.stream_type != 0 {
            return Ok(());
        }
        // pgmscl, pgmscl2, extpgmscl
        for _ in 0..if self.dual_mono { 3 } else { 2 } {
            if bits.flag()? {
                bits.skip(6)?;
            }
        }
        match bits.read(2)? {
            0 => {}
            1 => bits.skip(5)?,
            2 => bits.skip(12)?,
            _ => {
                // The length counts from after itself.
                let length = bits.index(5)? + 2;
                bits.skip(length * 8)?;
            }
        }
        if self.coding_mode < 2 {
            for _ in 0..if self.dual_mono { 2 } else { 1 } {
                if bits.flag()? {
                    // panmean, paninfo
                    bits.skip(14)?;
                }
            }
        }
        if bits.flag()? {
            // blkmixcfginfo
            for _ in 0..blocks {
                if blocks == 1 || bits.flag()? {
                    bits.skip(5)?;
                }
            }
        }
        Ok(())
    }

    /// Reads what kind of programme this is.
    fn read_information(&mut self, bits: &mut BitReader<'_>) -> Result<()> {
        self.service = bits.read_u8(3)?;
        // copyrightb, origbs
        bits.skip(2)?;
        match self.coding_mode {
            // dsurmod, dheadphonmod
            2 => bits.skip(4)?,
            // dsurexmod
            6 | 7 => bits.skip(2)?,
            _ => {}
        }
        for _ in 0..if self.dual_mono { 2 } else { 1 } {
            if bits.flag()? {
                // mixlevel, roomtyp, adconvtyp
                bits.skip(8)?;
            }
        }
        // sourcefscod
        bits.skip(1)
    }

    /// The layout of the speakers.
    ///
    /// # Errors
    ///
    /// * If a custom channel map does not fit the channels
    fn layout(&self) -> Result<ChannelLayout> {
        if let Some(map) = self.map {
            let lfe = |speaker: &Speaker| matches!(speaker, Speaker::Lfe | Speaker::SecondLfe);
            let (lfes, others): (Vec<_>, Vec<_>) = speakers::mapped(map).partition(lfe);
            if others.len() != self.full_bandwidth() || lfes.len() != usize::from(self.lfe) {
                return Err(corrupt("a channel map that does not fit its channels"));
            }
        }
        let mut speakers: Vec<_> = self.coded_speakers().into_iter().flatten().collect();
        Ok(speakers::arrange(&mut speakers))
    }

    /// The format of the audio, not mixed down.
    #[must_use]
    pub const fn spec(&self) -> StreamSpec {
        StreamSpec::new(self.sample_rate, self.channels, SampleFormat::F32)
    }

    /// The number of full-bandwidth channels.
    pub(crate) const fn full_bandwidth(&self) -> usize {
        speakers::coded(self.coding_mode).len()
    }

    /// The speakers of the channels in the order they are coded, that of the LFE channel at
    /// [`LFE`].
    pub(crate) fn coded_speakers(&self) -> [Option<Speaker>; AUDIBLE] {
        let mut coded = [None; AUDIBLE];
        if let Some(map) = self.map {
            // An LFE channel is last in a map, too.
            for (channel, speaker) in speakers::mapped(map).enumerate().take(AUDIBLE) {
                let channel = if channel < self.full_bandwidth() {
                    channel
                } else {
                    LFE
                };
                coded[channel] = Some(speaker);
            }
            return coded;
        }
        for (coded, speaker) in coded.iter_mut().zip(speakers::coded(self.coding_mode)) {
            *coded = Some(*speaker);
        }
        coded[LFE] = self.lfe.then_some(Speaker::Lfe);
        coded
    }
}

/// What the header says about one programme; returns the dialogue level.
fn programme(bits: &mut BitReader<'_>) -> Result<u8> {
    let dialogue_level = match bits.read_u8(5)? {
        // Reserved, to be taken as this.
        0 => 31,
        level => level,
    };
    // compr, langcod
    for _ in 0..2 {
        if bits.flag()? {
            bits.skip(8)?;
        }
    }
    if bits.flag()? {
        // mixlevel, roomtyp
        bits.skip(7)?;
    }
    Ok(dialogue_level)
}

/// What an E-AC-3 header says about one programme; returns the dialogue level.
fn enhanced_programme(bits: &mut BitReader<'_>) -> Result<u8> {
    let dialogue_level = bits.read_u8(5)?;
    // compr
    if bits.flag()? {
        bits.skip(8)?;
    }
    Ok(if dialogue_level == 0 {
        31
    } else {
        dialogue_level
    })
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline::models::ChannelMask;
    use pretty_assertions::assert_eq;

    use super::*;

    /// 48 kHz, 448 kbit/s, version 8, 3/2 with an LFE, from the fields written out.
    const SURROUND: [u8; 12] = [
        0x0b,
        0x77,
        0,
        0,
        // fscod 00, frmsizecod 011110; bsid 01000, bsmod 000
        0x1e,
        0x40,
        // acmod 111, cmixlev 01, surmixlev 01, lfeon 1; dialnorm 11011, no compr, langcod,
        // audprod
        0b1110_1011,
        0b1101_1000,
        // copyrightb, origbs, no timecodes, no addbsi
        0b1100_0000,
        0,
        0,
        0,
    ];

    #[test]
    fn headers_state_the_format() {
        let header = Ac3Header::parse(&SURROUND).unwrap();
        assert_eq!(
            header,
            Ac3Header {
                sample_rate: 48_000,
                bit_rate: 448_000,
                frame_size: 1_792,
                frames: 1_536,
                substream: Substream::Independent(0),
                service: 0,
                channels: ChannelLayout::Surround5_1,
                dual_mono: false,
                center_mix_level: 0.595,
                surround_mix_level: 0.5,
                dialogue_level: 27,
                rate_code: 0,
                coding_mode: 7,
                lfe: true,
                enhanced: false,
                stream_type: 0,
                map: None,
                matrix_levels: MixLevels::HALF_POWER,
                lfe_mix_level: None,
            }
        );
        assert_eq!(
            header.spec(),
            StreamSpec::new(48_000, ChannelLayout::Surround5_1, SampleFormat::F32)
        );
    }

    #[test]
    fn frame_sizes_are_those_of_the_table() {
        // Rows of table 4.13, in words at 32, 44.1, and 48 kHz.
        for (code, words) in [
            (0, [96, 69, 64]),
            (1, [96, 70, 64]),
            (10, [240, 174, 160]),
            (13, [288, 209, 192]),
            (19, [480, 349, 320]),
            (26, [960, 696, 640]),
            (31, [1_344, 976, 896]),
            (36, [1_920, 1_393, 1_280]),
            (37, [1_920, 1_394, 1_280]),
        ] {
            for (rate, words) in [2, 1, 0].into_iter().zip(words) {
                let mut data = SURROUND;
                data[4] = rate << 6 | code;
                let header = Ac3Header::parse(&data).unwrap();
                assert_eq!(header.frame_size, words * 2, "{code} at {rate}");
            }
        }
    }

    #[test]
    fn other_streams_are_refused() {
        let kind = |index: usize, value: u8| {
            let mut data = SURROUND;
            data[index] = value;
            Ac3Header::parse(&data).unwrap_err().kind
        };
        assert_eq!(kind(0, 0x0c), ErrorKind::Decode);
        assert_eq!(kind(4, 0xc0), ErrorKind::Decode);
        assert_eq!(kind(4, 38), ErrorKind::Decode);
        for version in [9, 10, 17, 31] {
            assert_eq!(kind(5, version << 3), ErrorKind::Unsupported);
        }
        for len in 0..9 {
            assert!(Ac3Header::parse(&SURROUND[..len]).is_err());
        }
    }

    /// An E-AC-3 header from its fields' values and widths, with zeros after it.
    fn enhanced(fields: &[(u32, usize)]) -> Result<Ac3Header> {
        let mut bits = vec![];
        for (value, width) in std::iter::once(&(0x0b77, 16)).chain(fields) {
            bits.extend((0..*width).rev().map(|bit| value >> bit & 1));
        }
        bits.resize(bits.len().next_multiple_of(8) + 80, 0);
        let data: Vec<_> = bits
            .chunks(8)
            .map(|byte| {
                byte.iter()
                    .fold(0, |byte, bit| byte << 1 | bit.to_le_bytes()[0])
            })
            .collect();
        Ac3Header::parse(&data)
    }

    #[test]
    fn enhanced_headers_state_the_format() {
        // Independent 0, 448 words, 44.1 kHz, 3 blocks, 3/2 with an LFE, version 16.
        let start = [
            (0, 2),
            (0, 3),
            (447, 11),
            (1, 2),
            (2, 2),
            (7, 3),
            (1, 1),
            (16, 5),
        ];
        // Dialogue at -24 dB, no compression.
        let programme = [(24, 5), (0, 1)];
        // Mixing: Lt/Rt -4.5 and -1.5 dB, Lo/Ro 0 dB and a reserved level, an LFE at -1 dB.
        let mixing = [
            (1, 1),
            (0, 2),
            (5, 3),
            (2, 3),
            (3, 3),
            (0, 3),
            (1, 1),
            (11, 5),
            // No scales, 2 bytes of mixing data, a configuration of blocks 0 and 2.
            (0, 2),
            (3, 2),
            (0, 5),
            (0xffff, 16),
            (0b11_1111_1011_1111, 14),
        ];
        // Information: service 5.
        let information = [(1, 1), (5, 3)];
        let header = enhanced(&[&start[..], &programme, &mixing, &information].concat()).unwrap();
        assert_eq!((header.sample_rate, header.frames), (44_100, 768));
        assert_eq!((header.frame_size, header.bit_rate), (896, 411_600));
        assert_eq!(header.substream, Substream::Independent(0));
        assert_eq!(header.channels, ChannelLayout::Surround5_1);
        assert_eq!((header.dialogue_level, header.service), (24, 5));
        let levels = MixLevels {
            center: header.center_mix_level,
            surround: header.surround_mix_level,
        };
        assert_eq!(levels.center.to_bits(), 1.0_f64.to_bits());
        assert_eq!(levels.surround.to_bits(), 0.841_f64.to_bits());
        assert_eq!(
            header.matrix_levels,
            MixLevels {
                center: 0.595,
                surround: 0.841
            }
        );
        let lfe = 20.0 * header.lfe_mix_level.unwrap().log10();
        assert!((lfe + 5.5).abs() < 1e-9);
    }

    #[test]
    fn dependent_headers_name_their_speakers() {
        // Dependent 2, 100 words, 48 kHz, 6 blocks, 2/2.
        let start = [
            (1, 2),
            (2, 3),
            (99, 11),
            (0, 2),
            (3, 2),
            (6, 3),
            (0, 1),
            (16, 5),
        ];
        let read = |map: &[(u32, usize)]| {
            enhanced(&[&start[..], &[(24, 5), (0, 1)], map].concat()).map(|header| {
                assert_eq!(header.substream, Substream::Dependent(2));
                header.channels.mask()
            })
        };
        assert_eq!(read(&[(0, 1)]).unwrap(), Some(ChannelMask::QUAD));
        let sides = ChannelMask::SIDE_LEFT | ChannelMask::SIDE_RIGHT;
        let backs = ChannelMask::BACK_LEFT | ChannelMask::BACK_RIGHT;
        let map = 0b0001_1010_0000_0000;
        assert_eq!(read(&[(1, 1), (map, 16)]).unwrap(), Some(sides | backs));
        // One speaker too few, and an LFE channel that is not there.
        for map in [0b0001_1000_0000_0000, 0b0001_1010_0000_0001, 0] {
            let error = read(&[(1, 1), (map, 16)]).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Decode);
        }
    }

    #[test]
    fn reserved_enhanced_headers_are_refused() {
        let kind = |stream_type, rate_code| {
            let fields = [
                (stream_type, 2),
                (0, 3),
                (99, 11),
                (rate_code, 2),
                (3, 2),
                (2, 3),
                (0, 1),
                (16, 5),
            ];
            enhanced(&fields).map_err(|error| error.kind).err()
        };
        assert_eq!(kind(0, 0), None);
        assert_eq!(kind(3, 0), Some(ErrorKind::Decode));
        assert_eq!(kind(0, 3), Some(ErrorKind::Unsupported));
    }
}
