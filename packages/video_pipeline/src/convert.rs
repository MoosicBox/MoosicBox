//! Frame converters and the registry negotiation picks them from.
//!
//! When a node answers a format with [`Negotiated::Requires`](crate::Negotiated::Requires),
//! the runtime asks the chain's [`ConverterRegistry`] for converters that turn the frames
//! into ones the node takes, and runs them in front of it as one auto-inserted node.

use std::collections::{BTreeSet, VecDeque};

use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat};
use switchy_thread::sync::Arc;

use crate::{
    error::{ErrorKind, PipelineError, Result},
    frame::{FramePool, VideoFrame},
};

/// Turns frames of one shape into frames of another, one for one.
pub trait FrameConverter: Send + 'static {
    /// Converts `frame`. The result's times, field structure, and epoch are taken from
    /// `frame` by the pipeline, so only the samples matter here.
    ///
    /// # Errors
    ///
    /// * If the frame cannot be converted
    fn convert(&mut self, frame: &VideoFrame, pool: &FramePool) -> Result<VideoFrame>;
}

/// Makes converters of one kind (a pixel-format conversion, a scaler).
pub trait ConverterFactory: Send + Sync + 'static {
    /// The converter's name, as descriptions show it.
    fn name(&self) -> &str;

    /// Whether it converts frames of `from` to frames of `to`.
    fn supports(&self, from: &FrameSpec, to: &FrameSpec) -> bool;

    /// A converter of frames of `from` to frames of `to`, which it
    /// [supports](ConverterFactory::supports).
    ///
    /// # Errors
    ///
    /// * If the converter cannot be set up
    fn open(&self, from: &FrameSpec, to: &FrameSpec) -> Result<Box<dyn FrameConverter>>;
}

/// The converters negotiation may insert. The first registered one that supports a step is
/// used.
#[derive(Clone, Default)]
pub struct ConverterRegistry {
    factories: Vec<Arc<dyn ConverterFactory>>,
}

impl std::fmt::Debug for ConverterRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.factories.iter().map(|factory| factory.name()))
            .finish()
    }
}

/// One conversion of a plan.
#[derive(Clone)]
pub struct ConversionStep {
    factory: Arc<dyn ConverterFactory>,
    /// What it takes.
    pub from: FrameSpec,
    /// What it produces.
    pub to: FrameSpec,
}

impl std::fmt::Debug for ConversionStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConversionStep")
            .field("converter", &self.name())
            .field("from", &self.from)
            .field("to", &self.to)
            .finish_non_exhaustive()
    }
}

impl ConversionStep {
    /// The converter's name.
    #[must_use]
    pub fn name(&self) -> &str {
        self.factory.name()
    }

    /// Sets the converter up.
    ///
    /// # Errors
    ///
    /// * If its factory fails
    pub fn open(&self) -> Result<Box<dyn FrameConverter>> {
        self.factory.open(&self.from, &self.to)
    }
}

impl ConverterRegistry {
    /// An empty registry: negotiation can insert nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a converter after those registered before.
    pub fn register(&mut self, factory: impl ConverterFactory) {
        self.factories.push(Arc::new(factory));
    }

    /// The same registry with `factory` added.
    #[must_use]
    pub fn with(mut self, factory: impl ConverterFactory) -> Self {
        self.register(factory);
        self
    }

    /// The fewest conversions from `from` to `to` (none when they are equal). Converters
    /// that do only part of the work are combined, never through a format with less depth
    /// or chroma than both ends have; a frame that shrinks is scaled as early as possible.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Negotiation`] if the registered converters cannot get there
    pub fn plan(&self, from: &FrameSpec, to: &FrameSpec) -> Result<Vec<ConversionStep>> {
        // Breadth first over the shapes between the two ends.
        let shapes = Self::shapes(from, to);
        let mut reached = BTreeSet::from([0]);
        let mut paths = VecDeque::from([(0, vec![])]);
        while let Some((at, path)) = paths.pop_front() {
            let shape = shapes[at];
            if shape == *to {
                return Ok(path);
            }
            for (index, next) in shapes.iter().enumerate() {
                if reached.contains(&index) {
                    continue;
                }
                let Some(factory) = self.factories.iter().find(|f| f.supports(&shape, next)) else {
                    continue;
                };
                reached.insert(index);
                let mut path: Vec<ConversionStep> = path.clone();
                path.push(ConversionStep {
                    factory: Arc::clone(factory),
                    from: shape,
                    to: *next,
                });
                paths.push_back((index, path));
            }
        }
        Err(PipelineError::new(
            ErrorKind::Negotiation,
            format!(
                "no converters from {} to {} among {self:?}",
                describe(from),
                describe(to)
            ),
        ))
    }

    /// `from`, then every shape worth going through, in order of preference.
    fn shapes(from: &FrameSpec, to: &FrameSpec) -> Vec<FrameSpec> {
        let depth = from.format.bit_depth().min(to.format.bit_depth());
        let (from_chroma, to_chroma) = (from.format.chroma_shift(), to.format.chroma_shift());
        let chroma = (
            from_chroma.0.max(to_chroma.0),
            from_chroma.1.max(to_chroma.1),
        );
        let keeps_enough = |format: &PixelFormat| {
            let (x, y) = format.chroma_shift();
            format.bit_depth() >= depth && x <= chroma.0 && y <= chroma.1
        };
        let area = |spec: &FrameSpec| u64::from(spec.width.get()) * u64::from(spec.height.get());
        let sizes = if area(to) < area(from) {
            [to, from]
        } else {
            [from, to]
        };
        let mut shapes = vec![*from, *to];
        for size in sizes {
            for format in PixelFormat::ALL.into_iter().filter(keeps_enough) {
                let shape = FrameSpec { format, ..*size };
                if !shapes.contains(&shape) {
                    shapes.push(shape);
                }
            }
        }
        shapes
    }
}

/// `spec` in short, for messages.
pub(crate) fn describe(spec: &FrameSpec) -> String {
    format!("{:?} {}x{}", spec.format, spec.width, spec.height)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    /// Supports what its function says; opens nothing.
    struct Fake(&'static str, fn(&FrameSpec, &FrameSpec) -> bool);

    impl ConverterFactory for Fake {
        fn name(&self) -> &str {
            self.0
        }

        fn supports(&self, from: &FrameSpec, to: &FrameSpec) -> bool {
            (self.1)(from, to)
        }

        fn open(&self, _: &FrameSpec, _: &FrameSpec) -> Result<Box<dyn FrameConverter>> {
            Err(PipelineError::new(ErrorKind::Filter, "a fake"))
        }
    }

    fn same_size(from: &FrameSpec, to: &FrameSpec) -> bool {
        (from.width, from.height) == (to.width, to.height)
    }

    fn converters() -> ConverterRegistry {
        ConverterRegistry::new()
            .with(Fake("format", same_size))
            // Like most scalers: planar formats only.
            .with(Fake("scale", |from, to| {
                from.format == to.format && !from.format.is_semi_planar()
            }))
    }

    fn spec(format: PixelFormat, width: u32, height: u32) -> FrameSpec {
        FrameSpec::new(format, width, height).unwrap()
    }

    fn plan(from: FrameSpec, to: FrameSpec) -> Vec<(String, FrameSpec)> {
        let steps = converters().plan(&from, &to).unwrap();
        let mut at = from;
        for step in &steps {
            assert_eq!(step.from, at, "steps follow one another");
            at = step.to;
        }
        assert_eq!(at, to);
        steps
            .iter()
            .map(|step| (step.name().to_string(), step.to))
            .collect()
    }

    #[test]
    fn plans_are_as_short_as_possible() {
        let large = spec(PixelFormat::Yuv420p, 1920, 1080);
        assert_eq!(plan(large, large).len(), 0);
        let names = |to| {
            plan(large, to)
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(spec(PixelFormat::Nv12, 1920, 1080)), ["format"]);
        assert_eq!(names(spec(PixelFormat::Yuv420p, 1280, 720)), ["scale"]);
        // Shrink first, then convert the smaller frame.
        assert_eq!(
            names(spec(PixelFormat::Nv12, 1280, 720)),
            ["scale", "format"]
        );
    }

    #[test]
    fn frames_growing_are_converted_before_scaling() {
        let from = spec(PixelFormat::Yuv444p, 640, 360);
        let to = spec(PixelFormat::Yuv420p, 1280, 720);
        let names: Vec<_> = plan(from, to).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["format", "scale"]);
    }

    #[test]
    fn detours_never_lose_quality() {
        let from = spec(PixelFormat::P010, 1920, 1080);
        let to = spec(PixelFormat::P010, 1280, 720);
        let steps = plan(from, to);
        assert_eq!(steps.len(), 3, "{steps:?}");
        assert!(steps.iter().all(|(_, spec)| spec.format.bit_depth() == 10));
    }

    #[test]
    fn an_impossible_conversion_says_so() {
        let error = ConverterRegistry::new()
            .plan(
                &spec(PixelFormat::Yuv420p, 16, 16),
                &spec(PixelFormat::Nv12, 16, 16),
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Negotiation);
        assert!(error.message.contains("Yuv420p 16x16"), "{error}");
    }
}
