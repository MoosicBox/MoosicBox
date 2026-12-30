//! Views of planar frames in plain byte buffers, and an owned frame.
//!
//! Filters read rows into `u16` samples at the format's own bit depth, whatever the memory
//! layout (8-bit, 16-bit little-endian, `P010`'s high bits, interleaved chroma), work on
//! those, and store rows back. Kernels therefore exist once, and their loops run over
//! plain slices the compiler vectorises.

use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat};

use crate::error::{FilterError, Result};

/// The luma size of `spec` in samples.
#[must_use]
pub(crate) const fn luma_size(spec: &FrameSpec) -> (usize, usize) {
    (spec.width.get() as usize, spec.height.get() as usize)
}

/// The size of each chroma component of `spec` in samples.
#[must_use]
pub(crate) const fn chroma_size(spec: &FrameSpec) -> (usize, usize) {
    let (shift_x, shift_y) = spec.format.chroma_shift();
    (
        spec.width.get().div_ceil(1 << shift_x) as usize,
        spec.height.get().div_ceil(1 << shift_y) as usize,
    )
}

/// The unpadded size of plane `plane` as `(bytes per row, rows)`.
pub(crate) fn plane_size(spec: &FrameSpec, plane: usize) -> (usize, usize) {
    let (width, height) = luma_size(spec);
    if plane == 0 {
        return (width * usize::from(spec.format.bytes_per_sample()), height);
    }
    if plane >= spec.format.plane_count() {
        return (0, 0);
    }
    let (width, height) = chroma_size(spec);
    let samples = if spec.format.is_semi_planar() {
        width * 2
    } else {
        width
    };
    (
        samples * usize::from(spec.format.bytes_per_sample()),
        height,
    )
}

fn check_plane(spec: &FrameSpec, plane: usize, len: usize, stride: usize) -> Result<()> {
    let (row, rows) = plane_size(spec, plane);
    if stride < row {
        return Err(FilterError::StrideTooShort { plane, row, stride });
    }
    // The last row needs no padding after it.
    let needed = stride
        .checked_mul(rows.saturating_sub(1))
        .and_then(|bytes| bytes.checked_add(row))
        .unwrap_or(usize::MAX);
    if len < needed {
        return Err(FilterError::PlaneTooSmall { plane, needed, len });
    }
    Ok(())
}

const fn check_count(spec: &FrameSpec, got: usize) -> Result<()> {
    if got == spec.format.plane_count() {
        Ok(())
    } else {
        Err(FilterError::PlaneCount {
            format: spec.format,
            got,
        })
    }
}

/// One plane to read: its bytes and the distance between rows.
#[derive(Debug, Clone, Copy)]
pub struct PlaneRef<'a> {
    /// The bytes, starting at the first row.
    pub data: &'a [u8],
    /// Bytes from one row to the next.
    pub stride: usize,
}

/// One plane to write: its bytes and the distance between rows.
#[derive(Debug)]
pub struct PlaneMut<'a> {
    /// The bytes, starting at the first row.
    pub data: &'a mut [u8],
    /// Bytes from one row to the next.
    pub stride: usize,
}

/// A frame to read.
#[derive(Debug, Clone, Copy)]
pub struct FrameRef<'a> {
    spec: FrameSpec,
    planes: [PlaneRef<'a>; 3],
}

impl<'a> FrameRef<'a> {
    /// A view of a frame of `spec` in `planes`.
    ///
    /// # Errors
    ///
    /// * [`FilterError::PlaneCount`] if the format has another number of planes
    /// * [`FilterError::StrideTooShort`] if a stride is shorter than its plane's rows
    /// * [`FilterError::PlaneTooSmall`] if a plane ends before its last row does
    pub fn new(spec: FrameSpec, planes: &[PlaneRef<'a>]) -> Result<Self> {
        check_count(&spec, planes.len())?;
        for (index, plane) in planes.iter().enumerate() {
            check_plane(&spec, index, plane.data.len(), plane.stride)?;
        }
        let empty = PlaneRef {
            data: &[],
            stride: 0,
        };
        Ok(Self {
            spec,
            planes: std::array::from_fn(|index| planes.get(index).copied().unwrap_or(empty)),
        })
    }

    /// The frame's shape.
    #[must_use]
    pub const fn spec(&self) -> &FrameSpec {
        &self.spec
    }

    /// The bytes of row `y` of plane `plane`, without padding.
    ///
    /// # Panics
    ///
    /// * If the plane or the row does not exist
    #[must_use]
    pub fn row(&self, plane: usize, y: usize) -> &'a [u8] {
        let (row, rows) = plane_size(&self.spec, plane);
        assert!(y < rows, "row {y} of a plane with {rows}");
        let PlaneRef { data, stride } = self.planes[plane];
        &data[y * stride..][..row]
    }

    pub(crate) fn load_luma(&self, y: usize, out: &mut [u16]) {
        load(self.spec.format, self.row(0, y), out);
    }

    pub(crate) fn load_chroma(&self, y: usize, u: &mut [u16], v: &mut [u16]) {
        match self.spec.format {
            PixelFormat::Nv12 => {
                for ((pair, u), v) in self.row(1, y).as_chunks::<2>().0.iter().zip(u).zip(v) {
                    *u = u16::from(pair[0]);
                    *v = u16::from(pair[1]);
                }
            }
            PixelFormat::P010 => {
                for ((pair, u), v) in self.row(1, y).as_chunks::<4>().0.iter().zip(u).zip(v) {
                    *u = u16::from_le_bytes([pair[0], pair[1]]) >> 6;
                    *v = u16::from_le_bytes([pair[2], pair[3]]) >> 6;
                }
            }
            format => {
                load(format, self.row(1, y), u);
                load(format, self.row(2, y), v);
            }
        }
    }

    /// Reads row `y` of component `component` (0 luma, 1 and 2 chroma).
    pub(crate) fn load_component(&self, component: usize, y: usize, out: &mut [u16]) {
        if component == 0 {
            return self.load_luma(y, out);
        }
        match self.spec.format {
            PixelFormat::Nv12 => {
                for (pair, out) in self.row(1, y).as_chunks::<2>().0.iter().zip(out) {
                    *out = u16::from(pair[component - 1]);
                }
            }
            PixelFormat::P010 => {
                let at = (component - 1) * 2;
                for (pair, out) in self.row(1, y).as_chunks::<4>().0.iter().zip(out) {
                    *out = u16::from_le_bytes([pair[at], pair[at + 1]]) >> 6;
                }
            }
            format => load(format, self.row(component, y), out),
        }
    }
}

/// A frame to write.
#[derive(Debug)]
pub struct FrameMut<'a> {
    spec: FrameSpec,
    planes: [PlaneMut<'a>; 3],
}

impl<'a> FrameMut<'a> {
    /// A view of a frame of `spec` in `planes`.
    ///
    /// # Errors
    ///
    /// * [`FilterError::PlaneCount`] if the format has another number of planes
    /// * [`FilterError::StrideTooShort`] if a stride is shorter than its plane's rows
    /// * [`FilterError::PlaneTooSmall`] if a plane ends before its last row does
    pub fn new(spec: FrameSpec, planes: impl IntoIterator<Item = PlaneMut<'a>>) -> Result<Self> {
        let mut slots = std::array::from_fn(|_| PlaneMut {
            data: &mut [],
            stride: 0,
        });
        let mut count = 0;
        for (index, plane) in planes.into_iter().enumerate() {
            count += 1;
            if index < spec.format.plane_count() {
                check_plane(&spec, index, plane.data.len(), plane.stride)?;
                slots[index] = plane;
            }
        }
        check_count(&spec, count)?;
        Ok(Self {
            spec,
            planes: slots,
        })
    }

    /// The frame's shape.
    #[must_use]
    pub const fn spec(&self) -> &FrameSpec {
        &self.spec
    }

    /// The same frame to read.
    #[must_use]
    pub fn as_frame(&self) -> FrameRef<'_> {
        FrameRef {
            spec: self.spec,
            planes: self.planes.each_ref().map(|plane| PlaneRef {
                data: &*plane.data,
                stride: plane.stride,
            }),
        }
    }

    pub(crate) fn planes(&mut self) -> (FrameSpec, [PlaneMut<'_>; 3]) {
        (
            self.spec,
            self.planes.each_mut().map(|plane| PlaneMut {
                data: &mut *plane.data,
                stride: plane.stride,
            }),
        )
    }

    pub(crate) fn store_luma(&mut self, y: usize, samples: &[u16]) {
        let PlaneMut { data, stride } = &mut self.planes[0];
        let row = plane_size(&self.spec, 0).0;
        store(self.spec.format, samples, &mut data[y * *stride..][..row]);
    }

    pub(crate) fn store_chroma(&mut self, y: usize, u: &[u16], v: &[u16]) {
        let format = self.spec.format;
        let row = plane_size(&self.spec, 1).0;
        let [_, first, second] = &mut self.planes;
        let first_row = &mut first.data[y * first.stride..][..row];
        if format.is_semi_planar() {
            store_pairs(format, u, v, first_row);
        } else {
            store(format, u, first_row);
            store(format, v, &mut second.data[y * second.stride..][..row]);
        }
    }

    /// Copies `source` in, row by row.
    ///
    /// # Errors
    ///
    /// * [`FilterError::Mismatch`] if the sizes or formats differ
    pub fn copy_from(&mut self, source: &FrameRef<'_>) -> Result<()> {
        same_shape(source.spec(), &self.spec)?;
        for index in 0..self.spec.format.plane_count() {
            let (row, rows) = plane_size(&self.spec, index);
            let plane = &mut self.planes[index];
            for (y, out) in plane.data.chunks_mut(plane.stride).take(rows).enumerate() {
                out[..row].copy_from_slice(source.row(index, y));
            }
        }
        Ok(())
    }
}

/// Checks that two frames have the same format and size (aspect and colour may differ).
///
/// # Errors
///
/// * [`FilterError::Mismatch`] if they do not
pub(crate) fn same_shape(expected: &FrameSpec, got: &FrameSpec) -> Result<()> {
    if expected.format == got.format && expected.width == got.width && expected.height == got.height
    {
        Ok(())
    } else {
        Err(FilterError::mismatch(expected, got))
    }
}

/// Reads a row of samples of a planar component (or `Nv12`/`P010` luma).
fn load(format: PixelFormat, bytes: &[u8], out: &mut [u16]) {
    match (format.bytes_per_sample(), format) {
        (1, _) => {
            for (out, &byte) in out.iter_mut().zip(bytes) {
                *out = u16::from(byte);
            }
        }
        (_, PixelFormat::P010) => {
            for (out, pair) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
                *out = u16::from_le_bytes([pair[0], pair[1]]) >> 6;
            }
        }
        _ => {
            // Bits above the format's depth are not samples; without them no arithmetic
            // downstream can leave its range.
            for (out, pair) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
                *out = u16::from_le_bytes([pair[0], pair[1]]) & 0x3ff;
            }
        }
    }
}

/// Writes a row of samples (already within the format's range).
#[allow(clippy::cast_possible_truncation)] // samples fit the format's depth
pub(crate) fn store(format: PixelFormat, samples: &[u16], bytes: &mut [u8]) {
    if format.bytes_per_sample() == 1 {
        for (byte, &sample) in bytes.iter_mut().zip(samples) {
            *byte = sample as u8;
        }
        return;
    }
    let shift = if format == PixelFormat::P010 { 6 } else { 0 };
    for (pair, &sample) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
        pair.copy_from_slice(&(sample << shift).to_le_bytes());
    }
}

/// Writes a row of interleaved chroma pairs.
#[allow(clippy::cast_possible_truncation)] // samples fit the format's depth
pub(crate) fn store_pairs(format: PixelFormat, u: &[u16], v: &[u16], bytes: &mut [u8]) {
    if format.bytes_per_sample() == 1 {
        for ((pair, &u), &v) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(u).zip(v) {
            pair[0] = u as u8;
            pair[1] = v as u8;
        }
        return;
    }
    for ((pair, &u), &v) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(u).zip(v) {
        pair[..2].copy_from_slice(&(u << 6).to_le_bytes());
        pair[2..].copy_from_slice(&(v << 6).to_le_bytes());
    }
}

/// A frame that owns its planes, tightly packed.
///
/// The pipeline runtime pools its own frames; this one is for callers without the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    spec: FrameSpec,
    planes: Vec<Vec<u8>>,
}

impl Frame {
    /// A frame of `spec` with every byte zero.
    #[must_use]
    pub fn new(spec: FrameSpec) -> Self {
        Self {
            spec,
            planes: (0..spec.format.plane_count())
                .map(|plane| {
                    let (row, rows) = plane_size(&spec, plane);
                    vec![0; row * rows]
                })
                .collect(),
        }
    }

    /// A frame whose samples are `sample(component, x, y)`, with component 0 luma, 1 U and
    /// 2 V, at the format's bit depth. Values above the depth are clamped.
    #[must_use]
    pub fn from_fn(spec: FrameSpec, mut sample: impl FnMut(usize, usize, usize) -> u16) -> Self {
        let max = max_sample(spec.format);
        let mut frame = Self::new(spec);
        let format = spec.format;
        for (index, plane) in frame.planes.iter_mut().enumerate() {
            let (row, _) = plane_size(&spec, index);
            let width = if index == 0 {
                luma_size(&spec).0
            } else {
                chroma_size(&spec).0
            };
            for (y, bytes) in plane.chunks_exact_mut(row).enumerate() {
                let mut component = |component| {
                    (0..width)
                        .map(|x| sample(component, x, y).min(max))
                        .collect::<Vec<_>>()
                };
                if index == 1 && format.is_semi_planar() {
                    let (u, v) = (component(1), component(2));
                    store_pairs(format, &u, &v, bytes);
                } else {
                    store(format, &component(index), bytes);
                }
            }
        }
        frame
    }

    /// The frame's shape.
    #[must_use]
    pub const fn spec(&self) -> &FrameSpec {
        &self.spec
    }

    /// The frame to read.
    #[must_use]
    pub fn as_frame(&self) -> FrameRef<'_> {
        let mut planes = [PlaneRef {
            data: &[],
            stride: 0,
        }; 3];
        for (index, (slot, data)) in planes.iter_mut().zip(&self.planes).enumerate() {
            *slot = PlaneRef {
                data,
                stride: plane_size(&self.spec, index).0,
            };
        }
        FrameRef {
            spec: self.spec,
            planes,
        }
    }

    /// The frame to write.
    #[must_use]
    pub fn as_frame_mut(&mut self) -> FrameMut<'_> {
        let mut planes = std::array::from_fn(|_| PlaneMut {
            data: &mut [],
            stride: 0,
        });
        for (index, (slot, data)) in planes.iter_mut().zip(&mut self.planes).enumerate() {
            *slot = PlaneMut {
                data,
                stride: plane_size(&self.spec, index).0,
            };
        }
        FrameMut {
            spec: self.spec,
            planes,
        }
    }

    /// The samples of a component (0 luma, 1 U, 2 V), row after row.
    ///
    /// # Panics
    ///
    /// * If `component` is above 2
    #[must_use]
    pub fn component(&self, component: usize) -> Vec<u16> {
        assert!(component < 3, "a frame has three components");
        let (width, height) = if component == 0 {
            luma_size(&self.spec)
        } else {
            chroma_size(&self.spec)
        };
        let mut samples = vec![0; width * height];
        for (y, row) in samples.chunks_exact_mut(width).enumerate() {
            self.as_frame().load_component(component, y, row);
        }
        samples
    }
}

/// The largest sample value of `format`.
#[must_use]
pub(crate) const fn max_sample(format: PixelFormat) -> u16 {
    (1 << format.bit_depth()) - 1
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const FORMATS: [PixelFormat; 8] = [
        PixelFormat::Yuv420p,
        PixelFormat::Yuv422p,
        PixelFormat::Yuv444p,
        PixelFormat::Nv12,
        PixelFormat::Yuv420p10,
        PixelFormat::Yuv422p10,
        PixelFormat::Yuv444p10,
        PixelFormat::P010,
    ];

    #[test]
    fn samples_survive_every_layout_and_odd_sizes() {
        for format in FORMATS {
            let spec = FrameSpec::new(format, 7, 5).unwrap();
            let value = |c: usize, x: usize, y: usize| u16::try_from(c * 60 + y * 10 + x).unwrap();
            let frame = Frame::from_fn(spec, value);
            let (width, height) = chroma_size(&spec);
            for c in 0..3 {
                let (width, height) = if c == 0 { (7, 5) } else { (width, height) };
                let expected = (0..height)
                    .flat_map(|y| (0..width).map(move |x| value(c, x, y)))
                    .collect::<Vec<_>>();
                assert_eq!(frame.component(c), expected, "{format:?} component {c}");
            }
            let mut copy = Frame::new(spec);
            copy.as_frame_mut().copy_from(&frame.as_frame()).unwrap();
            assert_eq!(copy, frame);
        }
    }

    #[test]
    fn p010_keeps_samples_in_the_high_bits() {
        let spec = FrameSpec::new(PixelFormat::P010, 2, 2).unwrap();
        let frame = Frame::from_fn(spec, |_, _, _| 0x3ff);
        assert_eq!(frame.as_frame().row(0, 0), [0xc0, 0xff, 0xc0, 0xff]);
    }

    #[test]
    fn views_refuse_buffers_that_do_not_fit() {
        let spec = FrameSpec::new(PixelFormat::Yuv420p, 4, 4).unwrap();
        let data = [0; 16];
        let plane = |len: usize, stride| PlaneRef {
            data: &data[..len],
            stride,
        };
        assert!(FrameRef::new(spec, &[plane(16, 4), plane(4, 2), plane(4, 2)]).is_ok());
        // The last row's padding may be missing.
        assert!(FrameRef::new(spec, &[plane(16, 4), plane(5, 3), plane(4, 2)]).is_ok());
        assert_eq!(
            FrameRef::new(spec, &[plane(16, 4), plane(4, 2)]).unwrap_err(),
            FilterError::PlaneCount {
                format: PixelFormat::Yuv420p,
                got: 2
            }
        );
        assert_eq!(
            FrameRef::new(spec, &[plane(16, 3), plane(4, 2), plane(4, 2)]).unwrap_err(),
            FilterError::StrideTooShort {
                plane: 0,
                row: 4,
                stride: 3
            }
        );
        assert_eq!(
            FrameRef::new(spec, &[plane(16, 4), plane(4, 2), plane(3, 2)]).unwrap_err(),
            FilterError::PlaneTooSmall {
                plane: 2,
                needed: 4,
                len: 3
            }
        );
        assert!(FrameRef::new(spec, &[plane(16, usize::MAX), plane(4, 2), plane(4, 2)]).is_err());
    }

    #[test]
    fn copying_refuses_another_shape() {
        let small = Frame::new(FrameSpec::new(PixelFormat::Yuv420p, 4, 4).unwrap());
        let mut large = Frame::new(FrameSpec::new(PixelFormat::Yuv420p, 8, 4).unwrap());
        assert!(large.as_frame_mut().copy_from(&small.as_frame()).is_err());
    }
}
