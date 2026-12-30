//! What `moosicbox_transcode` is asked to make, and the arithmetic of its segments.
//!
//! These types carry no codec, thread, or I/O dependency, so hosts, APIs, and players can
//! describe a ladder and compute its segments without pulling in the transcoder. See
//! `spec/video-pipeline/architecture.md` (V5, V6, V7, V11).
//!
//! # Main types
//!
//! * [`LadderPlan`], [`VideoRung`], [`AudioRendition`] - what to make of one source
//! * [`SegmentTimeline`], [`UnitGrid`] - where segments start, and which frames or audio
//!   packets each holds
//! * [`Progress`] - what a running job reports
//!
//! # Example
//!
//! ```rust
//! use moosicbox_transcode_models::{SegmentTimeline, UnitGrid};
//! use moosicbox_video_pipeline_models::{Rational, Timestamp};
//!
//! let six_seconds = Rational::new(6, 1).unwrap();
//! let duration = Timestamp::new(20_000, Rational::MILLISECONDS);
//! let timeline = SegmentTimeline::new(six_seconds, duration).unwrap();
//! // The 2 s left after three segments are too short for one of their own.
//! assert_eq!(timeline.segment_count(), 3);
//!
//! let film = UnitGrid::frames(Rational::new(24_000, 1_001).unwrap());
//! assert_eq!(timeline.units(1, film), Some(144..288));
//! ```

#![no_std]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

extern crate alloc;

mod plan;
mod progress;
mod timeline;

pub use plan::{
    AudioRendition, AudioRenditionCodec, BurnIn, FieldProcessing, InvalidPlan, LadderPlan,
    RenditionId, VideoRung,
};
pub use progress::Progress;
pub use timeline::{InvalidTimeline, SegmentTimeline, UnitGrid};
