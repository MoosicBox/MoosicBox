//! The decoder behind the audio pipeline's codec trait.

use moosicbox_audio_pipeline::{
    CodecPrivate, ErrorKind, PipelineError, Result,
    models::{Codec, PacketFormat, SampleFormat, StreamSpec},
    nodes::{AudioDecoderFactory, AudioPacketDecoder, DecodedAudio},
};

use crate::{Decoder, TrueHdError, sync::unit_size};

/// Opens [`TrueHdPacketDecoder`] for [`Codec::TrueHd`].
#[derive(Debug, Clone, Copy, Default)]
pub struct TrueHdDecoderFactory;

impl AudioDecoderFactory for TrueHdDecoderFactory {
    fn name(&self) -> &'static str {
        "truehd"
    }

    fn supports(&self, format: &PacketFormat) -> bool {
        format.codec == Codec::TrueHd
    }

    fn open(
        &self,
        format: &PacketFormat,
        _private: Option<&CodecPrivate>,
    ) -> Result<Box<dyn AudioPacketDecoder>> {
        if self.supports(format) {
            Ok(Box::new(TrueHdPacketDecoder::default()))
        } else {
            Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!("{:?} is not TrueHD", format.codec),
            ))
        }
    }
}

/// Decodes packets of one or more whole access units, as containers hold them.
///
/// Until the first packet, a stream has the format its container announces.
#[derive(Debug, Default)]
pub struct TrueHdPacketDecoder {
    decoder: Decoder,
    /// The format and length of the last access unit, unless a seek came after it.
    last: Option<(StreamSpec, usize)>,
    /// Whether the decoder has shown that it understands the stream.
    decoded: bool,
}

impl TrueHdPacketDecoder {
    fn error(&self, error: TrueHdError) -> PipelineError {
        let kind = match error {
            TrueHdError::Unsupported(_) if !self.decoded => ErrorKind::Unsupported,
            _ => ErrorKind::Decode,
        };
        PipelineError::new(kind, error.to_string())
    }
}

impl AudioPacketDecoder for TrueHdPacketDecoder {
    fn name(&self) -> &'static str {
        "truehd"
    }

    fn decode(&mut self, packet: &[u8], output: &mut DecodedAudio) -> Result<()> {
        let mut rest = packet;
        while !rest.is_empty() {
            let split = unit_size(rest)
                .and_then(|size| rest.split_at_checked(size).ok_or(TrueHdError::Truncated));
            let (unit, after) = match split {
                Ok(split) => split,
                Err(error) => {
                    self.decoder.interrupt();
                    return Err(self.error(error));
                }
            };
            rest = after;
            let frame = match self.decoder.decode(unit) {
                Ok(frame) => frame,
                Err(error) => return Err(self.error(error)),
            };
            let Some(frame) = frame else {
                // After damage, silence keeps the time until decoding can start again.
                if let Some((spec, samples)) = self.last {
                    drop(output.extend(spec, samples)?);
                }
                continue;
            };
            let spec = StreamSpec::new(
                frame.sample_rate,
                frame.layout,
                if frame.resolution <= 16 {
                    SampleFormat::S16
                } else {
                    SampleFormat::S24
                },
            );
            let planes = output.extend(spec, frame.samples)?;
            for (out, plane) in planes.zip(frame.planes()) {
                for (out, &sample) in out.iter_mut().zip(*plane) {
                    #[allow(clippy::cast_precision_loss)] // 24 bits fit an `f32`
                    let sample = sample as f32 / 8_388_608.0;
                    *out = sample;
                }
            }
            self.decoded = true;
            self.last = Some((spec, frame.samples));
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.decoder.reset();
        self.last = None;
    }
}
