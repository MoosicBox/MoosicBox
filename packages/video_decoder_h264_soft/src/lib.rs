//! Software H.264/AVC decoding for the `MoosicBox` video pipeline.
//!
//! This is a **quarantined adapter** (spec `video-pipeline` V2): the decoding is done by the
//! third-party crate `altc264` (pure Rust, no dependencies, MIT), and nothing of it appears in
//! this crate's API, so it can be replaced without touching a caller.
//!
//! What the adapter adds is what a pipeline needs and the crate does not give: the interlacing
//! of each picture (from the slice headers and the picture timing SEI), sample aspect ratio and
//! colour, exact timestamps and durations through B-frame reordering, and errors instead of
//! panics on damaged streams.
//!
//! [`H264DecoderFactory`] is the decoder as a backend of the video pipeline's registry.
//!
//! # Supported streams
//!
//! Baseline to High 4:4:4 Predictive with 8 or 10 bits: CAVLC and CABAC, B-frames, field
//! pictures (PAFF) and macroblock-adaptive frame/field coding (MBAFF), in Annex B or `avcC`
//! framing. Of a Blu-ray 3D (MVC) stream the base view is decoded. Monochrome streams come out
//! as 4:2:0 with neutral chroma.
//!
//! # Example
//!
//! ```rust
//! use moosicbox_video_decoder_h264_soft::{DecoderOptions, H264Decoder, Packet};
//!
//! # fn run(annex_b: &[u8]) -> Result<(), moosicbox_video_decoder_h264_soft::H264Error> {
//! let mut decoder = H264Decoder::new(None, DecoderOptions::default())?;
//! decoder.send(&Packet::new(annex_b))?;
//! decoder.flush()?;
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

mod decoder;
mod headers;
mod pipeline;

pub use decoder::{
    BACKEND_NAME, DecodedPicture, DecoderOptions, H264Decoder, H264Error, MAX_HEIGHT, MAX_WIDTH,
    Packet, capabilities,
};
pub use pipeline::H264DecoderFactory;
