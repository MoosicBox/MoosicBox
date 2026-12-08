//! Image resizing and format conversion utilities.
//!
//! This crate provides high-performance image resizing with support for multiple backends
//! and output formats. It offers both synchronous and asynchronous APIs for image manipulation.
//!
//! # Backends
//!
//! * `libvips` - High-performance image processing using libvips (not available on Windows)
//! * `image` - Pure Rust image processing using the `image` crate
//!
//! # Supported Formats
//!
//! * JPEG - Lossy compression with configurable quality
//! * WebP - Modern image format with better compression
//!
//! # Features
//!
//! * `libvips` - Enable libvips backend for high-performance processing
//! * `image` - Enable pure Rust image backend
//!
//! # Examples
//!
//! ```rust,no_run
//! # #[cfg(feature = "image")]
//! # {
//! # use moosicbox_image::Encoding;
//! use moosicbox_image::image::try_resize_local_file;
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! // Resize an image to 800x600 JPEG with quality 85
//! let resized = try_resize_local_file(
//!     800,
//!     600,
//!     "/path/to/image.jpg",
//!     Encoding::Jpeg,
//!     85,
//! )?;
//! # Ok(())
//! # }
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use strum_macros::{AsRefStr, Display, EnumString};

/// Image manipulation utilities using the `image` crate.
#[cfg(feature = "image")]
pub mod image;
/// Image manipulation utilities using `libvips`.
#[cfg(not(target_os = "windows"))]
#[cfg(feature = "libvips")]
pub mod libvips;

/// Image encoding format.
#[derive(Debug, Copy, Clone, Display, EnumString, AsRefStr)]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum Encoding {
    /// JPEG encoding format.
    Jpeg,
    /// WebP encoding format.
    Webp,
}

/// The size to scale a `source` (width, height) image to so it covers a
/// `target` box.
///
/// It is as small as it can be while at least as wide and as tall as the
/// box, keeping its aspect ratio. An image that doesn't cover the box
/// already keeps its size: it is never enlarged.
///
/// # Examples
///
/// ```rust
/// use moosicbox_image::covering_size;
///
/// // A 16:9 thumbnail for a square box keeps its width to height ratio.
/// assert_eq!(covering_size((1280, 720), (160, 160)), (285, 160));
/// // Too small already: kept.
/// assert_eq!(covering_size((320, 180), (400, 400)), (320, 180));
/// ```
#[must_use]
pub fn covering_size(source: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    let (width, height) = (u64::from(source.0), u64::from(source.1));
    let (box_width, box_height) = (u64::from(target.0.max(1)), u64::from(target.1.max(1)));
    if width == 0 || height == 0 || width < box_width || height < box_height {
        return source;
    }
    // Fit the box's width; when that's too short, fit its height instead.
    let (new_width, new_height) = if height * box_width >= box_height * width {
        (box_width, (height * box_width).div_ceil(width))
    } else {
        ((width * box_height).div_ceil(height), box_height)
    };
    (
        u32::try_from(new_width).unwrap_or(source.0).min(source.0),
        u32::try_from(new_height).unwrap_or(source.1).min(source.1),
    )
}

#[cfg(test)]
mod tests {
    use super::covering_size;

    #[test]
    fn covering_sizes_cover_the_box_keeping_the_aspect_ratio() {
        // Wide images fit the box's height, tall ones its width.
        assert_eq!(covering_size((1280, 720), (160, 160)), (285, 160));
        assert_eq!(covering_size((720, 1280), (160, 160)), (160, 285));
        assert_eq!(covering_size((1280, 720), (320, 90)), (320, 180));
        // The same aspect ratio fits exactly.
        assert_eq!(covering_size((1280, 720), (640, 360)), (640, 360));
        assert_eq!(covering_size((500, 500), (100, 100)), (100, 100));
    }

    #[test]
    fn images_are_never_enlarged() {
        assert_eq!(covering_size((320, 180), (400, 400)), (320, 180));
        // Wide enough but too short is too small too.
        assert_eq!(covering_size((1280, 180), (400, 400)), (1280, 180));
        assert_eq!(covering_size((100, 100), (100, 100)), (100, 100));
        assert_eq!(covering_size((0, 0), (10, 10)), (0, 0));
        // A zero box is a one-pixel box.
        assert_eq!(covering_size((200, 100), (0, 0)), (2, 1));
    }
}
