//! AAC-LC: in ADTS frames, and as access units without a container.

use std::num::NonZeroU32;

use moosicbox_audio_encoder_aac_fdk::{AacConfig, AacFraming, FdkAacEncoder, SAMPLE_RATES};
use moosicbox_audio_pipeline::{
    AudioBlock, CodecPrivate, EncodedPacket,
    models::{AudioCodecConfig, Codec, Format, PacketFormat},
};

use super::{
    ByteOut, ChannelLayout, Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, OutputFormat,
    PortKind, Processor, Result, StreamEvent, StreamSpec, bitrate, byte_format, encode_error,
    packets::PacketTimeline, pcm_spec, processor_descriptor, require,
};

const LAYOUTS: &[ChannelLayout] = &[ChannelLayout::Mono, ChannelLayout::Stereo];

/// An encoder and what was fed to it.
struct Running {
    encoder: FdkAacEncoder,
    pcm: Vec<i16>,
    /// Frames of audio encoded (not the silence that ends it).
    frames: u64,
}

impl Running {
    fn new(
        bitrate: Option<u32>,
        sample_rate: u32,
        channels: u16,
        framing: AacFraming,
    ) -> Result<Self> {
        let encoder = FdkAacEncoder::new(AacConfig {
            sample_rate,
            channels,
            bitrate,
            framing,
        })
        .map_err(|e| encode_error(format!("AAC: {e}")))?;
        Ok(Self {
            encoder,
            pcm: Vec::new(),
            frames: 0,
        })
    }

    fn write(&mut self, block: &AudioBlock, emit: impl FnMut(&[u8])) -> Result<()> {
        self.pcm.resize(block.frames() * block.channels(), 0);
        block.write_interleaved(&mut self.pcm);
        self.frames += block.frames() as u64;
        self.encoder
            .encode(&self.pcm, emit)
            .map_err(|e| encode_error(format!("AAC: {e}")))
    }

    /// Ends the stream with silence covering the encoder's delay and the last frame.
    fn finish(&mut self, channels: usize, emit: impl FnMut(&[u8])) -> Result<()> {
        if self.frames == 0 {
            return Ok(());
        }
        let frame = self.encoder.frame_length() as u64;
        let end = (self.frames + self.encoder.delay() as u64).div_ceil(frame) * frame;
        let silence = usize::try_from(end - self.frames).map_err(encode_error)?;
        self.frames = 0;
        self.pcm.clear();
        self.pcm.resize(silence * channels, 0);
        self.encoder
            .encode(&self.pcm, emit)
            .map_err(|e| encode_error(format!("AAC: {e}")))
    }
}

/// AAC-LC in ADTS frames (fdk-aac).
pub struct AacEncoder {
    format: OutputFormat,
    running: Option<Running>,
    channels: usize,
    output: ByteOut,
}

/// How many samples (per channel) of silence the encoder puts before the audio: the
/// decoded stream starts with this many priming samples, then the audio.
///
/// # Errors
///
/// * If fdk-aac refuses the rate, channel count or bitrate
pub fn priming_samples(format: &OutputFormat, sample_rate: u32, channels: u16) -> Result<u32> {
    let running = Running::new(
        bitrate(format),
        sample_rate,
        channels.min(2),
        AacFraming::Adts,
    )?;
    u32::try_from(running.encoder.delay()).map_err(encode_error)
}

impl AacEncoder {
    pub const fn new(format: OutputFormat) -> Self {
        Self {
            format,
            running: None,
            channels: 2,
            output: ByteOut::starting_at(0, 0),
        }
    }

    fn running(&mut self) -> Result<&mut Running> {
        self.running
            .as_mut()
            .ok_or_else(|| encode_error("the AAC encoder was not configured"))
    }
}

impl Processor for AacEncoder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("aac_encoder", PortKind::Pcm, PortKind::Bytes)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        if let Some(constraint) = require(&spec, Some(SAMPLE_RATES), Some(LAYOUTS)) {
            return Ok(Negotiated::Requires(constraint));
        }
        self.channels = usize::from(spec.channels.count());
        self.running = Some(Running::new(
            bitrate(&self.format),
            spec.sample_rate,
            spec.channels.count(),
            AacFraming::Adts,
        )?);
        Ok(Negotiated::Output(byte_format(&self.format)))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            return Err(encode_error("an encoder takes decoded audio"));
        };
        let mut bytes = vec![];
        self.running()?
            .write(&block, |unit| bytes.extend_from_slice(unit))?;
        self.output.emit(out, bytes)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::EndOfStream) && self.running.is_some() {
            let mut bytes = vec![];
            let channels = self.channels;
            self.running()?
                .finish(channels, |unit| bytes.extend_from_slice(unit))?;
            self.output.emit(out, bytes)?;
        }
        out.emit_event(event.clone())
    }
}

/// Encodes decoded audio to AAC-LC access units, for a muxer to frame.
///
/// * Mono and stereo at any AAC rate; anything else is converted first.
/// * The output format carries the stream's
///   [`AudioCodecConfig::AudioSpecificConfig`] in its private data.
/// * Packets are positioned on the stream's sample clock, 1024 frames each. The encoder's
///   delay is `trim_start` of the first packets (all of a packet that is nothing but
///   delay), and the padding past the end of the audio the last one's `trim_end`, so the
///   packets hold exactly the input's frames.
/// * After a seek, encoding starts over at the new position with the same configuration.
pub struct AacPacketEncoder {
    bitrate: Option<u32>,
    spec: Option<StreamSpec>,
    running: Option<(Running, PacketTimeline)>,
    packets: Vec<EncodedPacket>,
}

impl AacPacketEncoder {
    /// An encoder at a constant `bitrate` in bits per second, or fdk-aac's best variable
    /// bitrate mode.
    #[must_use]
    pub const fn new(bitrate: Option<u32>) -> Self {
        Self {
            bitrate,
            spec: None,
            running: None,
            packets: Vec::new(),
        }
    }

    fn open(&mut self, spec: StreamSpec) -> Result<()> {
        let rate = NonZeroU32::new(spec.sample_rate).ok_or_else(|| encode_error("0 Hz"))?;
        let running = Running::new(
            self.bitrate,
            spec.sample_rate,
            spec.channels.count(),
            AacFraming::Raw,
        )?;
        let timeline = PacketTimeline::new(rate, running.encoder.delay() as u64);
        self.running = Some((running, timeline));
        self.spec = Some(spec);
        Ok(())
    }

    fn drain(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        for packet in self.packets.drain(..) {
            out.emit(Data::Packet(packet))?;
        }
        Ok(())
    }
}

/// The length of an access unit as packets count it.
fn duration(encoder: &FdkAacEncoder) -> u32 {
    u32::try_from(encoder.frame_length()).unwrap_or(u32::MAX)
}

impl Processor for AacPacketEncoder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("aac_packet_encoder", PortKind::Pcm, PortKind::Packets)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        if let Some(constraint) = require(&spec, Some(SAMPLE_RATES), Some(LAYOUTS)) {
            return Ok(Negotiated::Requires(constraint));
        }
        // The same signal announced again (its source changed, say) stays one stream.
        if !self
            .spec
            .is_some_and(|current| current.same_signal_shape(&spec))
        {
            self.open(spec)?;
        }
        let (running, _) = self
            .running
            .as_ref()
            .ok_or_else(|| encode_error("the AAC encoder was not configured"))?;
        let config = running.encoder.audio_specific_config().to_vec();
        let format = PacketFormat {
            codec: Codec::Aac,
            spec,
            frames_per_packet: Some(duration(&running.encoder)),
        };
        Ok(Negotiated::Output(
            FormatInfo::new(Format::Packets(format)).with_private(CodecPrivate::new(
                AudioCodecConfig::AudioSpecificConfig(config),
            )),
        ))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            return Err(encode_error("an encoder takes decoded audio"));
        };
        let (running, timeline) = self
            .running
            .as_mut()
            .ok_or_else(|| encode_error("the AAC encoder was not configured"))?;
        timeline.enter(&block);
        let duration = duration(&running.encoder);
        let packets = &mut self.packets;
        running.write(&block, |unit| {
            packets.push(timeline.stamp(unit.to_vec(), duration));
        })?;
        self.drain(out)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        match event {
            StreamEvent::EndOfStream => {
                if let (Some((running, timeline)), Some(spec)) = (&mut self.running, self.spec) {
                    let frames = running.frames;
                    let duration = duration(&running.encoder);
                    let packets = &mut self.packets;
                    running.finish(usize::from(spec.channels.count()), |unit| {
                        packets.push(timeline.stamp(unit.to_vec(), duration));
                    })?;
                    timeline.end(packets, frames);
                    self.drain(out)?;
                }
            }
            StreamEvent::Discontinuity { .. } => {
                if let Some(spec) = self.spec {
                    self.open(spec)?;
                }
            }
            _ => {}
        }
        out.emit_event(event.clone())
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline::models::RateControl;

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
