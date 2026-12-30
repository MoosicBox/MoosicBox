//! Opus packets without a container.

use std::{collections::BTreeSet, num::NonZeroU32};

use moosicbox_audio_pipeline::{
    CodecPrivate, EncodedPacket,
    models::{AudioCodecConfig, Codec, Format, PacketFormat},
};

use super::{
    Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, PortKind, Processor, Result,
    StreamEvent, StreamSpec, encode_error,
    opus::{OpusSettings, StreamPlan, interleave, plan_streams},
    packets::PacketTimeline,
    pcm_spec, processor_descriptor,
};
use crate::opus_stream::OpusPacketStream;

/// Opus positions and durations are always on this clock.
const CLOCK: NonZeroU32 = NonZeroU32::new(48_000).unwrap();

/// Encodes decoded audio to Opus packets, for a muxer to frame.
///
/// * Mono and stereo input is one stream; three to eight channels become a mapping family
///   one multistream with a surround bitrate split, exactly the packets the Ogg encoder
///   ([`OpusEncoder`](super::opus::OpusEncoder)) writes for the same settings.
/// * The output format carries the identification header as
///   [`AudioCodecConfig::OpusHead`] in its private data, with the exact pre-skip.
/// * Packets are positioned on Opus's 48 kHz clock and have a fixed duration. The pre-skip
///   is the first packet's `trim_start`, and the padding past the end of the audio the last
///   one's `trim_end`, so the packets hold exactly the input's frames.
/// * After a seek, encoding starts over at the new position with the same header.
pub struct OpusPacketEncoder {
    settings: OpusSettings,
    spec: Option<StreamSpec>,
    encoder: Option<Running>,
    splices: BTreeSet<u64>,
}

struct Running {
    stream: OpusPacketStream,
    order: Option<Vec<usize>>,
    timeline: PacketTimeline,
    pcm: Vec<f32>,
    packets: Vec<EncodedPacket>,
}

impl Running {
    fn new(stream: OpusPacketStream, order: Option<Vec<usize>>) -> Self {
        Self {
            timeline: PacketTimeline::new(CLOCK, u64::from(stream.head().pre_skip)),
            stream,
            order,
            pcm: Vec::new(),
            packets: Vec::new(),
        }
    }

    fn write(&mut self, block: &moosicbox_audio_pipeline::AudioBlock) -> std::io::Result<()> {
        self.timeline.enter(block);
        self.pcm.clear();
        interleave(
            block,
            0,
            block.frames(),
            self.order.as_deref(),
            &mut self.pcm,
        );
        let (timeline, packets) = (&mut self.timeline, &mut self.packets);
        self.stream.write(&self.pcm, |packet| {
            let duration = moosicbox_ogg_opus::packet_duration(&packet)?;
            packets.push(timeline.stamp(packet, duration));
            Ok(())
        })
    }

    fn finish(&mut self) -> std::io::Result<()> {
        if self.stream.is_finished() || self.stream.audible_samples() == 0 {
            return Ok(());
        }
        let (timeline, packets) = (&mut self.timeline, &mut self.packets);
        self.stream.finish(|packet| {
            let duration = moosicbox_ogg_opus::packet_duration(&packet)?;
            packets.push(timeline.stamp(packet, duration));
            Ok(())
        })?;
        timeline.end(packets, self.stream.audible_samples());
        Ok(())
    }

    fn drain(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        for packet in self.packets.drain(..) {
            out.emit(Data::Packet(packet))?;
        }
        Ok(())
    }
}

impl OpusPacketEncoder {
    /// An encoder with `settings`.
    #[must_use]
    pub const fn new(settings: OpusSettings) -> Self {
        Self {
            settings,
            spec: None,
            encoder: None,
            splices: BTreeSet::new(),
        }
    }

    /// The same encoder, whose packets can be joined with those of another one that encodes
    /// the same sound, just before the packets numbered `splices` (from 0). See
    /// [`OpusPacketStream::with_splices`].
    #[must_use]
    pub fn with_splices(mut self, splices: impl IntoIterator<Item = u64>) -> Self {
        self.splices = splices.into_iter().collect();
        self
    }

    /// Starts an encoder for `spec`, or says what input it would need.
    fn open(&mut self, spec: &StreamSpec) -> Result<Option<Negotiated>> {
        let opus = |e: std::io::Error| encode_error(format!("Opus: {e}"));
        let splices = self.splices.clone();
        let running = match plan_streams(spec, &self.settings)? {
            StreamPlan::Requires(constraint) => {
                return Ok(Some(Negotiated::Requires(constraint)));
            }
            StreamPlan::Single(config) => {
                let stream = OpusPacketStream::new(config).map_err(opus)?;
                Running::new(stream.with_splices(splices), None)
            }
            StreamPlan::Multi { config, order } => Running::new(
                OpusPacketStream::new_multistream(config)
                    .map_err(opus)?
                    .with_splices(splices),
                Some(order),
            ),
        };
        self.encoder = Some(running);
        self.spec = Some(*spec);
        Ok(None)
    }

    fn running(&mut self) -> Result<&mut Running> {
        self.encoder
            .as_mut()
            .ok_or_else(|| encode_error("the Opus encoder was not configured"))
    }
}

impl Processor for OpusPacketEncoder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("opus_packet_encoder", PortKind::Pcm, PortKind::Packets)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        // The same signal announced again (its source changed, say) stays one stream.
        let same = self
            .spec
            .is_some_and(|current| current.same_signal_shape(&spec));
        if !same && let Some(requires) = self.open(&spec)? {
            return Ok(requires);
        }
        let head = self
            .running()?
            .stream
            .head()
            .encode()
            .map_err(|e| encode_error(format!("Opus: {e}")))?;
        let format = PacketFormat {
            codec: Codec::Opus,
            spec: StreamSpec {
                sample_rate: CLOCK.get(),
                ..spec
            },
            // A tenth of a millisecond is 4.8 frames.
            frames_per_packet: Some(self.settings.frame_tenths_ms * 48 / 10),
        };
        Ok(Negotiated::Output(
            FormatInfo::new(Format::Packets(format))
                .with_private(CodecPrivate::new(AudioCodecConfig::OpusHead(head))),
        ))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            return Err(encode_error("an encoder takes decoded audio"));
        };
        let running = self.running()?;
        running
            .write(&block)
            .map_err(|e| encode_error(format!("Opus: {e}")))?;
        running.drain(out)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        match event {
            StreamEvent::EndOfStream => {
                if let Some(running) = &mut self.encoder {
                    running
                        .finish()
                        .map_err(|e| encode_error(format!("Opus: {e}")))?;
                    running.drain(out)?;
                }
            }
            StreamEvent::Discontinuity { .. } => {
                if let Some(spec) = self.spec {
                    self.open(&spec)?;
                }
            }
            _ => {}
        }
        out.emit_event(event.clone())
    }
}
