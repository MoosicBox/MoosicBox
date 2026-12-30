//! Cutting a rectangle out of a frame (letterbox bars, overscan).

use moosicbox_video_pipeline_models::FrameSpec;

use crate::{
    error::{FilterError, Result},
    frame::{FrameMut, FrameRef, plane_size, same_shape},
};

/// A rectangle of a frame, in luma samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CropRect {
    /// Columns left of it.
    pub x: u32,
    /// Rows above it.
    pub y: u32,
    /// Its width.
    pub width: u32,
    /// Its height.
    pub height: u32,
}

impl CropRect {
    /// The shape of what the rectangle cuts from a frame of `from`.
    ///
    /// # Errors
    ///
    /// * [`FilterError::Unsupported`] if it is empty or not inside the frame, or starts
    ///   between two chroma samples (at an odd column or row of a 4:2:0 frame)
    pub fn apply_to(&self, from: &FrameSpec) -> Result<FrameSpec> {
        let (shift_x, shift_y) = from.format.chroma_shift();
        let inside = |start: u32, size: u32, whole: u32| {
            start.checked_add(size).is_some_and(|end| end <= whole)
        };
        let aligned = self.x.is_multiple_of(1 << shift_x) && self.y.is_multiple_of(1 << shift_y);
        let spec = FrameSpec::new(from.format, self.width, self.height).filter(|_| {
            aligned
                && inside(self.x, self.width, from.width.get())
                && inside(self.y, self.height, from.height.get())
        });
        let Some(spec) = spec else {
            return Err(FilterError::Unsupported(format!(
                "cropping {self:?} out of a {}x{} {:?} frame",
                from.width, from.height, from.format
            )));
        };
        Ok(FrameSpec {
            width: spec.width,
            height: spec.height,
            ..*from
        })
    }
}

/// Copies `rect` of `source` into `out`.
///
/// # Errors
///
/// * [`FilterError::Unsupported`] if the rectangle does not fit (see [`CropRect::apply_to`])
/// * [`FilterError::Mismatch`] if `out` does not have the rectangle's size and the source's
///   format
pub fn crop(source: &FrameRef<'_>, rect: CropRect, out: &mut FrameMut<'_>) -> Result<()> {
    let spec = rect.apply_to(source.spec())?;
    same_shape(&spec, out.spec())?;
    let format = spec.format;
    let (shift_x, shift_y) = format.chroma_shift();
    let (_, mut planes) = out.planes();
    for (index, plane) in planes.iter_mut().enumerate().take(format.plane_count()) {
        // The offset of the rectangle in the plane, in bytes and rows.
        let (left, top) = if index == 0 {
            (rect.x, rect.y)
        } else {
            let pairs = if format.is_semi_planar() { 2 } else { 1 };
            ((rect.x >> shift_x) * pairs, rect.y >> shift_y)
        };
        let left = left as usize * usize::from(format.bytes_per_sample());
        let (row, rows) = plane_size(&spec, index);
        for (y, out) in plane.data.chunks_mut(plane.stride).take(rows).enumerate() {
            let from = source.row(index, y + top as usize);
            out[..row].copy_from_slice(&from[left..][..row]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use moosicbox_video_pipeline_models::PixelFormat;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::frame::Frame;

    const RECT: CropRect = CropRect {
        x: 4,
        y: 2,
        width: 6,
        height: 8,
    };

    #[test]
    fn a_rectangle_is_cut_from_every_plane() {
        for format in [
            PixelFormat::Yuv420p,
            PixelFormat::Yuv422p10,
            PixelFormat::Yuv444p,
            PixelFormat::Nv12,
            PixelFormat::P010,
        ] {
            let (shift_x, shift_y) = format.chroma_shift();
            let value = |c: usize, x: usize, y: usize| u16::try_from(c * 80 + y * 5 + x).unwrap();
            let source = Frame::from_fn(FrameSpec::new(format, 16, 12).unwrap(), value);
            let spec = RECT.apply_to(source.spec()).unwrap();
            let mut out = Frame::new(spec);
            crop(&source.as_frame(), RECT, &mut out.as_frame_mut()).unwrap();
            let expected = Frame::from_fn(spec, |c, x, y| match c {
                0 => value(c, x + 4, y + 2),
                _ => value(c, x + (4 >> shift_x), y + (2 >> shift_y)),
            });
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn rectangles_that_do_not_fit_are_refused() {
        let spec = FrameSpec::new(PixelFormat::Yuv420p, 16, 12).unwrap();
        for rect in [
            CropRect { x: 12, ..RECT },
            CropRect { y: 6, ..RECT },
            CropRect { x: 3, ..RECT },
            CropRect { y: 1, ..RECT },
            CropRect { width: 0, ..RECT },
            CropRect {
                x: u32::MAX - 1,
                ..RECT
            },
        ] {
            assert!(rect.apply_to(&spec).is_err(), "{rect:?}");
        }
        // Without subsampling any start is fine.
        let spec = spec.with_format(PixelFormat::Yuv444p);
        assert!(CropRect { x: 3, y: 1, ..RECT }.apply_to(&spec).is_ok());
    }
}
