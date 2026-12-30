//! The `MoosicBox` video pipeline: decoding, processing, and encoding video as chains of
//! nodes with replaceable backends.
//!
//! A pipeline is a chain of nodes ([`Source`] → [`Processor`]s → [`Sink`]) carrying
//! compressed packets or decoded frames ([`Data`]) plus in-band events ([`StreamEvent`])
//! that order format changes and seeks with the data. Nodes are plain synchronous code. A
//! [`Chain`] runs on its caller's thread as a [`Segment`], or on threads of its own joined
//! by bounded queues, controlled through a [`PipelineHandle`]. A [`Tee`] hands one stream to
//! several pipelines, which may come and go while it runs.
//!
//! Codecs implement [`VideoDecoder`] and [`VideoEncoder`] in crates of their own; a
//! [`CodecRegistry`] picks a backend by preference and capability and says why it passed
//! over the others. A node that needs frames of another format or size
//! [says so](Negotiated::Requires), and gets converters from the chain's
//! [`ConverterRegistry`] put in front of it.
//!
//! The shape is that of the audio pipeline (`moosicbox_audio_pipeline`), whose identifiers,
//! [epochs](models::Epoch), and pipeline states it shares, so that a muxer can take both.
//! See `spec/video-pipeline/architecture.md` for the design.
//!
//! # Example
//!
//! ```rust
//! use moosicbox_video_pipeline::{
//!     Chain, FrameStreamSpec, PortKind,
//!     models::{FrameSpec, PixelFormat, Rational},
//!     nodes::{CaptureSink, MemorySource},
//! };
//!
//! # fn main() -> Result<(), moosicbox_video_pipeline::PipelineError> {
//! let frames = FrameStreamSpec {
//!     frame: FrameSpec::new(PixelFormat::Yuv420p, 720, 480).unwrap(),
//!     frame_rate: Some(Rational::new(30_000, 1_001).unwrap()),
//!     time_base: Rational::MPEG_CLOCK,
//! };
//! let (sink, captured) = CaptureSink::new(PortKind::Frames);
//! let mut segment = Chain::new(MemorySource::black_frames(frames, 3)?).into_segment(sink)?;
//! segment.run_to_end()?;
//!
//! let times: Vec<_> = captured.data().iter().map(|frame| frame.pts().ticks()).collect();
//! assert_eq!(times, [0, 3_003, 6_006]);
//! # Ok(())
//! # }
//! ```
//!
//! # Features
//!
//! * `simulator` - run under switchy's deterministic simulator

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod codec;
pub mod convert;
pub mod error;
pub mod frame;
pub mod item;
pub mod node;
pub mod nodes;
pub mod packet;
mod pipeline;
mod queue;
pub mod registry;
mod segment;
mod stats;
mod sync;
mod tee;

/// The vocabulary the pipeline is built on: that of `moosicbox_video_pipeline_models`, and
/// what it shares with the audio pipeline.
pub mod models {
    pub use moosicbox_audio_pipeline_models::{Epoch, NodeId, NodeKind, PipelineState, QueueId};
    pub use moosicbox_video_pipeline_models::*;
}

pub use codec::{DecoderFactory, EncoderFactory, VideoDecoder, VideoEncoder};
pub use convert::{ConversionStep, ConverterFactory, ConverterRegistry, FrameConverter};
pub use error::{ErrorKind, ErrorPolicy, PipelineError, Result};
pub use frame::{DeviceFrame, FramePool, FrameStorage, Plane, PlaneMut, PooledPlanes, VideoFrame};
pub use item::{Data, Format, FrameStreamSpec, Item, PortKind, StreamEvent};
pub use node::{
    Downstream, FrameConstraint, Negotiated, NodeDescriptor, Processor, Pull, Sink, Source,
    SourceCaps,
};
pub use packet::EncodedVideoPacket;
pub use pipeline::{BlockingPipelineHandle, Chain, PipelineHandle, PipelineSnapshot};
pub use queue::QueueStats;
pub use registry::{
    BackendPreference, CodecRegistry, SelectError, Selected, SelectedDecoder, SelectedEncoder,
};
pub use segment::{Emitter, RunSummary, Segment};
pub use stats::{NodeSnapshot, NodeStats};
pub use tee::{Tee, TeeHandle, TeeOptions, TeeOutput, TeeOutputId, TeePolicy};
