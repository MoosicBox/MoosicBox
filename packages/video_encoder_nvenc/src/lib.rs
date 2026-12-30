//! H.264, HEVC and AV1 encoding on NVIDIA GPUs for the `MoosicBox` video pipeline.
//!
//! The driver's NVENC and CUDA libraries are loaded at run time, so building needs neither,
//! and where they are missing [`NvencFactory`] reports why instead of failing. The bindings
//! (`ffi`) are written by hand and cover only what is used, at version 12.0 of the API: newer
//! drivers accept it, and it is the first with AV1.
//!
//! Frames come from main memory and are copied into the driver's buffers.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod driver;
mod encoder;
mod factory;
#[cfg(test)]
mod fake;
mod ffi;
mod params;
mod session;

pub use driver::Driver;
pub use encoder::NvencEncoder;
pub use factory::NvencFactory;
