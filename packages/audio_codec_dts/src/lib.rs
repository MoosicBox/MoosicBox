//! A decoder for DTS and DTS-HD Master Audio, written from ETSI TS 102 114.
//!
//! [`DtsDecoderFactory`] opens it for an audio pipeline's
//! [`DecodeNode`](moosicbox_audio_pipeline::nodes::DecodeNode). [`Decoder`] decodes frames
//! without a pipeline, and [`Splitter`] cuts an elementary stream into them.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![forbid(unsafe_code)]

mod bits;
mod core;
mod decoder;
mod downmix;
mod exss;
mod fixed;
mod huffman;
mod huffman_books;
mod pipeline;
mod speakers;
mod splitter;
mod subband;
mod synthesis;
/// The numbers read as in the specification, without separators.
#[allow(clippy::unreadable_literal)]
mod tables;
mod xll;

pub use crate::core::CoreHeader;
pub use decoder::{DecodedFrame, Decoder, Plane};
pub use pipeline::{DtsDecoderFactory, DtsPacketDecoder};
pub use splitter::Splitter;

/// Why a frame can't be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DtsError {
    /// The data ends before the frame does.
    #[error("the frame is cut off")]
    Truncated,
    /// The data doesn't start with a sync word.
    #[error("no sync word")]
    NoSync,
    /// A field has a value it can't have, or a check failed.
    #[error("invalid {0}")]
    Invalid(&'static str),
    /// The stream uses something the decoder doesn't implement.
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
}
