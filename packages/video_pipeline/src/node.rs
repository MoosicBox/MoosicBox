//! The traits every pipeline node implements.
//!
//! Nodes are synchronous: a node never sees a thread, a channel, or a lock. The pipeline
//! calls a node with one item at a time and hands it an [`Emitter`] that pushes output
//! synchronously into the next node (or into the segment's outbound queue).

use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU32,
};

use moosicbox_audio_pipeline_models::{Epoch, NodeKind};
use moosicbox_video_pipeline_models::{
    FrameSpec, PixelFormat, Rational, Timestamp, VideoStreamSpec,
};
use switchy_thread::sync::Arc;

use crate::{
    error::{ErrorKind, PipelineError, Result},
    item::{Data, Format, FrameStreamSpec, Item, PortKind, StreamEvent},
    segment::Emitter,
};

/// What a node is, for wiring checks and snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeDescriptor {
    /// A short type name (`"decode"`, `"scale"`, ...).
    pub name: String,
    /// Its role.
    pub kind: NodeKind,
    /// What it takes (`None` for sources).
    pub input: Option<PortKind>,
    /// What it emits (`None` for sinks).
    pub output: Option<PortKind>,
    /// Inserted by format negotiation rather than by the caller.
    pub auto: bool,
    /// Human-readable configuration (`"backend" => "nvenc-av1"`, ...).
    pub config: BTreeMap<String, String>,
}

impl NodeDescriptor {
    const fn new(
        name: String,
        kind: NodeKind,
        input: Option<PortKind>,
        output: Option<PortKind>,
    ) -> Self {
        Self {
            name,
            kind,
            input,
            output,
            auto: false,
            config: BTreeMap::new(),
        }
    }

    /// A source emitting `output`.
    #[must_use]
    pub fn source(name: impl Into<String>, output: PortKind) -> Self {
        Self::new(name.into(), NodeKind::Source, None, Some(output))
    }

    /// A processor from `input` to `output`.
    #[must_use]
    pub fn processor(name: impl Into<String>, input: PortKind, output: PortKind) -> Self {
        Self::new(name.into(), NodeKind::Processor, Some(input), Some(output))
    }

    /// A sink taking `input`.
    #[must_use]
    pub fn sink(name: impl Into<String>, input: PortKind) -> Self {
        Self::new(name.into(), NodeKind::Sink, Some(input), None)
    }

    /// Adds a configuration entry.
    #[must_use]
    pub fn with_config(mut self, key: impl Into<String>, value: &(impl ToString + ?Sized)) -> Self {
        self.config.insert(key.into(), value.to_string());
        self
    }

    /// Marks the node as inserted by negotiation.
    #[must_use]
    pub const fn auto(mut self) -> Self {
        self.auto = true;
        self
    }
}

/// A node's answer to an input format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Negotiated {
    /// The node accepts the input and will produce this output format. Sinks return the
    /// input itself (see [`Negotiated::accept`]).
    Output(Format),
    /// The node cannot take these frames as they are, but would take frames satisfying this
    /// constraint (the pipeline inserts converters to provide them).
    Requires(FrameConstraint),
}

impl Negotiated {
    /// Accepts `input` unchanged (processors that keep the format, and sinks).
    #[must_use]
    pub fn accept(input: &Format) -> Self {
        Self::Output(input.clone())
    }
}

/// What a node needs of its input frames. `None` fields accept anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrameConstraint {
    /// Acceptable pixel formats.
    pub formats: Option<BTreeSet<PixelFormat>>,
    /// The exact width and height. Frames of another shape are stretched to it, and their
    /// sample aspect ratio adjusted so the picture is shown as before.
    pub size: Option<(NonZeroU32, NonZeroU32)>,
    /// The widest frame. Wider ones are shrunk, keeping their proportions (ignored when
    /// `size` is set).
    pub max_width: Option<NonZeroU32>,
    /// The tallest frame. Taller ones are shrunk, keeping their proportions (ignored when
    /// `size` is set).
    pub max_height: Option<NonZeroU32>,
}

impl FrameConstraint {
    /// Only frames in one of `formats`.
    #[must_use]
    pub fn formats(formats: impl IntoIterator<Item = PixelFormat>) -> Self {
        Self {
            formats: Some(formats.into_iter().collect()),
            ..Self::default()
        }
    }

    /// Only frames of `spec`'s pixel format and size.
    #[must_use]
    pub fn exactly(spec: &FrameSpec) -> Self {
        Self {
            size: Some((spec.width, spec.height)),
            ..Self::formats([spec.format])
        }
    }

    /// Whether frames of `spec` satisfy the constraint.
    #[must_use]
    pub fn allows(&self, spec: &FrameSpec) -> bool {
        self.formats
            .as_ref()
            .is_none_or(|formats| formats.contains(&spec.format))
            && self.size_for(spec) == (spec.width, spec.height)
    }

    /// The closest shape to `spec` that satisfies the constraint: `spec` itself if it does,
    /// else the allowed pixel format that loses least, at the required size. `None` when no
    /// pixel format is allowed.
    #[must_use]
    pub fn target(&self, spec: &FrameSpec) -> Option<FrameSpec> {
        let format = match &self.formats {
            Some(formats) => closest_format(spec.format, formats)?,
            None => spec.format,
        };
        let (width, height) = self.size_for(spec);
        let sample_aspect = if (width, height) == (spec.width, spec.height) {
            spec.sample_aspect
        } else {
            // One new pixel covers width/new_width by height/new_height old ones.
            let num = u128::from(spec.sample_aspect.num())
                * u128::from(spec.width.get())
                * u128::from(height.get());
            let den = u128::from(spec.sample_aspect.den())
                * u128::from(spec.height.get())
                * u128::from(width.get());
            ratio(num, den)
        };
        Some(FrameSpec {
            format,
            width,
            height,
            sample_aspect,
            color: spec.color,
        })
    }

    fn size_for(&self, spec: &FrameSpec) -> (NonZeroU32, NonZeroU32) {
        if let Some(size) = self.size {
            return size;
        }
        let max_width = self.max_width.map_or(spec.width, |max| max.min(spec.width));
        let max_height = self
            .max_height
            .map_or(spec.height, |max| max.min(spec.height));
        if (max_width, max_height) == (spec.width, spec.height) {
            return (spec.width, spec.height);
        }
        let (width, height) = (u64::from(spec.width.get()), u64::from(spec.height.get()));
        let (fit_width, fit_height) = (u64::from(max_width.get()), u64::from(max_height.get()));
        // Whichever side has to shrink more sets the scale.
        if fit_width * height <= fit_height * width {
            (even(fit_width), even(height * fit_width / width))
        } else {
            (even(width * fit_height / height), even(fit_height))
        }
    }
}

/// `size` rounded down to an even number (4:2:0 wants even sizes), at least 1.
fn even(size: u64) -> NonZeroU32 {
    u32::try_from(size & !1)
        .ok()
        .and_then(NonZeroU32::new)
        .unwrap_or(NonZeroU32::MIN)
}

/// `num/den` in lowest terms, rounded if those do not fit.
fn ratio(num: u128, den: u128) -> Rational {
    let (mut a, mut b) = (num, den);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let divisor = a.max(1);
    let (mut num, mut den) = (num / divisor, den / divisor);
    while num.max(den) > u128::from(u32::MAX) {
        num = (num / 2).max(1);
        den = (den / 2).max(1);
    }
    match (u32::try_from(num), u32::try_from(den)) {
        (Ok(num), Ok(den)) => Rational::new(num, den).unwrap_or(Rational::ONE),
        _ => Rational::ONE,
    }
}

/// The format in `allowed` that keeps the most of `from`: first no lost bit depth, then no
/// lost chroma, then the least waste, then the same plane layout.
fn closest_format(from: PixelFormat, allowed: &BTreeSet<PixelFormat>) -> Option<PixelFormat> {
    let chroma = |format: PixelFormat| {
        let (x, y) = format.chroma_shift();
        x + y
    };
    allowed.iter().copied().min_by_key(|to| {
        (
            from.bit_depth().saturating_sub(to.bit_depth()),
            // A larger shift means less chroma.
            chroma(*to).saturating_sub(chroma(from)),
            to.bit_depth().saturating_sub(from.bit_depth()),
            chroma(from).saturating_sub(chroma(*to)),
            to.is_semi_planar() != from.is_semi_planar(),
        )
    })
}

/// Whether a source has more to produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pull {
    /// Call `pull` again.
    More,
    /// The stream is finished.
    End,
}

/// What a source can do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceCaps {
    /// Whether [`Source::seek`] works.
    pub seekable: bool,
    /// The stream's duration, when known.
    pub duration: Option<Timestamp>,
}

/// A node with one input and one output.
pub trait Processor: Send + 'static {
    /// What the node is (its name, ports, and configuration).
    fn descriptor(&self) -> NodeDescriptor;

    /// Called with the input format before the first data and whenever it changes (after
    /// [`Processor::drain`]). Returns the output format, or what input the node would need
    /// instead; then it is called again with the converted format.
    ///
    /// # Errors
    ///
    /// * If the node can never process `input`
    fn negotiate(&mut self, input: &Format) -> Result<Negotiated>;

    /// Processes one unit of data, emitting any number of outputs.
    ///
    /// # Errors
    ///
    /// * If processing fails, or a downstream node fails while processing an emitted item
    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()>;

    /// Emits everything the node still holds (reordered or looked-ahead pictures). Called
    /// before the input format changes and before the end of the stream. The default holds
    /// nothing.
    ///
    /// # Errors
    ///
    /// * If producing the rest fails, or a downstream node fails
    fn drain(&mut self, out: &mut Emitter<'_>) -> Result<()> {
        let _ = out;
        Ok(())
    }

    /// Handles an in-band event other than [`StreamEvent::Format`] (which goes to
    /// [`Processor::negotiate`]). The default forwards it. Override to drop state on
    /// [`StreamEvent::Discontinuity`]; the event must still be forwarded.
    ///
    /// # Errors
    ///
    /// * If handling the event fails, or a downstream node fails
    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        out.emit_event(event.clone())
    }
}

/// A node that produces data and may block while doing so (file reads, demuxing).
pub trait Source: Send + 'static {
    /// What the node is.
    fn descriptor(&self) -> NodeDescriptor;

    /// Prepares the source and returns the format of what it will produce.
    ///
    /// # Errors
    ///
    /// * If the source cannot be opened
    fn start(&mut self) -> Result<Format>;

    /// Produces the next data (any amount, via `out`).
    ///
    /// # Errors
    ///
    /// * If reading fails, or a downstream node fails
    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull>;

    /// Moves to the last point at or before `to` from which decoding can start, returning
    /// where it landed. Only called when [`SourceCaps::seekable`] is set, also after the
    /// stream has ended.
    ///
    /// # Errors
    ///
    /// * If the source cannot seek, or the seek fails
    fn seek(&mut self, to: Timestamp) -> Result<Timestamp> {
        let _ = to;
        Err(PipelineError::new(
            ErrorKind::Unsupported,
            "this source cannot seek",
        ))
    }

    /// What the source can do. Asked when a pipeline is started, before
    /// [`Source::start`].
    fn capabilities(&self) -> SourceCaps {
        SourceCaps::default()
    }
}

/// What a sink feeds beyond its own pipeline (a [`Tee`](crate::Tee)'s outputs), told out of
/// band about seeks and failures so that it need not wait for them to arrive in band.
pub trait Downstream: Send + Sync {
    /// Drops what is queued from epochs before `epoch`.
    fn flush_before(&self, epoch: Epoch);

    /// Ends what is fed with `error`.
    fn fail(&self, error: &PipelineError);
}

/// A node that consumes data.
pub trait Sink: Send + 'static {
    /// What the node is.
    fn descriptor(&self) -> NodeDescriptor;

    /// Called with the input format before the first data and whenever it changes. Return
    /// [`Negotiated::accept`] to take it.
    ///
    /// # Errors
    ///
    /// * If the sink can never take `input`
    fn negotiate(&mut self, input: &Format) -> Result<Negotiated>;

    /// Consumes one item: data, or any in-band event (including the format events it
    /// negotiated).
    ///
    /// # Errors
    ///
    /// * If consuming fails
    fn consume(&mut self, item: Item) -> Result<()>;

    /// What the sink feeds, if it hands its items on to other pipelines.
    fn downstream(&self) -> Option<Arc<dyn Downstream>> {
        None
    }
}

/// Convenience for nodes taking frames: the stream of a frames format.
///
/// # Errors
///
/// * If `input` is not frames
pub fn frame_stream(input: &Format) -> Result<&FrameStreamSpec> {
    match input {
        Format::Frames(frames) => Ok(frames),
        Format::Packets(stream) => Err(PipelineError::new(
            ErrorKind::Negotiation,
            format!("expected decoded frames, got {} packets", stream.codec),
        )),
    }
}

/// Convenience for nodes taking packets: the stream of a packets format.
///
/// # Errors
///
/// * If `input` is not packets
pub fn packet_stream(input: &Format) -> Result<&VideoStreamSpec> {
    match input {
        Format::Packets(stream) => Ok(stream),
        Format::Frames(_) => Err(PipelineError::new(
            ErrorKind::Negotiation,
            "expected compressed packets, got decoded frames",
        )),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn spec(format: PixelFormat, width: u32, height: u32) -> FrameSpec {
        FrameSpec::new(format, width, height).unwrap()
    }

    fn max(width: u32, height: u32) -> FrameConstraint {
        FrameConstraint {
            max_width: NonZeroU32::new(width),
            max_height: NonZeroU32::new(height),
            ..FrameConstraint::default()
        }
    }

    #[test]
    fn a_satisfied_constraint_changes_nothing() {
        let input = spec(PixelFormat::Yuv422p, 1919, 1079);
        for constraint in [
            FrameConstraint::default(),
            FrameConstraint::exactly(&input),
            max(1919, 5000),
        ] {
            assert!(constraint.allows(&input), "{constraint:?}");
            assert_eq!(constraint.target(&input), Some(input));
        }
    }

    #[test]
    fn oversized_frames_shrink_in_proportion() {
        let input = spec(PixelFormat::Yuv420p, 1920, 1080);
        let target = |constraint: FrameConstraint| {
            assert!(!constraint.allows(&input));
            let target = constraint.target(&input).unwrap();
            assert!(constraint.allows(&target));
            (target.width.get(), target.height.get())
        };
        assert_eq!(target(max(1280, 5000)), (1280, 720));
        assert_eq!(target(max(5000, 480)), (852, 480));
        assert_eq!(target(max(640, 480)), (640, 360));
    }

    #[test]
    fn resizing_keeps_the_display_aspect() {
        let input =
            spec(PixelFormat::Yuv420p, 720, 480).with_sample_aspect(Rational::new(32, 27).unwrap());
        let wide = FrameConstraint::exactly(&spec(PixelFormat::Yuv420p, 1280, 720));
        assert_eq!(wide.target(&input).unwrap().sample_aspect, Rational::ONE);
        let square = FrameConstraint::exactly(&spec(PixelFormat::Yuv420p, 720, 720));
        assert_eq!(
            square.target(&input).unwrap().sample_aspect,
            Rational::new(16, 9).unwrap()
        );
    }

    #[test]
    fn the_closest_format_loses_least() {
        use PixelFormat::{Nv12, P010, Yuv420p, Yuv420p10, Yuv444p, Yuv444p10};

        let choose = |from, allowed: &[PixelFormat]| {
            FrameConstraint::formats(allowed.iter().copied())
                .target(&spec(from, 16, 16))
                .map(|spec| spec.format)
        };
        assert_eq!(choose(Yuv420p, &[Nv12, P010, Yuv444p]), Some(Nv12));
        assert_eq!(choose(Yuv420p10, &[Nv12, Yuv420p, P010]), Some(P010));
        assert_eq!(choose(Nv12, &[P010, Yuv444p10]), Some(P010));
        assert_eq!(choose(Yuv444p10, &[Yuv420p10, Yuv444p]), Some(Yuv420p10));
        assert_eq!(choose(Yuv420p, &[]), None);
    }

    #[test]
    fn huge_ratios_are_rounded_not_refused() {
        let ratio = ratio(u128::from(u32::MAX) * 4 + 1, u128::from(u32::MAX));
        assert!((ratio.as_f64() - 4.0).abs() < 1e-6, "{ratio}");
    }

    #[test]
    fn formats_are_checked_by_kind() {
        let frames = Format::Frames(FrameStreamSpec {
            frame: spec(PixelFormat::Yuv420p, 16, 16),
            frame_rate: None,
            time_base: Rational::MILLISECONDS,
        });
        assert!(frame_stream(&frames).is_ok());
        assert_eq!(
            packet_stream(&frames).unwrap_err().kind,
            ErrorKind::Negotiation
        );
    }
}
