//! A decoder backend as a node.

use moosicbox_video_pipeline_models::VideoStreamSpec;
use switchy_thread::sync::Arc;

use crate::{
    codec::VideoDecoder,
    error::{ErrorKind, ErrorPolicy, PipelineError, Result},
    item::{Data, Format, FrameStreamSpec, PortKind, StreamEvent},
    node::{Negotiated, NodeDescriptor, Processor, packet_stream},
    registry::{BackendPreference, CodecRegistry},
    segment::Emitter,
};

/// Decodes packets into frames with a backend picked from a [`CodecRegistry`] when the
/// stream's format is known.
///
/// The decoder's frame spec may change as it decodes; the node announces each change. A
/// seek resets the decoder.
pub struct DecodeNode {
    registry: Arc<CodecRegistry>,
    preference: BackendPreference,
    policy: ErrorPolicy,
    decoder: Option<Box<dyn VideoDecoder>>,
    /// Failures since the last packet that decoded.
    failures: u32,
}

impl std::fmt::Debug for DecodeNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodeNode")
            .field("registry", &self.registry)
            .field("preference", &self.preference)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

const fn output_of(stream: &VideoStreamSpec) -> FrameStreamSpec {
    FrameStreamSpec {
        frame: stream.frame,
        frame_rate: stream.frame_rate,
        time_base: stream.time_base,
    }
}

impl DecodeNode {
    /// Decodes with the first backend of `registry`, in the order of `preference`, that can
    /// take the stream, skipping packets that fail to decode.
    #[must_use]
    pub fn new(registry: Arc<CodecRegistry>, preference: BackendPreference) -> Self {
        Self {
            registry,
            preference,
            policy: ErrorPolicy::default(),
            decoder: None,
            failures: 0,
        }
    }

    /// What to do when a packet fails to decode.
    #[must_use]
    pub const fn with_error_policy(mut self, policy: ErrorPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Emits every frame the decoder has ready. A decoding failure is for the policy.
    fn receive(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        while let Some(decoder) = &mut self.decoder {
            let frame = match decoder.receive(out.pool()) {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(error) => {
                    self.failed(error, out)?;
                    continue;
                }
            };
            let output = FrameStreamSpec {
                // What the frame is, not what the decoder says by now: it may be ahead.
                frame: *frame.spec(),
                ..output_of(decoder.spec())
            };
            // Does nothing unless it has changed.
            out.emit_event(StreamEvent::Format(Format::Frames(output)))?;
            out.emit(frame)?;
        }
        Ok(())
    }

    /// Counts a decoding failure, or passes it on if the policy has had enough.
    fn failed(&mut self, error: PipelineError, out: &Emitter<'_>) -> Result<()> {
        self.failures += 1;
        match self.policy {
            ErrorPolicy::SkipPacket { max_consecutive }
                if error.kind == ErrorKind::Decode && self.failures <= max_consecutive =>
            {
                out.record_recovered_error(error.to_string());
                Ok(())
            }
            _ => Err(error),
        }
    }
}

impl Processor for DecodeNode {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::processor("decode", PortKind::Packets, PortKind::Frames)
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        let stream = packet_stream(input)?;
        // The old decoder has been drained; let go of its device before opening another.
        self.decoder = None;
        self.failures = 0;
        let selected = self.registry.open_decoder(stream, &self.preference)?;
        let output = output_of(selected.codec.spec());
        self.decoder = Some(selected.codec);
        Ok(Negotiated::Output(Format::Frames(output)))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let (Data::Packet(packet), Some(decoder)) = (data, &mut self.decoder) else {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                "a decoder takes packets of a negotiated stream",
            ));
        };
        let failures = self.failures;
        if let Err(error) = decoder.send(packet) {
            self.failed(error, out)?;
        }
        self.receive(out)?;
        if self.failures == failures {
            self.failures = 0;
        }
        Ok(())
    }

    fn drain(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        if let Some(decoder) = &mut self.decoder {
            if let Err(error) = decoder.flush() {
                self.failed(error, out)?;
            }
            self.receive(out)?;
        }
        Ok(())
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if matches!(event, StreamEvent::Discontinuity { .. }) {
            self.failures = 0;
            if let Some(decoder) = &mut self.decoder {
                decoder.reset();
            }
        }
        out.emit_event(event.clone())
    }
}
