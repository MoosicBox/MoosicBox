//! Blu-ray's LPCM.

use moosicbox_audio_pipeline::{
    Result,
    models::{ChannelLayout, ChannelMask, StreamSpec},
    nodes::{AudioPacketDecoder, DecodedAudio},
};

use crate::{corrupt, from_i16, from_i24, source_format};

/// What the four header bytes of a Blu-ray LPCM packet say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlurayLpcmHeader {
    /// Bytes of samples that follow the header.
    pub payload: u16,
    /// 16, 20, or 24.
    pub bits: u8,
    /// Frames per second.
    pub sample_rate: u32,
    /// The speakers, from the channel assignment.
    pub channels: ChannelLayout,
    /// The decoded channel of each channel in the packet.
    order: &'static [usize],
}

impl BlurayLpcmHeader {
    /// The header's length in bytes.
    pub const LEN: usize = 4;

    /// Reads the header at the start of `packet`: payload size, channel assignment, rate, and
    /// sample size.
    ///
    /// # Errors
    ///
    /// * If the packet is shorter than the header, or a field has a reserved value
    pub fn parse(packet: &[u8]) -> Result<Self> {
        let [high, low, format, size] = *packet
            .first_chunk::<{ Self::LEN }>()
            .ok_or_else(|| corrupt("a Blu-ray LPCM packet without a header"))?;
        let reserved =
            |what: &str| corrupt(format!("a Blu-ray LPCM packet with a reserved {what}"));
        let (mask, order): (_, &[usize]) = match format >> 4 {
            1 => (ChannelMask::FRONT_CENTER, &[0]),
            3 => (ChannelMask::STEREO, &[0, 1]),
            4 => (ChannelMask::SURROUND_3_0, &[0, 1, 2]),
            5 => (ChannelMask::SURROUND_2_1, &[0, 1, 2]),
            6 => (ChannelMask::SURROUND_4_0, &[0, 1, 2, 3]),
            7 => (ChannelMask::QUAD, &[0, 1, 2, 3]),
            8 => (ChannelMask::SURROUND_5_0, &[0, 1, 2, 3, 4]),
            // The LFE is last.
            9 => (ChannelMask::SURROUND_5_1, &[0, 1, 2, 4, 5, 3]),
            // L R C, side left, back left, back right, side right.
            10 => (ChannelMask::SURROUND_7_0, &[0, 1, 2, 5, 3, 4, 6]),
            11 => (ChannelMask::SURROUND_7_1, &[0, 1, 2, 6, 4, 5, 7, 3]),
            _ => return Err(reserved("channel assignment")),
        };
        Ok(Self {
            payload: u16::from_be_bytes([high, low]),
            bits: match size >> 6 {
                1 => 16,
                2 => 20,
                3 => 24,
                _ => return Err(reserved("sample size")),
            },
            sample_rate: match format & 0xf {
                1 => 48_000,
                4 => 96_000,
                5 => 192_000,
                _ => return Err(reserved("sample rate")),
            },
            channels: ChannelLayout::from_mask(mask),
            order,
        })
    }

    /// The format of the decoded audio.
    #[must_use]
    pub const fn spec(self) -> StreamSpec {
        StreamSpec::new(self.sample_rate, self.channels, source_format(self.bits))
    }
}

/// Decodes Blu-ray LPCM packets that start with their [`BlurayLpcmHeader`]. Every packet holds
/// whole frames.
#[derive(Debug, Clone, Copy, Default)]
pub struct BlurayLpcmDecoder;

impl BlurayLpcmDecoder {
    /// A decoder for one stream.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl AudioPacketDecoder for BlurayLpcmDecoder {
    fn name(&self) -> &'static str {
        "lpcm_bluray"
    }

    fn decode(&mut self, packet: &[u8], output: &mut DecodedAudio) -> Result<()> {
        let header = BlurayLpcmHeader::parse(packet)?;
        let data = packet[BlurayLpcmHeader::LEN..]
            .get(..usize::from(header.payload))
            .ok_or_else(|| corrupt("a Blu-ray LPCM packet is cut short"))?;
        let sample = usize::from(header.bits).div_ceil(8).max(2);
        // An odd number of channels is padded with an empty one.
        let frame = header.order.len().next_multiple_of(2) * sample;
        if !data.len().is_multiple_of(frame) {
            return Err(corrupt("a Blu-ray LPCM packet ends inside a frame"));
        }
        if data.is_empty() {
            return Ok(());
        }
        let mut planes: Vec<_> = output.extend(header.spec(), data.len() / frame)?.collect();
        for (index, frame) in data.chunks_exact(frame).enumerate() {
            for (bytes, channel) in frame.chunks_exact(sample).zip(header.order) {
                planes[*channel][index] = match *bytes {
                    [high, low] => from_i16([high, low]),
                    [high, middle, low] => from_i24([high, middle, low]),
                    _ => 0.0,
                };
            }
        }
        Ok(())
    }

    fn reset(&mut self) {}
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline::{ErrorKind, models::SampleFormat};
    use pretty_assertions::assert_eq;

    use super::*;

    fn packet(assignment: u8, rate: u8, size: u8, data: &[u8]) -> Vec<u8> {
        let mut packet = u16::try_from(data.len()).unwrap().to_be_bytes().to_vec();
        packet.extend([assignment << 4 | rate, size << 6]);
        packet.extend_from_slice(data);
        packet
    }

    fn decode(packet: &[u8]) -> Result<DecodedAudio> {
        let mut output = DecodedAudio::new();
        BlurayLpcmDecoder::new()
            .decode(packet, &mut output)
            .map(|()| output)
    }

    #[test]
    fn channel_assignments_name_the_speakers() {
        const FL: u8 = 0;
        const FR: u8 = 1;
        const FC: u8 = 2;
        const LFE: u8 = 3;
        const BL: u8 = 4;
        const BR: u8 = 5;
        const BC: u8 = 8;
        const SL: u8 = 9;
        const SR: u8 = 10;
        // What the packet holds in what order, by the bit of the speaker in a mask.
        let assignments: [(u8, &[u8]); 10] = [
            (1, &[FC]),
            (3, &[FL, FR]),
            (4, &[FL, FR, FC]),
            (5, &[FL, FR, BC]),
            (6, &[FL, FR, FC, BC]),
            (7, &[FL, FR, BL, BR]),
            (8, &[FL, FR, FC, BL, BR]),
            (9, &[FL, FR, FC, BL, BR, LFE]),
            (10, &[FL, FR, FC, SL, BL, BR, SR]),
            (11, &[FL, FR, FC, SL, BL, BR, SR, LFE]),
        ];
        for (assignment, speakers) in assignments {
            // Every sample is its speaker's bit; padding is loud.
            let mut frame: Vec<u8> = speakers.iter().flat_map(|bit| [0, *bit]).collect();
            if speakers.len() % 2 == 1 {
                frame.extend([0x7f, 0xff]);
            }
            let audio = decode(&packet(assignment, 1, 1, &frame.repeat(3))).unwrap();
            let layout = audio.spec().unwrap().channels;
            assert_eq!(usize::from(layout.count()), speakers.len());
            let mut sorted = speakers.to_vec();
            sorted.sort_unstable();
            for (plane, bit) in audio.planes().iter().zip(&sorted) {
                assert_eq!(*plane, [f32::from(*bit) / 32_768.0; 3], "{assignment}");
            }
            // The same in 24 bits.
            let wide: Vec<u8> = frame.chunks(2).flat_map(|b| [b[0], b[1], 0]).collect();
            let wide = decode(&packet(assignment, 1, 3, &wide.repeat(3))).unwrap();
            assert_eq!(wide.planes(), audio.planes());
            let mask = sorted.iter().fold(0, |mask, bit| mask | 1 << bit);
            assert_eq!(
                layout,
                ChannelLayout::from_mask(ChannelMask::from_bits(mask))
            );
        }
    }

    #[test]
    fn sizes_and_rates() {
        for (size, bits, format) in [
            (1, 16, SampleFormat::S16),
            (2, 20, SampleFormat::S24),
            (3, 24, SampleFormat::S24),
        ] {
            for (code, rate) in [(1, 48_000), (4, 96_000), (5, 192_000)] {
                let header = BlurayLpcmHeader::parse(&packet(3, code, size, &[])).unwrap();
                assert_eq!((header.bits, header.payload), (bits, 0));
                assert_eq!(
                    header.spec(),
                    StreamSpec::new(rate, ChannelLayout::Stereo, format)
                );
            }
        }
        let audio = decode(&packet(3, 1, 3, &[0x80, 0, 0, 0x7f, 0xff, 0xff])).unwrap();
        assert_eq!(audio.planes(), [[-1.0], [8_388_607.0 / 8_388_608.0]]);
        let audio = decode(&packet(3, 1, 2, &[0xff, 0xff, 0xf0, 0, 0, 0x10])).unwrap();
        assert_eq!(
            audio.planes(),
            [[-16.0 / 8_388_608.0], [16.0 / 8_388_608.0]]
        );
    }

    #[test]
    fn malformed_packets_are_corrupt() {
        let mut short = packet(3, 1, 1, &[0; 8]);
        short.pop();
        for bad in [
            vec![],
            vec![0, 0, 0x31],
            packet(0, 1, 1, &[]),
            packet(2, 1, 1, &[]),
            packet(12, 1, 1, &[]),
            packet(3, 0, 1, &[]),
            packet(3, 2, 1, &[]),
            packet(3, 1, 0, &[]),
            packet(3, 1, 1, &[0; 6]),
            // Mono without its padding.
            packet(1, 1, 1, &[0; 2]),
            short,
        ] {
            assert_eq!(decode(&bad).unwrap_err().kind, ErrorKind::Decode, "{bad:?}");
        }
        // What follows the payload is not audio.
        let mut long = packet(3, 1, 1, &[0; 8]);
        long.extend([1, 2, 3]);
        assert_eq!(decode(&long).unwrap().frames(), 2);
        assert_eq!(decode(&packet(3, 1, 1, &[])).unwrap().frames(), 0);
    }
}
