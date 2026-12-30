//! The decoder behind the audio pipeline's codec trait.

use moosicbox_audio_pipeline::{
    CodecPrivate, ErrorKind, PipelineError, Result,
    models::{Codec, PacketFormat, SampleFormat, StreamSpec},
    nodes::{AudioDecoderFactory, AudioPacketDecoder, DecodedAudio},
};

use crate::{Decoder, DtsError, core::SYNC as CORE_SYNC, exss, splitter::frame_size};

/// Opens [`DtsPacketDecoder`] for [`Codec::Dts`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DtsDecoderFactory;

impl AudioDecoderFactory for DtsDecoderFactory {
    fn name(&self) -> &'static str {
        "dts"
    }

    fn supports(&self, format: &PacketFormat) -> bool {
        format.codec == Codec::Dts
    }

    fn open(
        &self,
        format: &PacketFormat,
        _private: Option<&CodecPrivate>,
    ) -> Result<Box<dyn AudioPacketDecoder>> {
        if self.supports(format) {
            Ok(Box::new(DtsPacketDecoder::default()))
        } else {
            Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!("{:?} is not DTS", format.codec),
            ))
        }
    }
}

/// Decodes packets of one or more whole frames, as containers hold them.
///
/// Until the first packet, a stream has the format its container announces, which often is that
/// of the core alone.
#[derive(Debug, Default)]
pub struct DtsPacketDecoder {
    decoder: Decoder,
    /// Whether the decoder has shown that it understands the stream.
    decoded: bool,
}

impl DtsPacketDecoder {
    fn error(&self, error: DtsError) -> PipelineError {
        let kind = match error {
            DtsError::Unsupported(_) if !self.decoded => ErrorKind::Unsupported,
            _ => ErrorKind::Decode,
        };
        PipelineError::new(kind, error.to_string())
    }
}

impl AudioPacketDecoder for DtsPacketDecoder {
    fn name(&self) -> &'static str {
        "dts"
    }

    fn decode(&mut self, packet: &[u8], output: &mut DecodedAudio) -> Result<()> {
        let mut rest = packet;
        let mut frames = 0;
        while !rest.is_empty() {
            let size = match frame_size(rest, true) {
                Ok(size) => size.unwrap_or(rest.len()),
                // The core may be complete.
                Err(DtsError::Truncated) => rest.len(),
                // Padding.
                Err(_) if frames > 0 && !starts_frame(rest) => break,
                Err(error) => return Err(self.error(error)),
            };
            let (frame, after) = rest.split_at(size);
            rest = after;
            frames += 1;
            match self.decoder.decode(frame) {
                Ok(Some(frame)) => {
                    self.decoded = true;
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
                    for (out, plane) in planes.zip(&frame.planes) {
                        for (out, sample) in out.iter_mut().zip(plane.samples()) {
                            #[allow(clippy::cast_precision_loss)] // 24 bits fit an `f32`
                            let sample = sample as f32 / 8_388_608.0;
                            *out = sample;
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => return Err(self.error(error)),
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.decoder.reset();
    }
}

fn starts_frame(data: &[u8]) -> bool {
    data.starts_with(&CORE_SYNC.to_be_bytes()) || data.starts_with(&exss::SYNC.to_be_bytes())
}
