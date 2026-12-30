//! What a syncframe says about itself: `syncinfo` and `bsi` (clauses 4.3.1 and 4.3.2).

use moosicbox_audio_pipeline::{
    ErrorKind, PipelineError, Result,
    models::{ChannelLayout, ChannelMask, SampleFormat, StreamSpec},
};

use crate::{bits::BitReader, corrupt, tables::BIT_RATES};

/// Frames per channel in a syncframe.
pub const FRAMES: u32 = 1_536;

/// The header of an AC-3 syncframe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ac3Header {
    /// Frames per second: 48000, 44100, or 32000.
    pub sample_rate: u32,
    /// Bits per second.
    pub bit_rate: u32,
    /// The syncframe's length in bytes, this header included.
    pub frame_size: usize,
    /// The kind of service (`bsmod`): 0 is a complete main programme.
    pub service: u8,
    /// The speakers, in the order of decoded audio. Two independent programmes (1+1) count
    /// as stereo.
    pub channels: ChannelLayout,
    /// Whether the two channels are independent programmes.
    pub dual_mono: bool,
    /// The level the programme's maker gives the centre channel in a stereo down-mix.
    pub center_mix_level: f64,
    /// The level the programme's maker gives the surround channels in a stereo down-mix.
    pub surround_mix_level: f64,
    /// How far dialogue is below full scale, in dB (1 to 31).
    pub dialogue_level: u8,
    /// `fscod`.
    pub(crate) rate_code: usize,
    /// `acmod`.
    pub(crate) coding_mode: u8,
    /// `lfeon`.
    pub(crate) lfe: bool,
}

impl Ac3Header {
    /// Bytes that are enough to tell a syncframe's length.
    pub const MIN_LEN: usize = 6;

    /// Reads the header at the start of `data`.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Decode`] if no valid syncframe starts there
    /// * [`ErrorKind::Unsupported`] if it belongs to a stream AC-3 decoders cannot decode,
    ///   such as E-AC-3
    pub fn parse(data: &[u8]) -> Result<Self> {
        Self::read(&mut BitReader::new(data))
    }

    /// Reads the header, leaving `bits` at the first audio block.
    pub(crate) fn read(bits: &mut BitReader<'_>) -> Result<Self> {
        if bits.read(16)? != 0x0b77 {
            return Err(corrupt("no AC-3 sync word"));
        }
        // crc1
        bits.skip(16)?;
        let rate_code = bits.index(2)?;
        let size_code = bits.index(6)?;
        let version = bits.read(5)?;
        // Later versions have another syntax after the sync word, up to the version.
        if version > 8 {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                if version > 10 {
                    "E-AC-3 is not supported".to_owned()
                } else {
                    format!("AC-3 version {version} is not supported")
                },
            ));
        }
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

        let mut mask = coded_speakers(coding_mode)
            .iter()
            .fold(ChannelMask::default(), |mask, speaker| mask | *speaker);
        if lfe {
            mask = mask | ChannelMask::LFE;
        }
        Ok(Self {
            sample_rate,
            bit_rate: kbps * 1_000,
            frame_size: words as usize * 2,
            service,
            channels: ChannelLayout::from_mask(mask),
            dual_mono: coding_mode == 0,
            center_mix_level,
            surround_mix_level,
            dialogue_level,
            rate_code,
            coding_mode,
            lfe,
        })
    }

    /// The format of the audio, not mixed down.
    #[must_use]
    pub const fn spec(&self) -> StreamSpec {
        StreamSpec::new(self.sample_rate, self.channels, SampleFormat::F32)
    }

    /// The speakers of the full-bandwidth channels, in the order they are coded.
    pub(crate) const fn coded_speakers(&self) -> &'static [ChannelMask] {
        coded_speakers(self.coding_mode)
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

/// Table 4.3.
const fn coded_speakers(coding_mode: u8) -> &'static [ChannelMask] {
    const L: ChannelMask = ChannelMask::FRONT_LEFT;
    const R: ChannelMask = ChannelMask::FRONT_RIGHT;
    const C: ChannelMask = ChannelMask::FRONT_CENTER;
    const S: ChannelMask = ChannelMask::BACK_CENTER;
    const LS: ChannelMask = ChannelMask::BACK_LEFT;
    const RS: ChannelMask = ChannelMask::BACK_RIGHT;
    match coding_mode {
        1 => &[C],
        0 | 2 => &[L, R],
        3 => &[L, C, R],
        4 => &[L, R, S],
        5 => &[L, C, R, S],
        6 => &[L, R, LS, RS],
        _ => &[L, C, R, LS, RS],
    }
}

#[cfg(test)]
mod tests {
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
                service: 0,
                channels: ChannelLayout::Surround5_1,
                dual_mono: false,
                center_mix_level: 0.595,
                surround_mix_level: 0.5,
                dialogue_level: 27,
                rate_code: 0,
                coding_mode: 7,
                lfe: true,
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
        for version in [9, 10, 11, 16, 31] {
            assert_eq!(kind(5, version << 3), ErrorKind::Unsupported);
        }
        for len in 0..9 {
            assert!(Ac3Header::parse(&SURROUND[..len]).is_err());
        }
    }
}
