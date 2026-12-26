//! Block transforms: PCM converters usable both as ordinary processors and as the
//! converters the runtime inserts automatically during format negotiation.

use moosicbox_audio_pipeline_models::{Format, NodeDescriptor, StreamSpec};

use crate::{
    buffer::{AudioBlock, BlockPool},
    error::Result,
    item::{Data, FormatInfo, StreamEvent},
    node::{Negotiated, Processor, pcm_spec},
    segment::Emitter,
};

/// A PCM-to-PCM conversion that produces blocks into a caller-owned buffer, so it can run
/// without an [`Emitter`] (inside the runtime's automatic converters) as well as as a
/// processor (via [`TransformNode`]).
pub trait BlockTransform: Send + 'static {
    /// What the transform is.
    fn descriptor(&self) -> NodeDescriptor;

    /// Configures for `input` and returns the output spec.
    ///
    /// # Errors
    ///
    /// * If the transform cannot take `input`
    fn configure(&mut self, input: &StreamSpec) -> Result<StreamSpec>;

    /// Converts `block`, appending zero or more output blocks to `out`.
    ///
    /// # Errors
    ///
    /// * If the conversion fails
    fn transform(
        &mut self,
        block: AudioBlock,
        pool: &BlockPool,
        out: &mut Vec<AudioBlock>,
    ) -> Result<()>;

    /// Emits anything held internally (end of stream).
    ///
    /// # Errors
    ///
    /// * If the conversion fails
    fn flush(&mut self, pool: &BlockPool, out: &mut Vec<AudioBlock>) -> Result<()> {
        let _ = (pool, out);
        Ok(())
    }

    /// Discards internal state (discontinuity).
    fn reset(&mut self) {}

    /// Frames held internally.
    fn latency_frames(&self) -> u64 {
        0
    }
}

/// Runs a [`BlockTransform`] as a [`Processor`].
pub struct TransformNode<T: BlockTransform> {
    transform: T,
    scratch: Vec<AudioBlock>,
}

impl<T: BlockTransform> TransformNode<T> {
    /// A processor running `transform`.
    #[must_use]
    pub const fn new(transform: T) -> Self {
        Self {
            transform,
            scratch: Vec::new(),
        }
    }

    /// The transform.
    #[must_use]
    pub const fn inner(&self) -> &T {
        &self.transform
    }

    fn drain(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        for block in self.scratch.drain(..) {
            out.emit(Data::Pcm(block))?;
        }
        Ok(())
    }
}

impl<T: BlockTransform> Processor for TransformNode<T> {
    fn descriptor(&self) -> NodeDescriptor {
        self.transform.descriptor()
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = self.transform.configure(&pcm_spec(input)?)?;
        Ok(Negotiated::Output(FormatInfo::new(Format::Pcm(spec))))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            return out.emit(data);
        };
        self.transform
            .transform(block, out.pool(), &mut self.scratch)?;
        self.drain(out)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        match event {
            StreamEvent::EndOfStream | StreamEvent::Retract { .. } => {
                self.transform.flush(out.pool(), &mut self.scratch)?;
                self.drain(out)?;
            }
            StreamEvent::Discontinuity { .. } => {
                self.scratch.clear();
                self.transform.reset();
            }
            StreamEvent::Format(_) | StreamEvent::Track(_) => {}
        }
        out.emit_event(event.clone())
    }

    fn latency_frames(&self) -> u64 {
        self.transform.latency_frames()
    }
}
