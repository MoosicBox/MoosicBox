//! H.264, HEVC and AV1 encoding on Intel and AMD GPUs (or whatever else has a VA-API driver)
//! for the `MoosicBox` video pipeline.
//!
//! `libva` is loaded at run time, so building needs neither it nor a driver, and where they are
//! missing [`VaapiFactory`] reports why instead of failing. The bindings (`ffi`) are written by
//! hand and cover only what is used.
//!
//! Frames come from main memory and are copied into the driver's surfaces. The headers of the
//! stream are written here and handed to the driver; drivers that insist write their own.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod av1;
mod driver;
mod encoder;
mod factory;
#[cfg(test)]
mod fake;
mod ffi;
mod h264;
mod hevc;
mod limits;
mod rate;
mod session;
mod stream;

pub use driver::Driver;
pub use encoder::VaapiEncoder;
pub use factory::{DEFAULT_DEVICE, VaapiFactory};
