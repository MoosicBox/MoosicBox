//! AAC-LC in ADTS frames.

use fdk_aac::enc::{AudioObjectType, BitRate, ChannelMode, Encoder, EncoderParams, Transport};

use super::{
    ByteOut, ChannelLayout, Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, OutputFormat,
    PortKind, Processor, Result, StreamEvent, bitrate, byte_format, encode_error, pcm_spec,
    processor_descriptor, require,
};

const RATES: &[u32] = &[
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 64_000, 88_200, 96_000,
];
const LAYOUTS: &[ChannelLayout] = &[ChannelLayout::Mono, ChannelLayout::Stereo];

/// AAC-LC in ADTS frames (fdk-aac).
pub struct AacEncoder {
    format: OutputFormat,
    encoder: Option<Encoder>,
    channels: usize,
    pcm: Vec<i16>,
    scratch: Vec<u8>,
    samples_in: usize,
    output: ByteOut,
}

/// How many samples (per channel) of silence the encoder puts before the audio: the
/// decoded stream starts with this many priming samples, then the audio.
///
/// # Errors
///
/// * If fdk-aac refuses the rate, channel count or bitrate
pub fn priming_samples(format: &OutputFormat, sample_rate: u32, channels: u16) -> Result<u32> {
    let encoder = Encoder::new(EncoderParams {
        audio_object_type: AudioObjectType::Mpeg4LowComplexity,
        bit_rate: bitrate(format).map_or(BitRate::VbrVeryHigh, BitRate::Cbr),
        sample_rate,
        transport: Transport::Adts,
        channels: if channels == 1 {
            ChannelMode::Mono
        } else {
            ChannelMode::Stereo
        },
    })
    .map_err(|e| encode_error(format!("AAC: {e:?}")))?;
    let info = encoder
        .info()
        .map_err(|e| encode_error(format!("AAC: {e:?}")))?;
    Ok(info.nDelay)
}

impl AacEncoder {
    pub const fn new(format: OutputFormat) -> Self {
        Self {
            format,
            encoder: None,
            channels: 2,
            pcm: Vec::new(),
            scratch: Vec::new(),
            samples_in: 0,
            output: ByteOut::starting_at(0, 0),
        }
    }

    fn encode(&mut self, out: &mut Emitter<'_>, samples: &[i16]) -> Result<()> {
        let encoder = self
            .encoder
            .as_ref()
            .ok_or_else(|| encode_error("the AAC encoder was not configured"))?;
        let mut input = samples;
        let mut frames = vec![];
        self.scratch.resize(8_192 * self.channels, 0);
        loop {
            let info = encoder
                .encode(input, &mut self.scratch)
                .map_err(|e| encode_error(format!("AAC: {e:?}")))?;
            frames.extend_from_slice(&self.scratch[..info.output_size]);
            input = &input[info.input_consumed.min(input.len())..];
            if input.is_empty() || (info.input_consumed == 0 && info.output_size == 0) {
                break;
            }
        }
        self.output.emit(out, frames)
    }
}

impl Processor for AacEncoder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("aac_encoder", PortKind::Pcm, PortKind::Bytes)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        if let Some(constraint) = require(&spec, Some(RATES), Some(LAYOUTS)) {
            return Ok(Negotiated::Requires(constraint));
        }
        self.channels = usize::from(spec.channels.count());
        let encoder = Encoder::new(EncoderParams {
            audio_object_type: AudioObjectType::Mpeg4LowComplexity,
            bit_rate: bitrate(&self.format).map_or(BitRate::VbrVeryHigh, BitRate::Cbr),
            sample_rate: spec.sample_rate,
            transport: Transport::Adts,
            channels: if self.channels == 1 {
                ChannelMode::Mono
            } else {
                ChannelMode::Stereo
            },
        })
        .map_err(|e| encode_error(format!("AAC: {e:?}")))?;
        self.encoder = Some(encoder);
        Ok(Negotiated::Output(byte_format(&self.format)))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            return Err(encode_error("an encoder takes decoded audio"));
        };
        let mut pcm = std::mem::take(&mut self.pcm);
        pcm.resize(block.frames() * block.channels(), 0);
        block.write_interleaved(&mut pcm);
        self.samples_in += pcm.len();
        let result = self.encode(out, &pcm);
        self.pcm = pcm;
        result
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::EndOfStream) && self.samples_in > 0 {
            // fdk-aac has no flush: feed silence to cover its delay and the last frame.
            let info = self
                .encoder
                .as_ref()
                .ok_or_else(|| encode_error("the AAC encoder was not configured"))?
                .info()
                .map_err(|e| encode_error(format!("AAC: {e:?}")))?;
            let frame = info.frameLength as usize * self.channels;
            let delay = info.nDelay as usize * self.channels;
            let padded = (self.samples_in + delay).div_ceil(frame) * frame;
            let silence = vec![0i16; padded - self.samples_in];
            self.encode(out, &silence)?;
            self.samples_in = 0;
        }
        out.emit_event(event.clone())
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline::models::{Codec, RateControl};

    use super::*;

    #[test]
    fn primes_with_two_frames_of_silence() {
        let mut format = OutputFormat::new(Codec::Aac);
        format.params.rate_control = Some(RateControl::ConstantBitrate {
            bits_per_second: 128_000,
        });

        assert_eq!(priming_samples(&format, 44_100, 2).unwrap(), 2_048);
        assert_eq!(priming_samples(&format, 48_000, 1).unwrap(), 2_048);
    }
}
