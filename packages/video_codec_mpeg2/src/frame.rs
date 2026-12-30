//! Decoded pictures and the buffers they live in.

use moosicbox_video_pipeline_models::{FieldInfo, FrameSpec, PixelFormat, Timestamp};
use switchy_thread::sync::Arc;

use crate::headers::PictureType;

/// Three 8-bit planes (Y, Cb, Cr), each padded to whole macroblocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanarBuffer {
    format: PixelFormat,
    planes: [Vec<u8>; 3],
    strides: [usize; 3],
    /// The luma plane's padded height.
    height: usize,
}

impl PlanarBuffer {
    pub(crate) fn new(format: PixelFormat, mb_width: usize, mb_height: usize) -> Self {
        let (shift_x, shift_y) = format.chroma_shift();
        let (width, height) = (mb_width * 16, mb_height * 16);
        let chroma_stride = width >> shift_x;
        let chroma_size = chroma_stride * (height >> shift_y);
        Self {
            format,
            planes: [
                vec![0; width * height],
                vec![0; chroma_size],
                vec![0; chroma_size],
            ],
            strides: [width, chroma_stride, chroma_stride],
            height,
        }
    }

    pub(crate) fn matches(&self, format: PixelFormat, mb_width: usize, mb_height: usize) -> bool {
        self.format == format && self.strides[0] == mb_width * 16 && self.height == mb_height * 16
    }

    pub(crate) const fn planes_mut(&mut self) -> &mut [Vec<u8>; 3] {
        &mut self.planes
    }

    /// The bytes of plane `plane` (0 Y, 1 Cb, 2 Cr), rows [`Self::stride`] apart, or an empty
    /// slice when there is no such plane.
    #[must_use]
    pub fn plane(&self, plane: usize) -> &[u8] {
        self.planes.get(plane).map_or(&[], Vec::as_slice)
    }

    /// The distance between the rows of plane `plane` in bytes, 0 when there is no such plane.
    #[must_use]
    pub fn stride(&self, plane: usize) -> usize {
        self.strides.get(plane).copied().unwrap_or(0)
    }
}

/// One decoded frame, in display order.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    /// The frame's shape: format, visible size, sample aspect, and colour.
    pub spec: FrameSpec,
    /// Its field structure. A frame that is progressive but part of 3:2 pulldown is
    /// [`FieldOrder::Progressive`](moosicbox_video_pipeline_models::FieldOrder) with
    /// `repeat_first_field` set.
    pub field: FieldInfo,
    /// When it is shown: the timestamp given with its data, or, without one, the previous
    /// frame's plus its duration. `None` until the first timestamp.
    pub pts: Option<Timestamp>,
    /// How long it is shown, exactly: ticks of one field period.
    pub duration: Timestamp,
    /// How it was coded; for two field pictures, the first.
    pub picture_type: PictureType,
    /// Whether the top field is shown first. Meaningful for progressive frames too, when they
    /// are pulled down.
    pub top_field_first: bool,
    /// The stream's `progressive_frame`: both fields are from one instant.
    pub progressive_frame: bool,
    /// The picture's place in its group, as coded.
    pub temporal_reference: u16,
    /// How many macroblocks were missing or damaged and are filled in from the previous
    /// reference frame.
    pub damaged_macroblocks: u32,
    /// The samples. The decoder may still predict from them, so they are shared.
    pub buffer: Arc<PlanarBuffer>,
}

impl DecodedFrame {
    /// The visible rows of plane `plane`, without padding; none when there is no such plane.
    pub fn rows(&self, plane: usize) -> impl Iterator<Item = &[u8]> {
        let (width, height) = self.spec.plane_size(plane).unwrap_or((0, 0));
        self.buffer
            .plane(plane)
            .chunks_exact(self.buffer.stride(plane).max(1))
            .take(height as usize)
            .map(move |row| &row[..width as usize])
    }

    /// The visible samples of all planes, one after the other, without padding (the layout of
    /// a raw `.yuv` file).
    #[must_use]
    pub fn to_packed(&self) -> Vec<u8> {
        (0..3)
            .flat_map(|plane| self.rows(plane))
            .flatten()
            .copied()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moosicbox_video_pipeline_models::Rational;
    use pretty_assertions::assert_eq;

    #[test]
    fn rows_leave_the_padding_out() {
        let mut buffer = PlanarBuffer::new(PixelFormat::Yuv420p, 2, 1);
        assert_eq!(
            (buffer.stride(0), buffer.stride(1), buffer.stride(3)),
            (32, 16, 0)
        );
        assert!(buffer.matches(PixelFormat::Yuv420p, 2, 1));
        assert!(!buffer.matches(PixelFormat::Yuv422p, 2, 1));
        for (plane, bytes) in buffer.planes_mut().iter_mut().enumerate() {
            bytes.fill(u8::try_from(plane).unwrap() + 1);
        }
        let frame = DecodedFrame {
            spec: FrameSpec::new(PixelFormat::Yuv420p, 17, 5).unwrap(),
            field: FieldInfo::PROGRESSIVE,
            pts: None,
            duration: Timestamp::new(2, Rational::ONE),
            picture_type: PictureType::I,
            top_field_first: true,
            progressive_frame: true,
            temporal_reference: 0,
            damaged_macroblocks: 0,
            buffer: Arc::new(buffer),
        };
        assert_eq!(frame.rows(0).count(), 5);
        assert!(frame.rows(0).all(|row| row == [1; 17]));
        assert_eq!(frame.rows(2).map(<[u8]>::len).collect::<Vec<_>>(), [9; 3]);
        assert_eq!(frame.rows(3).count(), 0);
        assert_eq!(frame.to_packed().len(), 17 * 5 + 2 * 9 * 3);
    }
}
