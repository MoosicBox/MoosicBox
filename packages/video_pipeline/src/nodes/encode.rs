//! An encoder backend as a node.

use moosicbox_video_pipeline_models::{
    EncoderSettings, Rational, Rounding, Timestamp, VideoStreamSpec,
};
use switchy_thread::sync::Arc;

use crate::{
    codec::{EncoderFactory, VideoEncoder},
    error::{ErrorKind, PipelineError, Result},
    frame::VideoFrame,
    item::{Data, Format, PortKind, StreamEvent},
    node::{FrameConstraint, Negotiated, NodeDescriptor, Processor, frame_stream},
    registry::{BackendPreference, CodecRegistry},
    segment::Emitter,
};

type ForceKey = Box<dyn FnMut(&VideoFrame) -> bool + Send>;

struct Open {
    factory: Arc<dyn EncoderFactory>,
    encoder: Box<dyn VideoEncoder>,
    settings: EncoderSettings,
    /// Whether it was given anything (a fresh one need not be replaced after a seek).
    used: bool,
}

/// Encodes frames into packets with a backend picked from a [`CodecRegistry`] when the
/// frames' format is known.
///
/// The settings say what to encode to; frames of another size or pixel format are converted
/// on the way in, if the chain has [converters](crate::Chain::with_converters). Their colour
/// and aspect ratio are signalled as they come. The packets' format carries the codec
/// configuration for the container. After a seek the node starts a new encoder.
pub struct EncodeNode {
    registry: Arc<CodecRegistry>,
    settings: EncoderSettings,
    preference: BackendPreference,
    force_key: Option<ForceKey>,
    open: Option<Open>,
}

impl std::fmt::Debug for EncodeNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncodeNode")
            .field("registry", &self.registry)
            .field("settings", &self.settings)
            .field("preference", &self.preference)
            .finish_non_exhaustive()
    }
}

/// Picks the first frame of every segment of `segment` seconds, for
/// [`EncodeNode::with_forced_keyframes`]: segment `i` starts at `i · segment`, wherever the
/// encoding started (V5).
pub fn segment_starts(segment: Rational) -> impl FnMut(&VideoFrame) -> bool + Send + 'static {
    let mut current = None;
    move |frame| {
        // Counting in units of a segment gives its number.
        let index = frame
            .pts()
            .rescale_with(segment, Rounding::Down)
            .map(Timestamp::ticks);
        let starts = index != current;
        current = index;
        starts
    }
}

impl EncodeNode {
    /// Encodes with `settings` and the first backend of `registry`, in the order of
    /// `preference`, that can take them.
    #[must_use]
    pub fn new(
        registry: Arc<CodecRegistry>,
        settings: EncoderSettings,
        preference: BackendPreference,
    ) -> Self {
        Self {
            registry,
            settings,
            preference,
            force_key: None,
            open: None,
        }
    }

    /// Makes a keyframe of every frame `force` picks (see [`segment_starts`]), besides those
    /// the settings ask for. It sees each frame once, in order.
    #[must_use]
    pub fn with_forced_keyframes(
        mut self,
        force: impl FnMut(&VideoFrame) -> bool + Send + 'static,
    ) -> Self {
        self.force_key = Some(Box::new(force));
        self
    }

    fn receive(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        if let Some(open) = &mut self.open {
            while let Some(packet) = open.encoder.receive()? {
                out.emit(packet)?;
            }
        }
        Ok(())
    }
}

impl Open {
    fn output(&self) -> Format {
        Format::Packets(
            VideoStreamSpec::new(
                self.settings.codec,
                self.settings.frame,
                self.settings.time_base,
            )
            .with_frame_rate(self.settings.frame_rate)
            .with_config(self.encoder.config().clone()),
        )
    }
}

impl Processor for EncodeNode {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::processor("encode", PortKind::Frames, PortKind::Packets)
            .with_config("codec", &self.settings.codec)
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        let input = frame_stream(input)?.frame;
        // The second round: the converted frames are what the encoder was opened for.
        if let Some(open) = &self.open
            && !open.used
            && open.settings.frame == input
        {
            return Ok(Negotiated::Output(open.output()));
        }
        // The old encoder has been drained; let go of its device before opening another.
        self.open = None;
        // Colour and aspect as the frames will have them once they are the right size.
        let wanted = FrameConstraint::exactly(&self.settings.frame)
            .target(&input)
            .unwrap_or(self.settings.frame);
        let (selected, settings) = self.registry.open_encoder_any_layout(
            &EncoderSettings {
                frame: wanted,
                ..self.settings
            },
            &self.preference,
        )?;
        let open = self.open.insert(Open {
            factory: selected.factory,
            encoder: selected.codec,
            settings,
            used: false,
        });
        Ok(if settings.frame == input {
            Negotiated::Output(open.output())
        } else {
            Negotiated::Requires(FrameConstraint::exactly(&settings.frame))
        })
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let (Data::Frame(frame), Some(open)) = (data, &mut self.open) else {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                "an encoder takes frames of a negotiated format",
            ));
        };
        let force_key = self.force_key.as_mut().is_some_and(|force| force(&frame));
        open.used = true;
        open.encoder.send(frame, force_key)?;
        self.receive(out)
    }

    fn drain(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        if let Some(open) = &mut self.open
            && open.used
        {
            open.encoder.flush()?;
            self.receive(out)?;
        }
        Ok(())
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        out.emit_event(event.clone())?;
        if matches!(event, StreamEvent::Discontinuity { .. })
            && let Some(open) = &mut self.open
            && open.used
        {
            // The same backend: what follows must splice with what came before.
            open.encoder = open.factory.open(&open.settings)?;
            open.used = false;
            out.emit_event(StreamEvent::Format(open.output()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat};

    use super::*;
    use crate::frame::FramePool;

    #[test]
    fn segment_starts_do_not_depend_on_where_encoding_starts() {
        let pool = FramePool::default();
        let spec = FrameSpec::new(PixelFormat::Yuv420p, 16, 16).unwrap();
        // 30000/1001 frames per second: boundaries fall between frames.
        let base = Rational::new(1_001, 30_000).unwrap();
        let picked = |range: std::ops::Range<i64>| {
            let mut starts = segment_starts(Rational::new(2, 1).unwrap());
            range
                .filter(|ticks| starts(&pool.frame(spec, Timestamp::new(*ticks, base)).unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(picked(0..200), [0, 60, 120, 180]);
        assert_eq!(picked(120..200), [120, 180]);
    }
}
