//! Image manipulation utilities using the `image` crate.
//!
//! This module provides a pure Rust implementation for image resizing and encoding
//! using the [`image`](https://docs.rs/image) crate. It supports both synchronous
//! and asynchronous operations.
//!
//! # Features
//!
//! * Synchronous image resizing
//! * Asynchronous image resizing
//! * Support for JPEG and WebP output formats
//! * High-quality Lanczos3 filtering for image resizing
//!
//! # Examples
//!
//! ```rust,no_run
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
//! ```

use bytes::Bytes;
use image::{codecs::jpeg::JpegEncoder, imageops::FilterType};
use thiserror::Error;

use crate::Encoding;

/// Scales an image file down to fit a `width` x `height` box and encodes it in
/// the specified format.
///
/// The image is never cropped or enlarged.
///
/// # Errors
///
/// * [`image::error::ImageError`] - If the image file cannot be opened or decoded
/// * [`image::error::ImageError`] - If the image encoder fails to encode the resized image
///
/// # Examples
///
/// ```rust,no_run
/// use moosicbox_image::{Encoding, image::try_resize_local_file};
///
/// # fn main() -> Result<(), image::error::ImageError> {
/// let bytes = try_resize_local_file(800, 600, "./cover.jpg", Encoding::Jpeg, 85)?;
/// assert!(bytes.is_some());
/// # Ok(())
/// # }
/// ```
#[cfg_attr(feature = "profiling", profiling::function)]
pub fn try_resize_local_file(
    width: u32,
    height: u32,
    path: &str,
    encoding: Encoding,
    quality: u8,
) -> Result<Option<Bytes>, image::error::ImageError> {
    let img = image::open(path)?;
    let resized = if img.width() <= width && img.height() <= height {
        img
    } else {
        img.resize(width, height, FilterType::Lanczos3)
    };
    match encoding {
        Encoding::Jpeg => {
            let mut buffer = Vec::new();
            let mut encoder = JpegEncoder::new_with_quality(&mut buffer, quality);
            encoder.encode_image(&resized)?;
            Ok(Some(buffer.into()))
        }
        Encoding::Webp => webp::Encoder::from_image(&resized).map_or(Ok(None), |encoder| {
            let memory = encoder.encode(quality.into());
            let bytes = memory.to_vec();
            Ok(Some(bytes.into()))
        }),
    }
}

/// Scales the image in `bytes` down to cover a `width` x `height` box and
/// encodes it as `encoding`.
///
/// `bytes` is any format the `image` crate reads, such as JPEG, PNG, or
/// WebP. The image is never cropped or enlarged (see
/// [`crate::covering_size`]).
///
/// Returns `None` when `encoding` can't encode the image (the WebP encoder
/// takes only 8-bit RGB and RGBA images).
///
/// # Errors
///
/// * [`image::error::ImageError`] - If `bytes` isn't an image the `image` crate can decode
/// * [`image::error::ImageError`] - If the image encoder fails to encode the resized image
///
/// # Examples
///
/// ```rust,no_run
/// use moosicbox_image::{Encoding, image::try_resize_bytes_covering};
///
/// # fn main() -> Result<(), image::error::ImageError> {
/// let thumbnail = std::fs::read("./thumbnail.jpg").expect("the thumbnail should exist");
/// let bytes = try_resize_bytes_covering(160, 160, &thumbnail, Encoding::Webp, 80)?;
/// assert!(bytes.is_some());
/// # Ok(())
/// # }
/// ```
#[cfg_attr(feature = "profiling", profiling::function)]
pub fn try_resize_bytes_covering(
    width: u32,
    height: u32,
    bytes: &[u8],
    encoding: Encoding,
    quality: u8,
) -> Result<Option<Bytes>, image::error::ImageError> {
    let img = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()?
        .decode()?;
    let (new_width, new_height) =
        crate::covering_size((img.width(), img.height()), (width, height));
    let resized = if (new_width, new_height) == (img.width(), img.height()) {
        img
    } else {
        img.resize_exact(new_width, new_height, FilterType::Lanczos3)
    };
    match encoding {
        Encoding::Jpeg => {
            let mut buffer = Vec::new();
            let mut encoder = JpegEncoder::new_with_quality(&mut buffer, quality);
            encoder.encode_image(&resized.into_rgb8())?;
            Ok(Some(buffer.into()))
        }
        Encoding::Webp => webp::Encoder::from_image(&resized).map_or(Ok(None), |encoder| {
            Ok(Some(encoder.encode(quality.into()).to_vec().into()))
        }),
    }
}

/// [`try_resize_bytes_covering`] on the runtime's blocking thread pool.
///
/// # Errors
///
/// * [`ResizeImageError::Image`] - If `bytes` can't be decoded, or the resized image encoded
/// * [`ResizeImageError::Join`] - If the blocking task fails to complete
pub async fn try_resize_bytes_covering_async(
    width: u32,
    height: u32,
    bytes: Bytes,
    encoding: Encoding,
    quality: u8,
) -> Result<Option<Bytes>, ResizeImageError> {
    Ok(switchy_async::runtime::Handle::current()
        .spawn_blocking_with_name("image: Resize bytes", move || {
            try_resize_bytes_covering(width, height, &bytes, encoding, quality)
        })
        .await??)
}

/// Error type for image resize operations.
#[derive(Debug, Error)]
pub enum ResizeImageError {
    /// Image processing error from the `image` crate.
    ///
    /// This error occurs when image decoding, processing, or encoding fails.
    #[error(transparent)]
    Image(#[from] image::error::ImageError),
    /// Task join error from the async runtime.
    ///
    /// This error occurs when the blocking task fails to complete successfully.
    #[error(transparent)]
    Join(#[from] switchy_async::task::JoinError),
}

/// Asynchronously resizes an image file and encodes it in the specified format.
///
/// This function offloads the image processing to a blocking thread pool to avoid
/// blocking the async runtime.
///
/// # Errors
///
/// * [`ResizeImageError::Image`] - If the image file cannot be opened, decoded, or encoded
/// * [`ResizeImageError::Join`] - If the blocking task fails to complete
///
/// # Examples
///
/// ```rust,no_run
/// use moosicbox_image::{Encoding, image::try_resize_local_file_async};
///
/// # async fn run() -> Result<(), moosicbox_image::image::ResizeImageError> {
/// let bytes = try_resize_local_file_async(800, 600, "./cover.jpg", Encoding::Webp, 80).await?;
/// assert!(bytes.is_some());
/// # Ok(())
/// # }
/// ```
pub async fn try_resize_local_file_async(
    width: u32,
    height: u32,
    path: &str,
    encoding: Encoding,
    quality: u8,
) -> Result<Option<Bytes>, ResizeImageError> {
    let path = path.to_owned();
    Ok(switchy_async::runtime::Handle::current()
        .spawn_blocking_with_name("image: Resize local file", move || {
            try_resize_local_file(width, height, &path, encoding, quality)
        })
        .await??)
}

#[cfg(test)]
mod tests {
    use image::{ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};

    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        RgbImage::from_pixel(width, height, Rgb([200, 40, 40]))
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn size(bytes: &[u8]) -> (u32, u32) {
        let image = image::load_from_memory(bytes).unwrap();
        (image.width(), image.height())
    }

    #[test]
    fn images_are_scaled_to_cover_the_box_in_either_encoding() {
        let source = png(640, 360);
        for (encoding, format) in [
            (Encoding::Webp, ImageFormat::WebP),
            (Encoding::Jpeg, ImageFormat::Jpeg),
        ] {
            let resized = try_resize_bytes_covering(100, 100, &source, encoding, 80)
                .unwrap()
                .unwrap();
            assert_eq!(image::guess_format(&resized).unwrap(), format);
            assert_eq!(size(&resized), (178, 100));
        }
    }

    #[test]
    fn small_images_keep_their_size() {
        let resized = try_resize_bytes_covering(1000, 1000, &png(32, 18), Encoding::Webp, 80)
            .unwrap()
            .unwrap();
        assert_eq!(size(&resized), (32, 18));
    }

    #[test]
    fn files_fit_the_box_and_keep_a_smaller_size() {
        let dir = std::env::temp_dir().join(format!("moosicbox-image-fit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cover.png");
        std::fs::write(&path, png(400, 200)).unwrap();
        for (width, height, expected) in [
            (100, 100, (100, 50)),
            (4096, 50, (100, 50)),
            (4096, 4096, (400, 200)),
        ] {
            let resized =
                try_resize_local_file(width, height, path.to_str().unwrap(), Encoding::Webp, 80)
                    .unwrap()
                    .unwrap();
            assert_eq!(size(&resized), expected);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn transparent_images_encode_as_jpeg_too() {
        let mut bytes = std::io::Cursor::new(Vec::new());
        RgbaImage::from_pixel(20, 20, Rgba([1, 2, 3, 0]))
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        let resized =
            try_resize_bytes_covering(10, 10, bytes.get_ref(), Encoding::Jpeg, 80).unwrap();
        assert_eq!(size(&resized.unwrap()), (10, 10));
    }

    #[test]
    fn bytes_that_are_no_image_are_an_error() {
        assert!(try_resize_bytes_covering(10, 10, b"not an image", Encoding::Webp, 80).is_err());
        assert!(try_resize_bytes_covering(10, 10, &[], Encoding::Jpeg, 80).is_err());
    }

    #[test_log::test(switchy_async::test)]
    async fn resizing_bytes_runs_off_the_async_runtime() {
        let resized =
            try_resize_bytes_covering_async(50, 50, png(200, 100).into(), Encoding::Webp, 80)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(size(&resized), (100, 50));
    }
}
