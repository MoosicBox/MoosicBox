//! Shared vocabulary of the `MoosicBox` video pipeline (`moosicbox_video_pipeline`).
//!
//! These types describe time, frames, codecs, encoder settings, and backend capabilities
//! without any runtime, codec, or I/O dependencies, so API and UI crates can depend on them
//! without pulling in the pipeline itself. See `spec/video-pipeline/architecture.md`.
//!
//! # Main types
//!
//! * [`Rational`], [`Timestamp`] - exact time in a stream's own time base (V4)
//! * [`PixelFormat`], [`ColorInfo`], [`FrameSpec`], [`FieldInfo`] - the shape of decoded
//!   frames (V3)
//! * [`VideoCodec`], [`CodecConfig`], [`VideoStreamSpec`] - what a stream carries
//! * [`EncoderSettings`], [`RateControl`], [`KeyframePolicy`] - what an encoder is asked for
//! * [`Capabilities`], [`Unsupported`] - what a backend can do, and why not (V2)
//!
//! # Features
//!
//! * `serde` (default) - `Serialize`/`Deserialize` for every type
//! * `media-models` - conversions to and from `moosicbox_media_models::VideoCodec`
//!
//! The crate is `no_std` (it needs only `core` and `alloc`) unless `media-models` is on.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![cfg_attr(not(any(test, feature = "media-models")), no_std)]

extern crate alloc;

pub mod capabilities;
pub mod codec;
pub mod encoder;
pub mod frame;
pub mod time;

pub use capabilities::{BackendKind, Capabilities, Unsupported};
pub use codec::{CodecConfig, VideoCodec, VideoStreamSpec};
pub use encoder::{
    CodecProfile, EncoderSettings, EncoderSpeed, InvalidSettings, KeyframePolicy,
    MAX_QUALITY_LEVEL, RateControl, RateControlMode,
};
pub use frame::{
    ColorInfo, ColorPrimaries, ColorRange, FieldInfo, FieldOrder, FrameSpec, MatrixCoefficients,
    PixelFormat, TransferCharacteristics,
};
pub use time::{Rational, Rounding, Timestamp};
