//! Sample entries: what a track's samples are, with the decoder's configuration.

use moosicbox_video_pipeline_models::{CodecConfig, ColorInfo, ColorRange, FrameSpec, Rational};

use crate::{
    boxes::{put_u16, put_u32, write_box, write_full_box},
    error::{Error, Result},
};

/// The rate Opus always decodes to, and its sample entry gives.
const OPUS_SAMPLE_RATE: u32 = 48_000;

/// Tags of the MPEG-4 descriptors in `esds`.
pub mod descriptor {
    pub const ES: u8 = 0x03;
    pub const DECODER_CONFIG: u8 = 0x04;
    pub const DECODER_SPECIFIC: u8 = 0x05;
    pub const SYNC_LAYER: u8 = 0x06;
}

/// What a track holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SampleEntry {
    /// H.264 (`avc1`), HEVC (`hvc1`) or AV1 (`av01`) video.
    Video(VideoEntry),
    /// AAC audio (`mp4a`).
    Aac(AacConfig),
    /// Opus audio (`Opus`).
    Opus(OpusConfig),
}

impl SampleEntry {
    /// Whether this is video.
    #[must_use]
    pub const fn is_video(&self) -> bool {
        matches!(self, Self::Video(_))
    }

    pub(crate) fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Video(entry) => entry.write(out),
            Self::Aac(config) => config.write(out),
            Self::Opus(config) => config.write(out),
        }
    }
}

/// A video track's pictures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoEntry {
    /// The codec and its configuration record (`avcC`, `hvcC` or `av1C`).
    ///
    /// Samples of H.264 and HEVC have length-prefixed NAL units, and the record holds all of
    /// their parameter sets.
    pub config: CodecConfig,
    /// The coded width in pixels.
    pub width: u16,
    /// The coded height in pixels.
    pub height: u16,
    /// The shape of a pixel.
    pub sample_aspect: Rational,
    /// The colours, when the container is to say.
    pub color: Option<ColorInfo>,
}

impl VideoEntry {
    /// Pictures shaped as `frame` says, coded as `config` says.
    ///
    /// # Errors
    ///
    /// * If the frame is larger than 65535 pixels in a direction
    pub fn new(config: CodecConfig, frame: &FrameSpec) -> Result<Self> {
        let side = |x| u16::try_from(x).map_err(|_| Error::Invalid("the picture is too large"));
        Ok(Self {
            config,
            width: side(frame.width.get())?,
            height: side(frame.height.get())?,
            sample_aspect: frame.sample_aspect,
            color: Some(frame.color).filter(|x| *x != ColorInfo::default()),
        })
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        // The box types, and the version byte the configuration record starts with
        let (kind, config_kind, version) = match &self.config {
            CodecConfig::Avc(_) => (*b"avc1", *b"avcC", 1),
            CodecConfig::Hevc(_) => (*b"hvc1", *b"hvcC", 1),
            CodecConfig::Av1(_) => (*b"av01", *b"av1C", 0x81),
            CodecConfig::Mpeg2SequenceHeader(_) | CodecConfig::Vc1(_) => {
                return Err(Error::Unsupported("video other than H.264, HEVC and AV1"));
            }
        };
        if self.config.bytes().first() != Some(&version) {
            return Err(Error::Invalid("not a decoder configuration record"));
        }
        if self.width == 0 || self.height == 0 {
            return Err(Error::Invalid("the picture is empty"));
        }
        write_box(out, kind, |out| {
            out.extend_from_slice(&[0; 6]);
            put_u16(out, 1); // data reference index
            out.extend_from_slice(&[0; 16]);
            put_u16(out, self.width);
            put_u16(out, self.height);
            put_u32(out, 0x0048_0000); // 72 dpi
            put_u32(out, 0x0048_0000);
            put_u32(out, 0);
            put_u16(out, 1); // frames per sample
            out.extend_from_slice(&[0; 32]); // compressor name
            put_u16(out, 0x0018); // depth: colour without alpha
            put_u16(out, 0xFFFF); // pre-defined
            write_box(out, config_kind, |out| {
                out.extend_from_slice(self.config.bytes());
                Ok(())
            })?;
            if let Some(color) = self.color {
                write_box(out, *b"colr", |out| {
                    out.extend_from_slice(b"nclx");
                    put_u16(out, color.primaries.h273().into());
                    put_u16(out, color.transfer.h273().into());
                    put_u16(out, color.matrix.h273().into());
                    out.push(u8::from(color.range == ColorRange::Full) << 7);
                    Ok(())
                })?;
            }
            if self.sample_aspect != Rational::ONE {
                write_box(out, *b"pasp", |out| {
                    put_u32(out, self.sample_aspect.num());
                    put_u32(out, self.sample_aspect.den());
                    Ok(())
                })?;
            }
            Ok(())
        })
    }
}

/// An AAC track's sound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AacConfig {
    /// The `AudioSpecificConfig` (ISO/IEC 14496-3).
    pub audio_specific_config: Vec<u8>,
    /// The number of channels.
    pub channels: u16,
    /// The sample rate in Hz.
    pub sample_rate: u32,
    /// The average bits per second, zero when unknown.
    pub bitrate: u32,
}

impl AacConfig {
    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        if self.audio_specific_config.len() < 2 {
            return Err(Error::Invalid("not an AudioSpecificConfig"));
        }
        write_box(out, *b"mp4a", |out| {
            audio_entry(out, self.channels, self.sample_rate)?;
            write_full_box(out, *b"esds", 0, 0, |out| {
                let mut decoder = vec![
                    0x40,          // MPEG-4 audio
                    0x05 << 2 | 1, // an audio stream, and a reserved bit
                    0,
                    0,
                    0, // buffer size: unknown
                ];
                put_u32(&mut decoder, self.bitrate); // maximum
                put_u32(&mut decoder, self.bitrate); // average
                put_descriptor(
                    &mut decoder,
                    descriptor::DECODER_SPECIFIC,
                    &self.audio_specific_config,
                )?;
                // Stream id 0 (the track says which), and no flags
                let mut stream = vec![0, 0, 0];
                put_descriptor(&mut stream, descriptor::DECODER_CONFIG, &decoder)?;
                // Predefined for use in MP4 files
                put_descriptor(&mut stream, descriptor::SYNC_LAYER, &[2])?;
                put_descriptor(out, descriptor::ES, &stream)
            })
        })
    }
}

/// An Opus track's sound: the fields of its identification header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpusConfig {
    /// The number of channels.
    pub channels: u8,
    /// How many samples at 48 kHz to discard from the start of the decoder's output. Players
    /// go by the track's edit, so give it one that starts there ([`crate::Edit::start`]).
    pub pre_skip: u16,
    /// The sample rate of the sound before encoding, zero when unknown. For information only.
    pub input_sample_rate: u32,
    /// The gain to apply when decoding, in 1/256 dB.
    pub output_gain: i16,
    /// How streams make up the channels; `None` for mono or stereo in one stream (family 0).
    pub mapping: Option<OpusMapping>,
}

/// How the streams of multichannel Opus make up its channels (RFC 7845, 5.1.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpusMapping {
    /// The channel mapping family, not 0.
    pub family: u8,
    /// The number of streams in each packet.
    pub streams: u8,
    /// How many of the streams, the first ones, are stereo.
    pub coupled_streams: u8,
    /// For each channel, the decoded channel it is taken from.
    pub channel_mapping: Vec<u8>,
}

impl OpusConfig {
    /// Stereo with `pre_skip` samples to discard, encoded from 48 kHz.
    #[must_use]
    pub const fn stereo(pre_skip: u16) -> Self {
        Self {
            channels: 2,
            pre_skip,
            input_sample_rate: OPUS_SAMPLE_RATE,
            output_gain: 0,
            mapping: None,
        }
    }

    /// Reads an `OpusHead` identification header (RFC 7845, 5.1), as Ogg and Matroska store.
    ///
    /// # Errors
    ///
    /// * If `head` is not one, or is inconsistent
    pub fn from_opus_head(head: &[u8]) -> Result<Self> {
        const INVALID: Error = Error::Invalid("not an OpusHead header");
        let Some((
            [
                b'O',
                b'p',
                b'u',
                b's',
                b'H',
                b'e',
                b'a',
                b'd',
                version,
                channels,
                skip0,
                skip1,
                rate0,
                rate1,
                rate2,
                rate3,
                gain0,
                gain1,
                family,
            ],
            rest,
        )) = head.split_first_chunk::<19>()
        else {
            return Err(INVALID);
        };
        // Versions of the same major half are compatible
        if version >> 4 != 0 {
            return Err(Error::Unsupported("a newer version of OpusHead"));
        }
        let mapping = match (*family, rest) {
            (0, _) => None,
            (family, [streams, coupled_streams, rest @ ..]) => Some(OpusMapping {
                family,
                streams: *streams,
                coupled_streams: *coupled_streams,
                channel_mapping: rest.get(..usize::from(*channels)).ok_or(INVALID)?.to_vec(),
            }),
            _ => return Err(INVALID),
        };
        let config = Self {
            channels: *channels,
            pre_skip: u16::from_le_bytes([*skip0, *skip1]),
            input_sample_rate: u32::from_le_bytes([*rate0, *rate1, *rate2, *rate3]),
            output_gain: i16::from_le_bytes([*gain0, *gain1]),
            mapping,
        };
        config.validate()?;
        Ok(config)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let valid = self.mapping.as_ref().map_or_else(
            || matches!(self.channels, 1 | 2),
            |mapping| {
                let decoded = u16::from(mapping.streams) + u16::from(mapping.coupled_streams);
                mapping.family != 0
                    && self.channels != 0
                    && mapping.streams != 0
                    && mapping.coupled_streams <= mapping.streams
                    && mapping.channel_mapping.len() == usize::from(self.channels)
                    // 255 is a silent channel
                    && mapping
                        .channel_mapping
                        .iter()
                        .all(|x| *x == u8::MAX || u16::from(*x) < decoded)
            },
        );
        if valid {
            Ok(())
        } else {
            Err(Error::Invalid("the Opus channels do not add up"))
        }
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        self.validate()?;
        write_box(out, *b"Opus", |out| {
            audio_entry(out, self.channels.into(), OPUS_SAMPLE_RATE)?;
            write_box(out, *b"dOps", |out| {
                // Like OpusHead, but big-endian, and with version 0
                out.push(0);
                out.push(self.channels);
                put_u16(out, self.pre_skip);
                put_u32(out, self.input_sample_rate);
                out.extend_from_slice(&self.output_gain.to_be_bytes());
                if let Some(mapping) = &self.mapping {
                    out.extend([mapping.family, mapping.streams, mapping.coupled_streams]);
                    out.extend_from_slice(&mapping.channel_mapping);
                } else {
                    out.push(0);
                }
                Ok(())
            })
        })
    }
}

/// Writes the fields every audio sample entry starts with.
fn audio_entry(out: &mut Vec<u8>, channels: u16, sample_rate: u32) -> Result<()> {
    if channels == 0 || sample_rate == 0 {
        return Err(Error::Invalid("audio without channels or a sample rate"));
    }
    out.extend_from_slice(&[0; 6]);
    put_u16(out, 1); // data reference index
    out.extend_from_slice(&[0; 8]);
    put_u16(out, channels);
    put_u16(out, 16); // bits per sample, whatever the codec
    put_u32(out, 0);
    // 16.16 fixed point; the decoder's configuration has rates too high for it
    put_u32(
        out,
        u16::try_from(sample_rate).map_or(0, |x| u32::from(x) << 16),
    );
    Ok(())
}

/// Writes an MPEG-4 descriptor.
fn put_descriptor(out: &mut Vec<u8>, tag: u8, data: &[u8]) -> Result<()> {
    let length = data.len();
    if length >= 1 << 28 {
        return Err(Error::Invalid("the decoder configuration is too large"));
    }
    out.push(tag);
    // Seven bits a byte, with a flag on all but the last
    for shift in [21, 14, 7] {
        if length >> shift != 0 {
            out.push(0x80 | u8::try_from(length >> shift & 0x7F).unwrap_or(0));
        }
    }
    out.push(u8::try_from(length & 0x7F).unwrap_or(0));
    out.extend_from_slice(data);
    Ok(())
}
