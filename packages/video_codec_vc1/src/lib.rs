//! Software VC-1 (SMPTE ST 421) decoding, Advanced profile, for the `MoosicBox` video pipeline.
//!
//! Pure Rust, written from the standard: this is the VC-1 of Blu-ray discs and HD DVDs.
//!
//! # Supported streams
//!
//! The Advanced profile with progressive pictures, interlaced frames and field pictures: I, P,
//! B, BI and skipped pictures, slices, all transform sizes, varying quantizers, intensity
//! compensation, overlap smoothing, the deblocking filter and range mapping. The Simple and
//! Main profiles (WMV 9 in ASF files) are refused as unsupported.
//!
//! [`Vc1DecoderFactory`] is the decoder as a backend of the video pipeline's registry.
//!
//! # Example
//!
//! ```rust
//! use moosicbox_video_codec_vc1::{Packet, Vc1Decoder};
//!
//! # fn run(access_unit: &[u8]) -> Result<(), moosicbox_video_codec_vc1::Vc1Error> {
//! let mut decoder = Vc1Decoder::new(None)?;
//! decoder.send(&Packet::new(access_unit))?;
//! decoder.flush();
//! while let Some(picture) = decoder.receive()? {
//!     println!("{}x{}", picture.spec().width, picture.spec().height);
//! }
//! # Ok(())
//! # }
//! # run(&[]).unwrap();
//! ```
//!
//! # Features
//!
//! * `simulator` - the pipeline runs under switchy's deterministic simulator

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
// Sample arithmetic: every value is bounded by the bits it was read from or by a clamp.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]
// `place` and `plane`, `bits` and `bias`, and vectors `a`, `b`, `c` as the standard has them.
#![allow(clippy::many_single_char_names, clippy::similar_names)]

mod bdu;
mod bitplane;
mod bits;
mod coefficients;
mod decoder;
mod field;
mod filter;
mod frame;
mod grid;
mod headers;
mod interlaced;
mod motion;
mod picture;
mod picture_decoder;
mod pipeline;
mod progressive;
#[allow(clippy::unreadable_literal)]
#[rustfmt::skip]
mod tables;
mod transform;

pub use decoder::{
    BACKEND_NAME, DecodedPicture, MAX_HEIGHT, MAX_WIDTH, Packet, Vc1Decoder, Vc1Error, capabilities,
};
pub use pipeline::Vc1DecoderFactory;
