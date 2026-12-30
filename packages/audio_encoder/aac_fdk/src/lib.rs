//! AAC-LC encoding with fdk-aac, behind an interface that doesn't mention it.
//!
//! This crate is the only one that depends on `fdk-aac`. It turns interleaved 16-bit PCM
//! into access units; the pipeline nodes around it are `moosicbox_audio_encoder`'s.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use fdk_aac::enc::{
    AudioObjectType, BitRate, ChannelMode, Encoder, EncoderError, EncoderParams, Transport,
};

/// The sample rates AAC-LC has.
pub const SAMPLE_RATES: &[u32] = &[
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 64_000, 88_200, 96_000,
];

/// Why encoding failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AacError {
    /// The encoder takes one or two channels.
    #[error("AAC takes mono or stereo, not {0} channels")]
    Channels(u16),
    /// Input was not whole frames of every channel.
    #[error("{0} samples are not whole frames")]
    PartialFrame(usize),
    /// The library refused.
    #[error("fdk-aac: {0}")]
    Library(String),
}

impl From<EncoderError> for AacError {
    fn from(error: EncoderError) -> Self {
        Self::Library(error.to_string())
    }
}

/// How access units are framed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AacFraming {
    /// Not at all: a container keeps them apart and carries the `AudioSpecificConfig`.
    Raw,
    /// Each in an ADTS frame, which describes itself.
    Adts,
}

/// What to encode, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AacConfig {
    /// Frames per second, one of [`SAMPLE_RATES`].
    pub sample_rate: u32,
    /// One or two.
    pub channels: u16,
    /// Bits per second, constant; `None` for the best variable bitrate mode.
    pub bitrate: Option<u32>,
    /// The framing.
    pub framing: AacFraming,
}

/// An AAC-LC encoder.
pub struct FdkAacEncoder {
    encoder: Encoder,
    channels: usize,
    frame_length: usize,
    delay: usize,
    specific_config: Vec<u8>,
    output: Vec<u8>,
}

impl FdkAacEncoder {
    /// An encoder for `config`.
    ///
    /// # Errors
    ///
    /// * [`AacError::Channels`] if it is neither mono nor stereo
    /// * [`AacError::Library`] if fdk-aac refuses the rate or the bitrate
    pub fn new(config: AacConfig) -> Result<Self, AacError> {
        let encoder = Encoder::new(EncoderParams {
            audio_object_type: AudioObjectType::Mpeg4LowComplexity,
            bit_rate: config.bitrate.map_or(BitRate::VbrVeryHigh, BitRate::Cbr),
            sample_rate: config.sample_rate,
            transport: match config.framing {
                AacFraming::Raw => Transport::Raw,
                AacFraming::Adts => Transport::Adts,
            },
            channels: match config.channels {
                1 => ChannelMode::Mono,
                2 => ChannelMode::Stereo,
                other => return Err(AacError::Channels(other)),
            },
        })?;
        let info = encoder.info()?;
        let size = (info.confSize as usize).min(info.confBuf.len());
        let channels = usize::from(config.channels);
        Ok(Self {
            encoder,
            channels,
            frame_length: info.frameLength as usize,
            delay: info.nDelay as usize,
            specific_config: info.confBuf[..size].to_vec(),
            // More than an access unit can be (6 144 bits per channel).
            output: vec![0; 8_192 * channels],
        })
    }

    /// Frames per access unit.
    #[must_use]
    pub const fn frame_length(&self) -> usize {
        self.frame_length
    }

    /// Frames of silence the encoder puts before the audio: a decoder's output starts with
    /// this many frames that aren't the input's.
    #[must_use]
    pub const fn delay(&self) -> usize {
        self.delay
    }

    /// The MPEG-4 `AudioSpecificConfig` of the stream.
    #[must_use]
    pub fn audio_specific_config(&self) -> &[u8] {
        &self.specific_config
    }

    /// Encodes interleaved samples, passing each access unit completed to `emit`. Input that
    /// doesn't fill one is kept for the next call.
    ///
    /// The encoder has no flush: to end a stream, encode silence covering the
    /// [delay](Self::delay) and the rest of the last frame.
    ///
    /// # Errors
    ///
    /// * [`AacError::PartialFrame`] if `pcm` is not whole frames
    /// * [`AacError::Library`] if encoding fails
    pub fn encode(&mut self, pcm: &[i16], mut emit: impl FnMut(&[u8])) -> Result<(), AacError> {
        if !pcm.len().is_multiple_of(self.channels) {
            return Err(AacError::PartialFrame(pcm.len()));
        }
        let mut input = pcm;
        while !input.is_empty() {
            let info = self.encoder.encode(input, &mut self.output)?;
            if info.output_size > 0 {
                emit(&self.output[..info.output_size]);
            }
            input = &input[info.input_consumed.min(input.len())..];
            if info.input_consumed == 0 && info.output_size == 0 {
                return Err(AacError::Library("the encoder takes no input".to_string()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn config(sample_rate: u32, channels: u16, framing: AacFraming) -> AacConfig {
        AacConfig {
            sample_rate,
            channels,
            bitrate: Some(96_000),
            framing,
        }
    }

    #[test]
    fn the_specific_config_describes_the_stream() {
        // 5 bits object type (2, LC), 4 bits rate index, 4 bits channels, 3 zero bits.
        for (rate, index) in [(48_000, 3), (44_100, 4), (32_000, 5), (24_000, 6)] {
            for channels in [1, 2] {
                let encoder = FdkAacEncoder::new(config(rate, channels, AacFraming::Raw)).unwrap();
                let bits = 2 << 11 | index << 7 | channels << 3;
                assert_eq!(
                    encoder.audio_specific_config(),
                    bits.to_be_bytes(),
                    "{rate} Hz, {channels} channels"
                );
                assert_eq!((encoder.frame_length(), encoder.delay()), (1_024, 2_048));
            }
        }
    }

    #[test]
    fn units_are_the_same_raw_and_in_adts() {
        #[allow(clippy::cast_possible_truncation)]
        let pcm: Vec<i16> = (0..10_240)
            .map(|i| ((f64::from(i) * 0.05).sin() * 8_000.0) as i16)
            .collect();
        let encode = |framing| {
            let mut encoder = FdkAacEncoder::new(config(48_000, 2, framing)).unwrap();
            let mut units = vec![];
            // Chunks that don't line up with access units.
            for chunk in pcm.chunks(1_234) {
                encoder
                    .encode(chunk, |unit| units.push(unit.to_vec()))
                    .unwrap();
            }
            units
        };
        let raw = encode(AacFraming::Raw);
        let adts = encode(AacFraming::Adts);
        assert_eq!((raw.len(), adts.len()), (5, 5));
        assert_eq!(
            raw.iter().map(Vec::len).min().map(|len| len > 0),
            Some(true)
        );
        for frame in &adts {
            assert_eq!((frame[0], frame[1] & 0xf0), (0xff, 0xf0));
        }
    }

    #[test]
    fn what_it_cannot_encode_is_an_error() {
        assert_eq!(
            FdkAacEncoder::new(config(48_000, 6, AacFraming::Raw)).err(),
            Some(AacError::Channels(6))
        );
        assert!(matches!(
            FdkAacEncoder::new(config(12_345, 2, AacFraming::Raw)),
            Err(AacError::Library(_))
        ));
        let mut encoder = FdkAacEncoder::new(config(48_000, 2, AacFraming::Raw)).unwrap();
        assert_eq!(
            encoder.encode(&[0; 3], |_| ()),
            Err(AacError::PartialFrame(3))
        );
    }
}
