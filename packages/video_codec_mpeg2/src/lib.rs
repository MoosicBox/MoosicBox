//! `MoosicBox`'s own MPEG-1 and MPEG-2 video decoder (ISO/IEC 11172-2, ISO/IEC 13818-2), for
//! DVDs and the Blu-rays that use it. Pure safe Rust, without third-party codec code.
//!
//! * [`Mpeg2Decoder`] - coded pictures in, [`DecodedFrame`]s out in display order
//! * [`ElementaryStreamParser`] - cuts a raw elementary stream into the [`AccessUnit`]s the
//!   decoder takes
//!
//! It decodes frame and field pictures with every prediction mode of the main and 4:2:2
//! profiles, in 4:2:0, 4:2:2 and 4:4:4, and spreads slices over threads. Scalable streams are
//! refused. Field order and 3:2 pulldown flags come out with each frame, for inverse telecine
//! and deinterlacing.
//!
//! Input is untrusted: malformed headers are errors, damaged slices are concealed, and what is
//! allocated is bounded by [`DecoderOptions::max_pixels`].
//!
//! # Features
//!
//! * `simulator` - slice threads run under `switchy_thread`'s deterministic simulator

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![forbid(unsafe_code)]

mod bits;
mod decoder;
mod error;
mod frame;
mod headers;
mod idct;
mod motion;
mod parser;
mod slice;
mod tables;

pub use decoder::{DecoderOptions, DecoderStats, Mpeg2Decoder};
pub use error::DecodeError;
pub use frame::{DecodedFrame, PlanarBuffer};
pub use headers::{PictureType, SequenceInfo};
pub use moosicbox_video_pipeline_models as models;
pub use parser::{AccessUnit, ElementaryStreamParser};
