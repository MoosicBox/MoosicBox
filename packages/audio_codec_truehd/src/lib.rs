//! A decoder for Dolby `TrueHD` and Meridian Lossless Packing (MLP), which it grew from.
//!
//! [`TrueHdDecoderFactory`] opens it for an audio pipeline's
//! [`DecodeNode`](moosicbox_audio_pipeline::nodes::DecodeNode). [`Decoder`] decodes access
//! units without a pipeline, and [`Splitter`] cuts an elementary stream into them.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![forbid(unsafe_code)]

mod bits;
mod decoder;
mod huffman;
mod noise;
mod pipeline;
mod speakers;
mod splitter;
mod substream;
mod sync;

pub use decoder::{Checks, DecodedFrame, Decoder};
pub use pipeline::{TrueHdDecoderFactory, TrueHdPacketDecoder};
pub use splitter::Splitter;

/// Why an access unit can't be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TrueHdError {
    /// The data ends before the access unit does.
    #[error("the access unit is cut off")]
    Truncated,
    /// A field has a value it can't have, or a check failed.
    #[error("invalid {0}")]
    Invalid(&'static str),
    /// The stream uses something the decoder doesn't implement.
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
}

/// The most channels of a presentation this decoder plays.
const MAX_CHANNELS: usize = 8;

/// The most samples of an access unit: 1/1200 s at 192 kHz.
const MAX_SAMPLES: usize = 160;
