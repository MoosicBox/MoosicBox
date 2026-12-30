//! Software AV1 encoding for the `MoosicBox` video pipeline.
//!
//! This is a **quarantined adapter** (spec `video-pipeline` V2): the encoding is done by the
//! third-party crate `rav1e` (BSD-2-Clause), and nothing of it appears in this crate's API, so
//! it can be replaced without touching a caller.
//!
//! What the adapter adds is what a pipeline needs and the crate does not give: a complete
//! `av1C` record before the first frame, MP4 samples, timestamps, and segments that do not
//! depend on what was encoded before them.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod coder;
mod encoder;
mod settings;

pub use encoder::{Av1Encoder, Av1EncoderFactory, EncoderOptions};
pub use settings::{BACKEND_NAME, capabilities};
