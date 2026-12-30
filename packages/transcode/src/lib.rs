//! The `MoosicBox` transcode orchestrator: one source into a ladder of renditions, cut into
//! segments that fit together whichever run made them.
//!
//! A [`Title`] is opened once; a [`Job`] makes some of its segments as a
//! [`LadderPlan`](models::LadderPlan) says and hands them to the host's [`SegmentSink`]. The
//! host owns caching, eviction, and sharing (architecture V11).
//!
//! * **Decode once**: a job's video rungs share one decoder and field filter (V6). Rungs join
//!   and leave a running job at segment boundaries ([`Job::add_rung`], [`Job::drop_rung`]).
//! * **Any segment alone**: a job may start at any segment. A segment's bytes follow from the
//!   title, the plan, and the encoder, not from the run that made it: decoding starts early
//!   enough, filters and encoders start afresh for every segment, and every frame has its
//!   place on a grid that starts at the title's beginning (V5).
//! * **Fields**: [`Title::detect_fields`] judges a whole title once; its plans keep the answer.
//! * **Subtitles**: a bitmap track can be drawn into every rung, after scaling.
//! * **Aligned**: all renditions are cut at the multiples of one segment length.
//!
//! See `spec/video-pipeline/architecture.md`.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

mod audio;
mod detect;
mod error;
mod input;
mod job;
mod picture;
mod rung;
mod segmenter;
mod sink;
mod source;
mod subtitles;
mod title;

pub use moosicbox_transcode_models as models;

#[cfg(any(feature = "aac", feature = "opus"))]
pub use audio::PacketEncoderFactory;
pub use audio::{AudioBackends, AudioEncoderFactory, AudioEncoding};
pub use error::{Error, Result, SinkError};
pub use input::{MediaInput, MediaRead};
pub use job::{Backends, Job, JobSummary, RenditionOutcome};
pub use sink::{InitSegment, MediaSegment, SegmentSink, StreamInfo};
pub use title::{Title, TitleVideo};
