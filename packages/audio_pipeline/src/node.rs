//! The traits every pipeline node implements.
//!
//! Nodes are synchronous: a node never sees a thread, a channel, or a lock. The pipeline
//! calls a node with one item at a time and hands it an [`Emitter`] that pushes output
//! synchronously into the next node (or into the segment's outbound queue).

use std::{
    collections::BTreeSet,
    task::{Context, Poll},
    time::Duration,
};

use moosicbox_audio_pipeline_models::{
    ChannelLayout, Format, MediaPos, NodeDescriptor, StreamSpec,
};

use crate::{
    error::{ErrorKind, PipelineError, Result},
    item::{Data, FormatInfo, Item, StreamEvent},
    segment::Emitter,
};

/// A node's answer to an input format.
#[derive(Debug, Clone)]
pub enum Negotiated {
    /// The node accepts the input and will produce this output format. Sinks return the
    /// input itself (see [`Negotiated::accept`]).
    Output(FormatInfo),
    /// The node cannot take the input as is, but would take input satisfying this
    /// constraint (the pipeline can insert a converter to provide it).
    Requires(FormatConstraint),
}

impl Negotiated {
    /// Accepts `input` unchanged (pass-through processors and sinks).
    #[must_use]
    pub fn accept(input: &FormatInfo) -> Self {
        Self::Output(input.clone())
    }
}

/// What a node needs from its decoded-audio input. `None` fields accept anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormatConstraint {
    /// Acceptable sample rates.
    pub sample_rates: Option<BTreeSet<u32>>,
    /// Acceptable channel layouts.
    pub channels: Option<BTreeSet<ChannelLayout>>,
}

impl FormatConstraint {
    /// Whether `spec` satisfies the constraint.
    #[must_use]
    pub fn allows(&self, spec: &StreamSpec) -> bool {
        self.sample_rates
            .as_ref()
            .is_none_or(|rates| rates.contains(&spec.sample_rate))
            && self
                .channels
                .as_ref()
                .is_none_or(|layouts| layouts.contains(&spec.channels))
    }
}

/// Whether a source has more to produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pull {
    /// Call `pull` again.
    More,
    /// The stream is finished.
    End,
}

/// Where to seek.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekTarget {
    /// A time from the start of the stream.
    Time(Duration),
    /// A frame position.
    Position(MediaPos),
    /// A byte offset (byte sources only).
    Byte(u64),
}

/// What a source can do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceCaps {
    /// Whether [`Source::seek`] works.
    pub seekable: bool,
    /// The stream's duration, when known.
    pub duration: Option<MediaPos>,
    /// The stream's length in bytes, when known (byte sources).
    pub byte_len: Option<u64>,
    /// Whether the stream is live (unbounded, not seekable in time).
    pub live: bool,
}

/// A node with one input and one output.
pub trait Processor: Send + 'static {
    /// What the node is (its name, ports, and configuration).
    fn descriptor(&self) -> NodeDescriptor;

    /// Called with the input format before the first data and whenever it changes.
    /// Returns the output format, or what input the node would need instead.
    ///
    /// # Errors
    ///
    /// * If the node can never process `input`
    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated>;

    /// Processes one unit of data, emitting any number of outputs.
    ///
    /// # Errors
    ///
    /// * If processing fails, or a downstream node fails while processing an emitted item
    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()>;

    /// Handles an in-band event other than [`StreamEvent::Format`] (which goes to
    /// [`Processor::negotiate`]). The default forwards it. Override to reset state on
    /// [`StreamEvent::Discontinuity`] or to emit buffered data on
    /// [`StreamEvent::EndOfStream`] before forwarding.
    ///
    /// # Errors
    ///
    /// * If handling the event fails, or a downstream node fails
    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        out.emit_event(event.clone())
    }

    /// Frames the node currently holds internally (delay between input and output).
    fn latency_frames(&self) -> u64 {
        0
    }

    /// Called when the node is removed from a running pipeline (or replaced). Anything it
    /// still holds is discarded; analyzers finalize their results here.
    fn on_remove(&mut self) {}
}

/// A node that produces data and may block while doing so (file reads, demuxing).
/// Runs only on blocking executors.
pub trait Source: Send + 'static {
    /// What the node is.
    fn descriptor(&self) -> NodeDescriptor;

    /// Prepares the source and returns the format of what it will produce.
    ///
    /// # Errors
    ///
    /// * If the source cannot be opened
    fn start(&mut self) -> Result<FormatInfo>;

    /// Produces the next data (any amount, via `out`).
    ///
    /// # Errors
    ///
    /// * If reading fails, or a downstream node fails
    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull>;

    /// Moves to `to`, returning where it actually landed. The default does not support
    /// seeking.
    ///
    /// # Errors
    ///
    /// * If the source cannot seek, or the seek fails
    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos> {
        let _ = to;
        Err(PipelineError::new(
            ErrorKind::Unsupported,
            "this source cannot seek",
        ))
    }

    /// What the source can do.
    fn capabilities(&self) -> SourceCaps {
        SourceCaps::default()
    }
}

/// A non-blocking I/O source, polled on an async executor.
pub trait AsyncSource: Send + 'static {
    /// What the node is.
    fn descriptor(&self) -> NodeDescriptor;

    /// Polls the source open, returning the format of what it will produce.
    ///
    /// # Errors
    ///
    /// * If the source cannot be opened
    fn poll_start(&mut self, cx: &mut Context<'_>) -> Poll<Result<FormatInfo>>;

    /// Polls for the next data (any amount, via `out`).
    ///
    /// # Errors
    ///
    /// * If reading fails, or a downstream node fails
    fn poll_pull(&mut self, cx: &mut Context<'_>, out: &mut Emitter<'_>) -> Poll<Result<Pull>>;

    /// Starts moving to `to`; subsequent polls deliver data from there. The default does not
    /// support seeking.
    ///
    /// # Errors
    ///
    /// * If the source cannot seek
    fn start_seek(&mut self, to: SeekTarget) -> Result<()> {
        let _ = to;
        Err(PipelineError::new(
            ErrorKind::Unsupported,
            "this source cannot seek",
        ))
    }

    /// What the source can do.
    fn capabilities(&self) -> SourceCaps {
        SourceCaps::default()
    }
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
    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated>;

    /// Consumes one item: data, or any in-band event (including the format events it
    /// negotiated).
    ///
    /// # Errors
    ///
    /// * If consuming fails
    fn consume(&mut self, item: Item) -> Result<()>;

    /// The playback clock of a device sink (or its simulation): the pipeline pauses,
    /// flushes, and closes the device through it, and reads what it played. The end of the
    /// stream only counts as reached if the sink, consuming it, marks the clock
    /// [ended](crate::rt::SinkClock::set_ended).
    fn clock(&self) -> Option<crate::rt::SinkClock> {
        None
    }
}

/// Convenience for PCM-only nodes: the stream spec of a PCM format.
///
/// # Errors
///
/// * If `input` is not PCM
pub fn pcm_spec(input: &FormatInfo) -> Result<StreamSpec> {
    match &input.format {
        Format::Pcm(spec) => Ok(*spec),
        other => Err(PipelineError::new(
            ErrorKind::Negotiation,
            format!("expected decoded audio, got {other:?}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline_models::SampleFormat;

    use super::*;

    #[test]
    fn constraints_allow_matching_specs_only() {
        let constraint = FormatConstraint {
            sample_rates: Some([48_000].into()),
            channels: None,
        };
        let spec = StreamSpec::new(48_000, ChannelLayout::Mono, SampleFormat::S16);
        assert!(constraint.allows(&spec));
        assert!(!constraint.allows(&StreamSpec {
            sample_rate: 44_100,
            ..spec
        }));
        assert!(FormatConstraint::default().allows(&spec));
    }
}
