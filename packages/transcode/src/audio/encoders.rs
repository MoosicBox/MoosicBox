//! `moosicbox_audio_encoder`'s packet encoders as a backend.

use moosicbox_audio_encoder::pipeline::packet_encoder;
#[cfg(feature = "opus")]
use moosicbox_audio_encoder::pipeline::{OpusPacketEncoder, opus::OpusSettings};
use moosicbox_audio_pipeline::{
    Chain, Data, ErrorKind, FormatInfo, Item, PipelineError, Processor, Result, StreamEvent,
    models::{
        AudioCodecConfig, Codec, Format, OutputFormat, PortKind, RateControl, SampleFormat,
        StreamSpec,
    },
    nodes::{CaptureSink, ToneSource},
};
use moosicbox_mp4::{AacConfig, OpusConfig, SampleEntry};
use moosicbox_transcode_models::{AudioRendition, AudioRenditionCodec};

use super::{
    RATE,
    backend::{AudioEncoderFactory, AudioEncoding},
};

/// Packets' worth of silence that tells an encoder's delay: more than any has.
const PROBE_PACKETS: u64 = 4;

/// The encoders of `moosicbox_audio_encoder`: Opus and AAC-LC, each with the feature of its
/// name.
#[derive(Debug, Clone, Copy, Default)]
pub struct PacketEncoderFactory;

impl AudioEncoderFactory for PacketEncoderFactory {
    fn name(&self) -> &'static str {
        "moosicbox_audio_encoder"
    }

    fn describe(&self, rendition: &AudioRendition) -> Result<Option<AudioEncoding>> {
        format_of(rendition)
            .map(|format| probe(&format, rendition))
            .transpose()
    }

    fn open(&self, rendition: &AudioRendition, splices: [u64; 2]) -> Result<Box<dyn Processor>> {
        let format = format_of(rendition).ok_or_else(|| {
            PipelineError::new(ErrorKind::Unsupported, "the codec is not in this build")
        })?;
        #[cfg(feature = "opus")]
        if format.codec == Codec::Opus {
            // Its packets predict from the ones before.
            let settings = OpusSettings::from_format(&format)?;
            return Ok(Box::new(
                OpusPacketEncoder::new(settings).with_splices(splices),
            ));
        }
        // AAC's overlap, but for the priming the encoder settles in.
        let _ = splices;
        packet_encoder(&format)
    }
}

/// The encoder's settings for `rendition`, if its codec is in this build.
fn format_of(rendition: &AudioRendition) -> Option<OutputFormat> {
    let codec = match rendition.codec {
        AudioRenditionCodec::Opus if cfg!(feature = "opus") => Codec::Opus,
        AudioRenditionCodec::Aac if cfg!(feature = "aac") => Codec::Aac,
        _ => return None,
    };
    let mut format = OutputFormat::new(codec);
    format.params.rate_control = Some(RateControl::ConstantBitrate {
        bits_per_second: bits_per_second(rendition),
    });
    Some(format)
}

const fn bits_per_second(rendition: &AudioRendition) -> u32 {
    rendition.kbps.get().saturating_mul(1_000)
}

/// Asks an encoder for its configuration and delay, which it tells only at work.
fn probe(format: &OutputFormat, rendition: &AudioRendition) -> Result<AudioEncoding> {
    let samples = u64::from(rendition.codec.packet_samples()) * PROBE_PACKETS;
    let spec = StreamSpec::new(RATE, rendition.layout, SampleFormat::F32);
    let (capture, captured) = CaptureSink::new(PortKind::Packets);
    let mut chain = Chain::new(ToneSource::silence(spec, samples)?);
    chain.push_boxed(packet_encoder(format)?);
    chain.into_segment(capture)?.run_to_end()?;
    let mut answered = None;
    let mut trimmed = 0;
    for item in captured.take() {
        match item {
            Item::Event(StreamEvent::Format(format)) => answered = Some(format),
            Item::Data(Data::Packet(packet)) => trimmed += packet.trim_start,
            _ => {}
        }
    }

    let refuse = |message: String| PipelineError::new(ErrorKind::Unsupported, message);
    let Some(FormatInfo {
        format: Format::Packets(packets),
        private: Some(private),
    }) = answered
    else {
        return Err(refuse("the encoder does not describe its packets".into()));
    };
    // The pipeline mixes to what an encoder takes, which is not what was asked for then.
    if packets.spec.channels != rendition.layout || packets.spec.sample_rate != RATE {
        return Err(refuse(format!(
            "{:?} in {:?} at {RATE} Hz: only in {:?} at {} Hz",
            rendition.codec, rendition.layout, packets.spec.channels, packets.spec.sample_rate
        )));
    }
    let entry = match private.downcast_ref() {
        Some(AudioCodecConfig::OpusHead(head)) => SampleEntry::Opus(
            OpusConfig::from_opus_head(head)
                .map_err(|error| PipelineError::from_source(ErrorKind::Internal, error))?,
        ),
        Some(AudioCodecConfig::AudioSpecificConfig(config)) => SampleEntry::Aac(AacConfig {
            audio_specific_config: config.clone(),
            channels: rendition.layout.count(),
            sample_rate: RATE,
            bitrate: bits_per_second(rendition),
        }),
        None => return Err(refuse("the encoder's configuration is unknown".into())),
    };
    Ok(AudioEncoding {
        entry,
        delay: trimmed,
    })
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use moosicbox_audio_pipeline::models::ChannelLayout;
    use moosicbox_transcode_models::RenditionId;
    use pretty_assertions::assert_eq;

    use super::*;

    fn rendition(codec: AudioRenditionCodec, layout: ChannelLayout) -> AudioRendition {
        AudioRendition {
            id: RenditionId::new("a").unwrap(),
            track: 1,
            codec,
            layout,
            kbps: NonZeroU32::new(128).unwrap(),
        }
    }

    #[cfg(feature = "opus")]
    #[test]
    fn opus_tells_its_pre_skip() {
        for layout in [ChannelLayout::Stereo, ChannelLayout::Surround5_1] {
            let rendition = rendition(AudioRenditionCodec::Opus, layout);
            let encoder = PacketEncoderFactory.describe(&rendition).unwrap().unwrap();
            let SampleEntry::Opus(config) = encoder.entry else {
                panic!("not Opus");
            };
            assert_eq!(u16::from(config.channels), layout.count());
            assert_eq!(u32::from(config.pre_skip), encoder.delay);
            assert!(encoder.delay > 0);
        }
    }

    #[cfg(feature = "aac")]
    #[test]
    fn aac_tells_its_delay_and_takes_no_surround() {
        let stereo = rendition(AudioRenditionCodec::Aac, ChannelLayout::Stereo);
        let encoder = PacketEncoderFactory.describe(&stereo).unwrap().unwrap();
        // AAC-LC, 48 kHz, two channels.
        assert!(
            matches!(encoder.entry, SampleEntry::Aac(x) if x.audio_specific_config == [0x11, 0x90])
        );
        assert_eq!(encoder.delay, 2_048);

        let surround = rendition(AudioRenditionCodec::Aac, ChannelLayout::Surround5_1);
        let error = PacketEncoderFactory.describe(&surround).err().unwrap();
        assert_eq!(error.kind, ErrorKind::Unsupported);
    }

    #[test]
    fn codecs_left_out_of_the_build_are_for_others() {
        for (codec, there) in [
            (AudioRenditionCodec::Opus, cfg!(feature = "opus")),
            (AudioRenditionCodec::Aac, cfg!(feature = "aac")),
        ] {
            let opened = PacketEncoderFactory.describe(&rendition(codec, ChannelLayout::Stereo));
            assert_eq!(opened.unwrap().is_some(), there);
        }
    }
}
