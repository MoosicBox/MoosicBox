//! The frames encoders are given.

use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat, Timestamp};

use crate::EncodeError;

/// One plane of a picture: rows of samples `stride` bytes apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plane<'a> {
    /// The bytes, the last row at least as long as the picture is wide.
    pub data: &'a [u8],
    /// The bytes from one row to the next.
    pub stride: usize,
}

/// A picture to encode, borrowed from its owner.
#[derive(Debug, Clone, Copy)]
pub struct InputFrame<'a> {
    spec: FrameSpec,
    planes: [Plane<'a>; 3],
    pts: Timestamp,
    duration: Timestamp,
}

/// Bits a 10-bit sample is moved up by in the P010 layout.
const P010_SHIFT: u32 = 6;

impl<'a> InputFrame<'a> {
    /// A picture of shape `spec` shown at `pts` for `duration`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Frame`] if there are not as many planes as the format has, or one is
    ///   too short or its stride narrower than a row
    pub fn new(
        spec: FrameSpec,
        planes: &[Plane<'a>],
        pts: Timestamp,
        duration: Timestamp,
    ) -> Result<Self, EncodeError> {
        if planes.len() != spec.format.plane_count() {
            return Err(EncodeError::Frame(format!(
                "{} planes for {:?}",
                planes.len(),
                spec.format
            )));
        }
        let mut held = [Plane {
            data: &[],
            stride: 1,
        }; 3];
        for (index, plane) in planes.iter().enumerate() {
            let (row, rows) = size(&spec, index);
            let fits = plane.stride >= row
                && rows
                    .checked_sub(1)
                    .and_then(|rows| rows.checked_mul(plane.stride))
                    .and_then(|bytes| bytes.checked_add(row))
                    .is_some_and(|bytes| plane.data.len() >= bytes);
            if !fits {
                return Err(EncodeError::Frame(format!(
                    "plane {index} holds {} bytes in rows of {}, less than {rows} rows of {row}",
                    plane.data.len(),
                    plane.stride
                )));
            }
            held[index] = *plane;
        }
        Ok(Self {
            spec,
            planes: held,
            pts,
            duration,
        })
    }

    /// The picture's shape.
    #[must_use]
    pub const fn spec(&self) -> &FrameSpec {
        &self.spec
    }

    /// When it is shown.
    #[must_use]
    pub const fn pts(&self) -> Timestamp {
        self.pts
    }

    /// How long it is shown.
    #[must_use]
    pub const fn duration(&self) -> Timestamp {
        self.duration
    }

    /// Checks that the picture has the format and size the encoder was opened with.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Frame`] if it has not
    pub fn expect(&self, spec: &FrameSpec) -> Result<(), EncodeError> {
        let shape = |spec: &FrameSpec| (spec.format, spec.width, spec.height);
        if shape(&self.spec) == shape(spec) {
            return Ok(());
        }
        Err(EncodeError::Frame(format!(
            "{:?} {}x{} for an encoder of {:?} {}x{}",
            self.spec.format,
            self.spec.width,
            self.spec.height,
            spec.format,
            spec.width,
            spec.height
        )))
    }

    /// The rows of plane `index` without padding.
    fn rows(&self, index: usize) -> impl Iterator<Item = &'a [u8]> + use<'a> {
        let (row, rows) = size(&self.spec, index);
        self.planes[index]
            .data
            .chunks(self.planes[index].stride)
            .take(rows)
            .map(move |line| &line[..row])
    }

    /// Copies the picture as planes Y, U and V without padding, replacing what `out` held.
    /// Semi-planar input is taken apart; P010 becomes 10-bit samples in the low bits.
    pub fn copy_planar(&self, out: &mut [Vec<u8>; 3]) {
        out.iter_mut().for_each(Vec::clear);
        let [luma, first, second] = out;
        match self.spec.format {
            PixelFormat::Nv12 => {
                self.rows(0).for_each(|row| luma.extend_from_slice(row));
                for pair in self.rows(1).flat_map(|row| row.as_chunks::<2>().0) {
                    first.push(pair[0]);
                    second.push(pair[1]);
                }
            }
            PixelFormat::P010 => {
                let low =
                    |sample: [u8; 2]| (u16::from_le_bytes(sample) >> P010_SHIFT).to_le_bytes();
                for sample in self.rows(0).flat_map(|row| row.as_chunks::<2>().0) {
                    luma.extend_from_slice(&low(*sample));
                }
                for pair in self.rows(1).flat_map(|row| row.as_chunks::<4>().0) {
                    first.extend_from_slice(&low([pair[0], pair[1]]));
                    second.extend_from_slice(&low([pair[2], pair[3]]));
                }
            }
            _ => {
                for (index, plane) in [luma, first, second].into_iter().enumerate() {
                    self.rows(index)
                        .for_each(|row| plane.extend_from_slice(row));
                }
            }
        }
    }

    /// Copies a 4:2:0 picture as NV12 (8 bits) or P010 (10 bits), the forms hardware takes:
    /// Y into `luma` and interleaved U/V into `chroma`, rows `luma_pitch` and `chroma_pitch`
    /// bytes apart. Bytes between rows are left alone.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Frame`] if the picture is not 4:2:0 or a target is too small
    pub fn copy_semi_planar(
        &self,
        luma: &mut [u8],
        luma_pitch: usize,
        chroma: &mut [u8],
        chroma_pitch: usize,
    ) -> Result<(), EncodeError> {
        if self.spec.format.chroma_shift() != (1, 1) {
            return Err(EncodeError::Frame(format!(
                "{:?} is not 4:2:0",
                self.spec.format
            )));
        }
        let (row, rows) = size(&self.spec, 0);
        // A row of U/V pairs is as wide as a row of Y, rounded up to whole pairs.
        let pair = 2 * usize::from(self.spec.format.bytes_per_sample());
        let chroma_row = row.next_multiple_of(pair);
        let chroma_rows = rows.div_ceil(2);
        for (target, pitch, row, rows) in [
            (&*luma, luma_pitch, row, rows),
            (&*chroma, chroma_pitch, chroma_row, chroma_rows),
        ] {
            if pitch < row || target.len() < pitch * (rows - 1) + row {
                return Err(EncodeError::Frame(format!(
                    "{} bytes in rows of {pitch} do not hold {rows} rows of {row}",
                    target.len()
                )));
            }
        }
        let luma_rows = luma.chunks_mut(luma_pitch).zip(self.rows(0));
        let chroma_targets = chroma.chunks_mut(chroma_pitch);
        match self.spec.format {
            PixelFormat::Nv12 | PixelFormat::P010 => {
                luma_rows.for_each(|(out, line)| out[..row].copy_from_slice(line));
                for (out, line) in chroma_targets.zip(self.rows(1)) {
                    out[..line.len()].copy_from_slice(line);
                }
            }
            PixelFormat::Yuv420p => {
                luma_rows.for_each(|(out, line)| out[..row].copy_from_slice(line));
                for (out, (first, second)) in chroma_targets.zip(self.rows(1).zip(self.rows(2))) {
                    for (pair, (u, v)) in out
                        .as_chunks_mut()
                        .0
                        .iter_mut()
                        .zip(first.iter().zip(second))
                    {
                        *pair = [*u, *v];
                    }
                }
            }
            _ => {
                let high =
                    |sample: &[u8; 2]| (u16::from_le_bytes(*sample) << P010_SHIFT).to_le_bytes();
                for (out, line) in luma_rows {
                    for (out, sample) in out.as_chunks_mut().0.iter_mut().zip(line.as_chunks().0) {
                        *out = high(sample);
                    }
                }
                for (out, (first, second)) in chroma_targets.zip(self.rows(1).zip(self.rows(2))) {
                    let samples = first.as_chunks().0.iter().zip(second.as_chunks().0);
                    for (pair, (u, v)) in out.as_chunks_mut().0.iter_mut().zip(samples) {
                        let ([a, b], [c, d]) = (high(u), high(v));
                        *pair = [a, b, c, d];
                    }
                }
            }
        }
        Ok(())
    }
}

/// Bytes per row and rows of plane `index`.
fn size(spec: &FrameSpec, index: usize) -> (usize, usize) {
    spec.plane_size(index)
        .map_or((0, 0), |(row, rows)| (row as usize, rows as usize))
}

#[cfg(test)]
mod tests {
    use moosicbox_video_pipeline_models::Rational;
    use pretty_assertions::assert_eq;

    use super::*;

    const TIME: Timestamp = Timestamp::zero(Rational::MPEG_CLOCK);

    fn spec(format: PixelFormat) -> FrameSpec {
        FrameSpec::new(format, 4, 2).unwrap()
    }

    fn frame<'a>(format: PixelFormat, planes: &[(&'a [u8], usize)]) -> InputFrame<'a> {
        let planes: Vec<_> = planes
            .iter()
            .map(|&(data, stride)| Plane { data, stride })
            .collect();
        InputFrame::new(spec(format), &planes, TIME, TIME).unwrap()
    }

    fn planar(frame: &InputFrame<'_>) -> [Vec<u8>; 3] {
        let mut out = [vec![9], vec![9], vec![9]];
        frame.copy_planar(&mut out);
        out
    }

    #[test]
    fn padding_is_dropped_and_layouts_convert_both_ways() {
        let three = frame(
            PixelFormat::Yuv420p,
            &[
                (&[1, 2, 3, 4, 0, 5, 6, 7, 8], 5),
                (&[10, 11], 2),
                (&[20, 21], 2),
            ],
        );
        let expected = [vec![1, 2, 3, 4, 5, 6, 7, 8], vec![10, 11], vec![20, 21]];
        assert_eq!(planar(&three), expected);
        let (mut luma, mut chroma) = ([0; 12], [0; 6]);
        three
            .copy_semi_planar(&mut luma, 6, &mut chroma, 6)
            .unwrap();
        assert_eq!(luma, [1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0]);
        assert_eq!(chroma, [10, 20, 11, 21, 0, 0]);
        let two = frame(PixelFormat::Nv12, &[(&luma, 6), (&chroma, 6)]);
        assert_eq!(planar(&two), expected);
        let mut again = [0; 4];
        two.copy_semi_planar(&mut [0; 8], 4, &mut again, 4).unwrap();
        assert_eq!(again, chroma[..4]);
    }

    #[test]
    fn ten_bit_samples_move_between_low_and_high_bits() {
        let bytes =
            |samples: &[u16]| -> Vec<u8> { samples.iter().flat_map(|s| s.to_le_bytes()).collect() };
        let (y, u, v) = (
            bytes(&[1, 2, 3, 1_023, 5, 6, 7, 8]),
            bytes(&[512, 1]),
            bytes(&[2, 1_023]),
        );
        let three = frame(PixelFormat::Yuv420p10, &[(&y, 8), (&u, 4), (&v, 4)]);
        let (mut luma, mut chroma) = ([0; 16], [0; 8]);
        three
            .copy_semi_planar(&mut luma, 8, &mut chroma, 8)
            .unwrap();
        assert_eq!(luma[6..8], 0xFFC0_u16.to_le_bytes());
        assert_eq!(
            chroma.to_vec(),
            bytes(&[512 << 6, 2 << 6, 1 << 6, 1_023 << 6])
        );
        let two = frame(PixelFormat::P010, &[(&luma, 8), (&chroma, 8)]);
        assert_eq!(planar(&two), [y, u, v]);
    }

    #[test]
    fn planes_that_do_not_fit_are_refused() {
        let new = |planes: &[Plane<'_>]| {
            InputFrame::new(spec(PixelFormat::Yuv420p), planes, TIME, TIME).map(|_| ())
        };
        let plane = |data, stride| Plane { data, stride };
        let (y, c) = (plane(&[0; 8], 4), plane(&[0; 2], 2));
        assert_eq!(new(&[y, c, c]), Ok(()));
        assert!(matches!(new(&[y, c]), Err(EncodeError::Frame(_))));
        assert!(matches!(
            new(&[plane(&[0; 7], 4), c, c]),
            Err(EncodeError::Frame(_))
        ));
        assert!(matches!(
            new(&[plane(&[0; 8], 3), c, c]),
            Err(EncodeError::Frame(_))
        ));
    }

    #[test]
    fn targets_that_do_not_fit_are_refused() {
        let frame = frame(
            PixelFormat::Yuv420p,
            &[(&[0; 8], 4), (&[0; 2], 2), (&[0; 2], 2)],
        );
        assert!(
            frame
                .copy_semi_planar(&mut [0; 7], 4, &mut [0; 4], 4)
                .is_err()
        );
        assert!(
            frame
                .copy_semi_planar(&mut [0; 8], 4, &mut [0; 3], 4)
                .is_err()
        );
        assert!(
            frame
                .copy_semi_planar(&mut [0; 8], 3, &mut [0; 4], 4)
                .is_err()
        );
        let full = [0; 8];
        let full = InputFrame::new(
            spec(PixelFormat::Yuv444p),
            &[Plane {
                data: &full,
                stride: 4,
            }; 3],
            TIME,
            TIME,
        )
        .unwrap();
        assert!(
            full.copy_semi_planar(&mut [0; 8], 4, &mut [0; 8], 4)
                .is_err()
        );
    }

    #[test]
    fn a_frame_of_another_shape_is_refused() {
        let frame = frame(PixelFormat::Nv12, &[(&[0; 8], 4), (&[0; 4], 4)]);
        assert_eq!(frame.expect(&spec(PixelFormat::Nv12)), Ok(()));
        assert!(matches!(
            frame.expect(&spec(PixelFormat::Yuv420p)),
            Err(EncodeError::Frame(_))
        ));
    }
}
