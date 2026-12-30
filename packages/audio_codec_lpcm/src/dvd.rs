//! DVD-Video's LPCM.

use moosicbox_audio_pipeline::{
    Result,
    models::{ChannelLayout, ChannelMask, StreamSpec},
    nodes::{AudioPacketDecoder, DecodedAudio},
};

use crate::{corrupt, from_i16, from_i24, source_format};

/// What the three header bytes of a DVD LPCM packet say about its samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DvdLpcmHeader {
    /// 16, 20, or 24.
    pub bits: u8,
    /// Frames per second.
    pub sample_rate: u32,
    /// 1 to 8.
    pub channels: u8,
}

impl DvdLpcmHeader {
    /// The header's length in bytes.
    pub const LEN: usize = 3;

    /// Reads the header at the start of `packet`: emphasis, mute, and frame number (ignored);
    /// sample size, rate, and channel count; dynamic range (ignored).
    ///
    /// # Errors
    ///
    /// * If the packet is shorter than the header, or states a reserved sample size
    pub fn parse(packet: &[u8]) -> Result<Self> {
        let [_, format, _] = *packet
            .first_chunk::<{ Self::LEN }>()
            .ok_or_else(|| corrupt("a DVD LPCM packet without a header"))?;
        Ok(Self {
            bits: match format >> 6 {
                0 => 16,
                1 => 20,
                2 => 24,
                _ => return Err(corrupt("a DVD LPCM packet with a reserved sample size")),
            },
            sample_rate: match format >> 4 & 3 {
                0 => 48_000,
                1 => 96_000,
                2 => 44_100,
                _ => 32_000,
            },
            channels: (format & 7) + 1,
        })
    }

    /// The format of the decoded audio. The header only counts channels, so the speakers are
    /// the usual ones for that many.
    #[must_use]
    pub const fn spec(self) -> StreamSpec {
        let channels = match self.channels {
            1 => ChannelLayout::Mono,
            2 => ChannelLayout::Stereo,
            3 => ChannelLayout::from_mask(ChannelMask::SURROUND_3_0),
            4 => ChannelLayout::from_mask(ChannelMask::QUAD),
            5 => ChannelLayout::from_mask(ChannelMask::SURROUND_5_0),
            6 => ChannelLayout::Surround5_1,
            7 => ChannelLayout::from_mask(ChannelMask::SURROUND_6_1),
            _ => ChannelLayout::Surround7_1,
        };
        StreamSpec::new(self.sample_rate, channels, source_format(self.bits))
    }

    /// Samples of more than 16 bits come in groups: of four, or of two in mono, whose pairs of
    /// frames hold no more.
    const fn group_samples(self) -> usize {
        match (self.bits, self.channels) {
            (16, _) => 1,
            (_, 1) => 2,
            _ => 4,
        }
    }

    /// Samples in the smallest run that holds both whole frames and whole groups.
    const fn block_samples(self) -> usize {
        let channels = self.channels as usize;
        let mut samples = channels;
        while !samples.is_multiple_of(self.group_samples()) {
            samples += channels;
        }
        samples
    }

    const fn block_bytes(self) -> usize {
        self.block_samples() * self.bits as usize / 8
    }
}

/// Decodes DVD LPCM packets that start with their [`DvdLpcmHeader`].
#[derive(Debug, Default)]
pub struct DvdLpcmDecoder {
    header: Option<DvdLpcmHeader>,
    /// The start of a block that the next packet completes.
    partial: Vec<u8>,
}

impl DvdLpcmDecoder {
    /// A decoder for one stream.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            header: None,
            partial: Vec::new(),
        }
    }
}

impl AudioPacketDecoder for DvdLpcmDecoder {
    fn name(&self) -> &'static str {
        "lpcm_dvd"
    }

    fn decode(&mut self, packet: &[u8], output: &mut DecodedAudio) -> Result<()> {
        let header = DvdLpcmHeader::parse(packet).inspect_err(|_| self.partial.clear())?;
        if self.header != Some(header) {
            self.header = Some(header);
            self.partial.clear();
        }
        let mut data = &packet[DvdLpcmHeader::LEN..];
        let block = header.block_bytes();
        let channels = usize::from(header.channels);

        let missing = if self.partial.is_empty() {
            0
        } else {
            block - self.partial.len()
        };
        if data.len() < missing {
            self.partial.extend_from_slice(data);
            return Ok(());
        }
        let (completes, rest) = data.split_at(missing);
        self.partial.extend_from_slice(completes);
        data = rest;
        let whole = data.len() / block * block;

        let blocks = (self.partial.len() + whole) / block;
        if blocks > 0 {
            let frames = blocks * header.block_samples() / channels;
            let mut planes: Vec<_> = output.extend(header.spec(), frames)?.collect();
            let samples = self
                .partial
                .chunks_exact(block)
                .chain(data[..whole].chunks_exact(block))
                .flat_map(|block| Samples::new(header, block));
            for (index, sample) in samples.enumerate() {
                planes[index % channels][index / channels] = sample;
            }
        }
        self.partial.clear();
        self.partial.extend_from_slice(&data[whole..]);
        Ok(())
    }

    fn reset(&mut self) {
        self.header = None;
        self.partial.clear();
    }
}

/// The samples of a block, in order.
struct Samples<'a> {
    header: DvdLpcmHeader,
    block: &'a [u8],
    index: usize,
}

impl<'a> Samples<'a> {
    const fn new(header: DvdLpcmHeader, block: &'a [u8]) -> Self {
        Self {
            header,
            block,
            index: 0,
        }
    }
}

impl Iterator for Samples<'_> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let index = self.index;
        self.index += 1;
        let bits = usize::from(self.header.bits);
        if bits == 16 {
            let bytes = self.block.get(index * 2..)?.first_chunk()?;
            return Some(from_i16(*bytes));
        }
        // Every sample's upper 16 bits, then their lower bits: a byte each, or for 20 bits a
        // nibble each.
        let samples = self.header.group_samples();
        let group = self
            .block
            .chunks_exact(samples * bits / 8)
            .nth(index / samples)?;
        let (high, low) = group.split_at(samples * 2);
        let index = index % samples;
        let low = if bits == 24 {
            low[index]
        } else if index.is_multiple_of(2) {
            low[index / 2] & 0xf0
        } else {
            low[index / 2] << 4
        };
        Some(from_i24([high[index * 2], high[index * 2 + 1], low]))
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline::{ErrorKind, models::SampleFormat};
    use pretty_assertions::assert_eq;

    use super::*;

    const fn header(size: u8, rate: u8, channels: u8) -> [u8; 3] {
        [0, size << 6 | rate << 4 | (channels - 1), 0x80]
    }

    fn decode(decoder: &mut DvdLpcmDecoder, packet: &[u8]) -> Result<DecodedAudio> {
        let mut output = DecodedAudio::new();
        decoder.decode(packet, &mut output).map(|()| output)
    }

    /// Samples as the integers they were, in 24 bits.
    #[allow(clippy::cast_possible_truncation)]
    fn integers(audio: &DecodedAudio) -> Vec<Vec<i32>> {
        audio
            .planes()
            .iter()
            .map(|plane| plane.iter().map(|x| (x * 8_388_608.0) as i32).collect())
            .collect()
    }

    /// Packs 24-bit samples as a DVD does.
    fn pack(bits: u8, channels: u8, samples: &[i32]) -> Vec<u8> {
        let bytes: Vec<[u8; 4]> = samples.iter().map(|x| (x << 8).to_be_bytes()).collect();
        if bits == 16 {
            return bytes.iter().flat_map(|b| [b[0], b[1]]).collect();
        }
        bytes
            .chunks(if channels == 1 { 2 } else { 4 })
            .flat_map(|group| {
                let high = group.iter().flat_map(|b| [b[0], b[1]]);
                let low: Vec<u8> = if bits == 24 {
                    group.iter().map(|b| b[2]).collect()
                } else {
                    group.chunks(2).map(|b| b[0][2] | b[1][2] >> 4).collect()
                };
                high.chain(low).collect::<Vec<_>>()
            })
            .collect()
    }

    /// Different samples that `bits` can hold, with both extremes.
    fn samples(bits: u8, count: usize) -> Vec<i32> {
        let mut state = 0x1234_5678_u32;
        let mut samples: Vec<i32> = (0..count)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                state.cast_signed() >> 8 & (-1 << (24 - bits))
            })
            .collect();
        samples[0] = -0x80_0000;
        samples[1] = 0x7f_ffff & (-1 << (24 - bits));
        samples
    }

    #[test]
    fn headers_state_size_rate_and_channels() {
        for (size, bits) in [(0, 16), (1, 20), (2, 24)] {
            for (rate, sample_rate) in [(0, 48_000), (1, 96_000), (2, 44_100), (3, 32_000)] {
                for channels in 1..=8 {
                    let parsed = DvdLpcmHeader::parse(&header(size, rate, channels)).unwrap();
                    assert_eq!(
                        parsed,
                        DvdLpcmHeader {
                            bits,
                            sample_rate,
                            channels
                        }
                    );
                    let spec = parsed.spec();
                    assert_eq!(spec.channels.count(), u16::from(channels));
                    assert!(spec.channels.mask().is_some());
                    assert_eq!(spec.source_format == SampleFormat::S16, bits == 16);
                }
            }
        }
        for packet in [&[][..], &[0, 0], &header(3, 0, 2)] {
            let error = DvdLpcmHeader::parse(packet).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Decode);
        }
    }

    #[test]
    fn groups_hold_the_low_bits_after_the_high_ones() {
        // Written out by hand: L0 R0 L1 R1, then their low parts.
        let mut packet = header(2, 0, 2).to_vec();
        packet.extend([0x12, 0x34, 0x80, 0x00, 0xff, 0xff, 0x7f, 0xff]);
        packet.extend([0x56, 0x01, 0xff, 0xfe]);
        let audio = decode(&mut DvdLpcmDecoder::new(), &packet).unwrap();
        assert_eq!(
            integers(&audio),
            [vec![0x12_3456, -1], vec![-0x7f_ffff, 0x7f_fffe]]
        );

        let mut packet = header(1, 0, 2).to_vec();
        packet.extend([0x12, 0x34, 0x80, 0x00, 0xff, 0xff, 0x7f, 0xff]);
        packet.extend([0x51, 0xfe]);
        let audio = decode(&mut DvdLpcmDecoder::new(), &packet).unwrap();
        assert_eq!(
            integers(&audio),
            [vec![0x12_3450, -0x10], vec![-0x7f_fff0, 0x7f_ffe0]]
        );
    }

    #[test]
    fn every_size_and_channel_count_decodes_across_any_packet_boundary() {
        for (size, bits) in [(0, 16), (1, 20), (2, 24)] {
            for channels in 1..=8 {
                let samples = samples(bits, usize::from(channels) * 24);
                let data = pack(bits, channels, &samples);
                let expected: Vec<Vec<i32>> = (0..usize::from(channels))
                    .map(|c| {
                        samples
                            .iter()
                            .skip(c)
                            .step_by(channels.into())
                            .copied()
                            .collect()
                    })
                    .collect();
                for cut in [data.len(), 1, 7, 50] {
                    let mut decoder = DvdLpcmDecoder::new();
                    let mut planes = vec![vec![]; channels.into()];
                    for part in data.chunks(cut) {
                        let mut packet = header(size, 0, channels).to_vec();
                        packet.extend_from_slice(part);
                        let audio = decode(&mut decoder, &packet).unwrap();
                        for (plane, samples) in planes.iter_mut().zip(integers(&audio)) {
                            plane.extend(samples);
                        }
                    }
                    assert_eq!(planes, expected, "{bits} bits, {channels} ch, cut at {cut}");
                }
            }
        }
    }

    #[test]
    fn a_partial_block_is_dropped_when_its_rest_will_not_come() {
        let packet = |channels: u8, data: &[u8]| {
            let mut packet = header(0, 0, channels).to_vec();
            packet.extend_from_slice(data);
            packet
        };
        // A seek, a new format, a corrupt packet.
        let mut decoder = DvdLpcmDecoder::new();
        decode(&mut decoder, &packet(2, &[1, 2])).unwrap();
        decoder.reset();
        let audio = decode(&mut decoder, &packet(2, &[0, 1, 0, 2])).unwrap();
        assert_eq!(integers(&audio), [[0x100], [0x200]]);

        decode(&mut decoder, &packet(2, &[1, 2])).unwrap();
        let audio = decode(&mut decoder, &packet(1, &[0, 3])).unwrap();
        assert_eq!(integers(&audio), [[0x300]]);
        assert_eq!(audio.spec().unwrap().channels, ChannelLayout::Mono);

        decode(&mut decoder, &packet(1, &[9])).unwrap();
        assert!(decode(&mut decoder, &header(3, 0, 1)).is_err());
        let audio = decode(&mut decoder, &packet(1, &[0, 4])).unwrap();
        assert_eq!(integers(&audio), [[0x400]]);
    }

    #[test]
    fn a_header_alone_is_no_audio() {
        let audio = decode(&mut DvdLpcmDecoder::new(), &header(2, 0, 2)).unwrap();
        assert_eq!((audio.frames(), audio.spec()), (0, None));
    }
}
