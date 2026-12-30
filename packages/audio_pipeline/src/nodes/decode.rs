//! Packet decoding behind a trait: what a codec crate implements, how a host picks one, and
//! the node that runs it.
//!
//! A codec crate implements [`AudioPacketDecoder`] (packets in, planar samples out) and an
//! [`AudioDecoderFactory`] that opens it. A host registers the factories it wants in an
//! [`AudioDecoderRegistry`], in order of preference, and puts a [`DecodeNode`] in its chain.
//! The node does what every decoder needs and no codec should repeat: format changes, encoder
//! delay and padding, frame-accurate seeks, and corrupt packets.

use std::{fmt, num::NonZeroU32, sync::Arc};

use moosicbox_audio_pipeline_models::{
    Format, MediaPos, NodeDescriptor, PacketFormat, PortKind, StreamSpec,
};

use crate::{
    buffer::AudioBlock,
    error::{ErrorKind, ErrorPolicy, PipelineError, Result},
    item::{CodecPrivate, Data, EncodedPacket, FormatInfo, StreamEvent},
    node::{Negotiated, Processor},
    segment::{Emitter, processor_descriptor},
};

/// What a decoder made of one packet: planar samples and their format.
///
/// The node reuses one across packets, so steady-state decoding allocates nothing.
#[derive(Debug, Default)]
pub struct DecodedAudio {
    spec: Option<StreamSpec>,
    planes: Vec<Vec<f32>>,
}

impl DecodedAudio {
    /// Nothing decoded.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            spec: None,
            planes: Vec::new(),
        }
    }

    /// Drops the samples and the format, keeping the memory.
    pub fn clear(&mut self) {
        self.spec = None;
        for plane in &mut self.planes {
            plane.clear();
        }
    }

    /// Appends `frames` silent frames of `spec` and returns the new part of every plane, in
    /// channel order, for the decoder to fill.
    ///
    /// # Errors
    ///
    /// * If the packet already holds audio of another rate or layout
    pub fn extend(
        &mut self,
        spec: StreamSpec,
        frames: usize,
    ) -> Result<impl ExactSizeIterator<Item = &mut [f32]>> {
        if self
            .spec
            .is_some_and(|current| !current.same_signal_shape(&spec))
        {
            return Err(PipelineError::new(
                ErrorKind::Decode,
                "the format changes inside a packet",
            ));
        }
        let start = self.frames();
        self.spec = Some(spec);
        let channels = usize::from(spec.channels.count());
        self.planes.resize_with(channels, Vec::new);
        for plane in &mut self.planes {
            plane.resize(start + frames, 0.0);
        }
        Ok(self.planes.iter_mut().map(move |plane| &mut plane[start..]))
    }

    /// The samples' format, once there are any.
    #[must_use]
    pub const fn spec(&self) -> Option<StreamSpec> {
        self.spec
    }

    /// Frames per channel.
    #[must_use]
    pub fn frames(&self) -> usize {
        if self.spec.is_none() {
            return 0;
        }
        self.planes.first().map_or(0, Vec::len)
    }

    /// Every channel's samples, in channel order.
    #[must_use]
    pub fn planes(&self) -> &[Vec<f32>] {
        &self.planes
    }
}

/// A codec decoding packets into planar `f32` samples, nominally in `[-1, 1]`.
pub trait AudioPacketDecoder: Send + 'static {
    /// The decoder's name (`"ac3"`).
    fn name(&self) -> &'static str;

    /// The format decoded audio will have for a stream announced as `input`. The default is
    /// `input` itself; a decoder that down-mixes says so here.
    fn output_spec(&self, input: StreamSpec) -> StreamSpec {
        input
    }

    /// Decodes `packet`, appending to `output` (empty when called). A decoder may produce
    /// nothing (it is still collecting) or several codec frames.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Decode`] if the packet is corrupt; the next one may decode
    /// * Any other kind if no packet of this stream can be decoded
    fn decode(&mut self, packet: &[u8], output: &mut DecodedAudio) -> Result<()>;

    /// Forgets everything carried between packets (a seek).
    fn reset(&mut self);
}

/// Opens decoders for the packet formats it supports.
pub trait AudioDecoderFactory: Send + Sync + 'static {
    /// The backend's name, for descriptions and error messages.
    fn name(&self) -> &'static str;

    /// Whether [`Self::open`] can decode `format`.
    fn supports(&self, format: &PacketFormat) -> bool;

    /// Opens a decoder for a stream of `format`, with the demuxer's codec-private data.
    ///
    /// # Errors
    ///
    /// * If the stream cannot be decoded
    fn open(
        &self,
        format: &PacketFormat,
        private: Option<&CodecPrivate>,
    ) -> Result<Box<dyn AudioPacketDecoder>>;
}

/// Decoder factories in order of preference. Clones share the factories.
#[derive(Clone, Default)]
pub struct AudioDecoderRegistry {
    factories: Vec<Arc<dyn AudioDecoderFactory>>,
}

impl fmt::Debug for AudioDecoderRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.factories.iter().map(|factory| factory.name()))
            .finish()
    }
}

impl AudioDecoderRegistry {
    /// A registry without decoders.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            factories: Vec::new(),
        }
    }

    /// Adds `factory` after those already registered.
    #[must_use]
    pub fn with(mut self, factory: impl AudioDecoderFactory) -> Self {
        self.register(factory);
        self
    }

    /// Adds `factory` after those already registered.
    pub fn register(&mut self, factory: impl AudioDecoderFactory) {
        self.factories.push(Arc::new(factory));
    }

    /// Whether any factory supports `format`.
    #[must_use]
    pub fn supports(&self, format: &PacketFormat) -> bool {
        self.factories
            .iter()
            .any(|factory| factory.supports(format))
    }

    /// Opens the first decoder that takes the stream.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Unsupported`] if no registered factory opens it, saying why each one
    ///   that supports the format refused
    pub fn open(
        &self,
        format: &PacketFormat,
        private: Option<&CodecPrivate>,
    ) -> Result<Box<dyn AudioPacketDecoder>> {
        let mut refusals = vec![];
        for factory in &self.factories {
            if !factory.supports(format) {
                continue;
            }
            match factory.open(format, private) {
                Ok(decoder) => return Ok(decoder),
                Err(error) => refusals.push(format!("{}: {error}", factory.name())),
            }
        }
        Err(PipelineError::new(
            ErrorKind::Unsupported,
            if refusals.is_empty() {
                format!("no decoder for {:?}", format.codec)
            } else {
                format!(
                    "no decoder for {:?} ({})",
                    format.codec,
                    refusals.join("; ")
                )
            },
        ))
    }
}

/// Decodes packets with the first decoder of its registry that takes them.
///
/// * What a packet's encoder delay and padding cover is dropped.
/// * After a seek, every frame before the position the discontinuity announces is dropped.
/// * A corrupt packet is skipped and counted per the [`ErrorPolicy`], and silence of its
///   length takes its place, so what follows stays in time (next to video, too).
pub struct DecodeNode {
    registry: AudioDecoderRegistry,
    policy: ErrorPolicy,
    decoder: Option<Box<dyn AudioPacketDecoder>>,
    decoded: DecodedAudio,
    spec: Option<StreamSpec>,
    /// Frames before this position are dropped (after a seek).
    skip_until: Option<MediaPos>,
    consecutive_errors: u32,
}

impl DecodeNode {
    /// A node decoding with the decoders of `registry`.
    #[must_use]
    pub fn new(registry: AudioDecoderRegistry) -> Self {
        Self {
            registry,
            policy: ErrorPolicy::default(),
            decoder: None,
            decoded: DecodedAudio::new(),
            spec: None,
            skip_until: None,
            consecutive_errors: 0,
        }
    }

    /// What to do with packets that fail to decode.
    #[must_use]
    pub const fn with_error_policy(mut self, policy: ErrorPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Accepts or refuses a failed packet, leaving silence of its length to emit.
    fn recover(
        &mut self,
        error: PipelineError,
        packet: &EncodedPacket,
        out: &Emitter<'_>,
    ) -> Result<()> {
        if error.kind != ErrorKind::Decode {
            return Err(error);
        }
        self.consecutive_errors += 1;
        match self.policy {
            ErrorPolicy::SkipPacket { max_consecutive }
                if self.consecutive_errors <= max_consecutive =>
            {
                out.stats().record_recovered_error(&error.message);
                self.decoded.clear();
                if let Some(spec) = self.spec {
                    let frames = MediaPos::new(u64::from(packet.duration), packet.pts.rate())
                        .rescale(rate_of(&spec)?)
                        .frames();
                    // `duration` is a `u32`, but a corrupt container may claim any: a
                    // second is more than any codec's packet.
                    let frames = frames.min(u64::from(spec.sample_rate));
                    let frames = usize::try_from(frames).unwrap_or(0);
                    drop(self.decoded.extend(spec, frames)?);
                }
                Ok(())
            }
            _ => Err(error),
        }
    }

    /// Drops what comes before a seek's target; `None` when nothing is left.
    fn after_seek(&mut self, mut block: AudioBlock) -> Option<AudioBlock> {
        let Some(target) = self.skip_until else {
            return Some(block);
        };
        let target = target.rescale(block.pts().rate()).frames();
        let early = target.saturating_sub(block.pts().frames());
        if early >= block.frames() as u64 {
            return None;
        }
        block.trim_start(usize::try_from(early).unwrap_or(usize::MAX));
        self.skip_until = None;
        Some(block)
    }
}

fn rate_of(spec: &StreamSpec) -> Result<NonZeroU32> {
    NonZeroU32::new(spec.sample_rate)
        .ok_or_else(|| PipelineError::new(ErrorKind::Unsupported, "sample rate 0"))
}

impl Processor for DecodeNode {
    fn descriptor(&self) -> NodeDescriptor {
        let descriptor = processor_descriptor("audio_decoder", PortKind::Packets, PortKind::Pcm);
        match &self.decoder {
            Some(decoder) => descriptor.with_config("codec", &decoder.name()),
            None => descriptor,
        }
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let Format::Packets(format) = &input.format else {
            return Err(PipelineError::new(
                ErrorKind::Negotiation,
                format!("a decoder takes packets, got {:?}", input.format),
            ));
        };
        let decoder = self.registry.open(format, input.private.as_ref())?;
        let spec = decoder.output_spec(format.spec);
        rate_of(&spec)?;
        self.decoder = Some(decoder);
        self.spec = Some(spec);
        Ok(Negotiated::Output(FormatInfo::new(Format::Pcm(spec))))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Packet(packet) = data else {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                "a decoder received non-packet data",
            ));
        };
        let decoder = self
            .decoder
            .as_mut()
            .ok_or_else(|| PipelineError::new(ErrorKind::Internal, "not negotiated"))?;
        self.decoded.clear();
        match decoder.decode(&packet.data, &mut self.decoded) {
            Ok(()) => self.consecutive_errors = 0,
            Err(error) => self.recover(error, &packet, out)?,
        }
        let Some(spec) = self.decoded.spec() else {
            return Ok(());
        };
        if self.spec != Some(spec) {
            self.spec = Some(spec);
            out.emit_event(StreamEvent::Format(FormatInfo::new(Format::Pcm(spec))))?;
        }
        let rate = rate_of(&spec)?;
        let frames = self.decoded.frames();
        if frames == 0 {
            return Ok(());
        }
        let mut block = out.pool().block(spec, frames, packet.pts.rescale(rate));
        block.set_epoch(packet.epoch);
        block.set_track(packet.track);
        for (plane, samples) in block.planes_mut().zip(self.decoded.planes()) {
            plane.copy_from_slice(samples);
        }
        // Trims count frames of the packet's clock.
        let trim = |frames: u32| {
            let frames = MediaPos::new(u64::from(frames), packet.pts.rate()).rescale(rate);
            usize::try_from(frames.frames()).unwrap_or(usize::MAX)
        };
        block.truncate(frames.saturating_sub(trim(packet.trim_end)));
        block.trim_start(trim(packet.trim_start));
        if packet.pts.frames() == 0 {
            // What the start of a stream trims (an encoder's delay) is before zero.
            block.set_pts(MediaPos::zero(rate));
        }
        if block.is_empty() {
            return Ok(());
        }
        if let Some(block) = self.after_seek(block) {
            out.emit(Data::Pcm(block))?;
        }
        Ok(())
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if let StreamEvent::Discontinuity { at, .. } = event {
            if let Some(decoder) = &mut self.decoder {
                decoder.reset();
            }
            self.skip_until = *at;
            self.consecutive_errors = 0;
        }
        out.emit_event(event.clone())
    }
}
