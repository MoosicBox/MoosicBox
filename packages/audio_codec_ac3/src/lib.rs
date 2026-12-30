//! `MoosicBox`'s own decoder for AC-3 (Dolby Digital), the sound of DVDs and of many Blu-rays:
//! ETSI TS 102 366, which is ATSC A/52, without its annexes.
//!
//! [`Ac3DecoderFactory`] opens [`Ac3Decoder`]s for an audio pipeline's
//! [`DecodeNode`](moosicbox_audio_pipeline::nodes::DecodeNode). [`Ac3Header`] reads a
//! syncframe's header alone, for a demuxer that splits a stream into syncframes or must
//! announce the format before any audio is decoded.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![forbid(unsafe_code)]

mod allocation;
mod bits;
mod decoder;
mod downmix;
mod header;
mod mantissas;
mod syncframe;
mod tables;
#[cfg(test)]
mod testing;
mod transform;

use moosicbox_audio_pipeline::{ErrorKind, PipelineError};

pub use decoder::{Ac3Decoder, Ac3DecoderFactory, Ac3Options};
pub use downmix::Downmix;
pub use header::{Ac3Header, FRAMES};

fn corrupt(message: impl Into<String>) -> PipelineError {
    PipelineError::new(ErrorKind::Decode, message)
}
