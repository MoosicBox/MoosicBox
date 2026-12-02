//! The `MoosicBox` audio pipeline: one architecture for every decode, transform, encode,
//! and output path.
//!
//! A pipeline is a chain of nodes ([`Source`] → [`Processor`]s → [`Sink`]) carrying bytes,
//! compressed packets, or decoded audio ([`Data`]) plus in-band events ([`StreamEvent`])
//! that order format changes, seeks, and track boundaries with the data. Nodes are plain
//! synchronous code; a [`Segment`] runs a chain on one executor, pushing data through by
//! direct calls, negotiating formats, keeping per-node counters, and running inline taps.
//!
//! See `spec/audio-pipeline/architecture.md` for the full design.
//!
//! # Example
//!
//! ```rust
//! use moosicbox_audio_pipeline::{
//!     Chain,
//!     models::{ChannelLayout, PortKind, SampleFormat, StreamSpec},
//!     nodes::{CaptureSink, Gain, Signal, ToneSource},
//! };
//!
//! # fn main() -> Result<(), moosicbox_audio_pipeline::PipelineError> {
//! let spec = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32);
//! let tone = ToneSource::new(spec, Signal::Sine { frequency: 440.0, amplitude: 0.5 }, 48_000)?;
//!
//! let mut chain = Chain::new(tone);
//! let gain = Gain::new();
//! let volume = gain.volume();
//! chain.push(gain);
//! let (sink, captured) = CaptureSink::new(PortKind::Pcm);
//!
//! volume.set(0.5);
//! let summary = chain.into_segment(sink)?.run_to_end()?;
//!
//! assert_eq!(captured.take_interleaved().len(), 48_000 * 2);
//! assert_eq!(summary.nodes.len(), 3);
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod adapter;
#[cfg(feature = "api")]
pub mod api;
pub mod buffer;
pub mod error;
pub mod events;
pub mod item;
pub mod live;
pub mod node;
pub mod nodes;
pub mod param;
pub mod pipeline;
pub mod queue;
pub mod reader;
pub mod registry;
pub mod rt;
pub mod segment;
pub mod stats;
pub mod sync;
pub mod tap;

pub use moosicbox_audio_pipeline_models as models;

pub use buffer::{AudioBlock, BlockPool, OutputSample, SharedBlock};
pub use error::{ErrorKind, ErrorPolicy, PipelineError, Result};
pub use events::EventStream;
pub use item::{
    ByteChunk, CodecPrivate, Data, EncodedPacket, FormatInfo, Item, StreamEvent, TrackInfo,
};
pub use live::{Monitor, MonitorOptions, PipelineRegistry};
pub use node::{
    AsyncSource, FormatConstraint, Negotiated, Processor, Pull, SeekTarget, Sink, Source,
    SourceCaps,
};
pub use param::{ParamHandle, ParamSmoother, ParamSpec};
pub use pipeline::{
    BlockingPipelineHandle, BranchId, BranchOptions, BranchPolicy, PipelineBuilder, PipelineHandle,
    PipelineOptions,
};
pub use reader::{BlockingByteReader, UpstreamSeek};
pub use rt::{Mark, RtConsumer, RtProducer, SinkClock, rt_ring};
pub use segment::{Chain, EditOptions, Emitter, InlineTap, RunSummary, Segment, TapView};
pub use stats::NodeStatsCell;
pub use tap::{Tap, TapItem, TapOptions, TapPoint, TapPolicy};
