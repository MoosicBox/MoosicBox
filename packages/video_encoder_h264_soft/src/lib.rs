//! Software H.264/AVC encoding for the `MoosicBox` video pipeline.
//!
//! This is a **quarantined adapter** (spec `video-pipeline` V2): the encoding is done by the
//! third-party crate `oxideav-h264` (pure Rust, MIT), and nothing of it appears in this
//! crate's API, so it can be replaced without touching a caller.
//!
//! What the adapter adds is what a pipeline needs and the crate does not give: a keyframe on
//! any frame, the `avcC` record with level, colour and sample aspect ratio, MP4 samples, exact
//! timestamps through B-frame reordering, and errors instead of panics on settings it does not
//! take.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod encoder;
mod settings;
mod slice;

pub use encoder::{EncoderOptions, H264Encoder, H264EncoderFactory};
pub use settings::{BACKEND_NAME, capabilities};
