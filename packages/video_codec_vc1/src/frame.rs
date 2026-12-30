//! Decoded frames, and reading them as references.

/// Largest prediction, 16 samples, with the three more that bicubic filters need.
pub const PATCH: usize = 19;

/// One plane of a frame, with room for whole macroblocks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
    /// The size of the picture itself, beyond which its edge samples repeat.
    pub width: usize,
    pub height: usize,
}

impl Plane {
    fn new(width: usize, height: usize, stride: usize, lines: usize) -> Self {
        Self {
            data: vec![128; stride * lines],
            stride,
            width,
            height,
        }
    }
}

/// The three planes of a frame: luma, blue and red color difference.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frame {
    pub planes: [Plane; 3],
}

impl Frame {
    /// A frame with room for `columns` by `rows` macroblocks.
    pub fn new(width: usize, height: usize, columns: usize, rows: usize) -> Self {
        let chroma = Plane::new(width / 2, height / 2, columns * 8, rows * 8);
        Self {
            planes: [
                Plane::new(width, height, columns * 16, rows * 16),
                chroma.clone(),
                chroma,
            ],
        }
    }
}

/// Which lines of a frame a picture or prediction uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lines {
    All,
    Top,
    Bottom,
}

impl Lines {
    pub const fn field(bottom: bool) -> Self {
        if bottom { Self::Bottom } else { Self::Top }
    }

    /// The first line, and the step from line to line.
    pub const fn first_and_step(self) -> (usize, usize) {
        match self {
            Self::All => (0, 1),
            Self::Top => (0, 2),
            Self::Bottom => (1, 2),
        }
    }
}

/// A table that changes the brightness of a reference.
pub type Lut = [u8; 256];

/// A plane as motion compensation sees it.
#[derive(Clone, Copy)]
pub struct Reference<'a> {
    pub plane: &'a Plane,
    pub lines: Lines,
    /// The frame was coded in fields or as an interlaced frame, so that beyond its edges the
    /// last line of each field repeats, not the last line of the frame.
    pub interlaced: bool,
    /// Changes of brightness for even and odd lines of the frame.
    pub luts: [Option<&'a Lut>; 2],
}

impl<'a> Reference<'a> {
    /// The line of the frame that stands for `line`, which may lie outside.
    fn frame_line(&self, line: i32) -> usize {
        let (first, step) = self.lines.first_and_step();
        let line = line * step as i32 + first as i32;
        let height = self.plane.height as i32;
        if (0..height).contains(&line) {
            return line as usize;
        }
        if !self.interlaced || height < 2 {
            return line.clamp(0, height - 1) as usize;
        }
        let parity = line & 1;
        if line < 0 {
            parity as usize
        } else {
            (height - 1 - ((height - 1) & 1 ^ parity)) as usize
        }
    }

    /// The samples from `x` and `line` on, `width` by `height`, and their stride. They are
    /// copied into `patch` where they do not all stand in the plane as they are needed.
    #[inline]
    pub fn fetch<'p>(
        &self,
        x: i32,
        line: i32,
        (width, height): (usize, usize),
        patch: &'p mut [u8; PATCH * PATCH],
    ) -> (&'p [u8], usize)
    where
        'a: 'p,
    {
        let (first, step) = self.lines.first_and_step();
        let plane = self.plane;
        if x >= 0
            && line >= 0
            && x as usize + width <= plane.width
            && (line as usize + height - 1) * step + first < plane.height
            && self.luts == [None; 2]
        {
            let start = (line as usize * step + first) * plane.stride + x as usize;
            return (&plane.data[start..], plane.stride * step);
        }
        self.copy(x, line, (width, height), patch);
        (patch, PATCH)
    }

    #[cold]
    fn copy(
        &self,
        x: i32,
        line: i32,
        (width, height): (usize, usize),
        patch: &mut [u8; PATCH * PATCH],
    ) {
        let last = self.plane.width as i32 - 1;
        for (row, target) in patch
            .as_chunks_mut::<PATCH>()
            .0
            .iter_mut()
            .take(height)
            .enumerate()
        {
            let line = self.frame_line(line + row as i32);
            let source = &self.plane.data[line * self.plane.stride..][..self.plane.width];
            let target = &mut target[..width];
            if x >= 0 && x + width as i32 - 1 <= last {
                target.copy_from_slice(&source[x as usize..x as usize + width]);
            } else {
                for (column, sample) in target.iter_mut().enumerate() {
                    *sample = source[(x + column as i32).clamp(0, last) as usize];
                }
            }
            if let Some(lut) = self.luts[line & 1] {
                for sample in target {
                    *sample = lut[usize::from(*sample)];
                }
            }
        }
    }
}

/// The tables for a change of brightness, for luma and chroma (figure 67).
pub fn intensity_tables((scale, shift): (u8, u8)) -> [Lut; 2] {
    let (scale, shift) = (i32::from(scale), i32::from(shift));
    let (scale, offset) = if scale == 0 {
        let offset = 255 * 64 - shift * 2 * 64;
        (
            -64,
            if shift > 31 {
                offset + 128 * 64
            } else {
                offset
            },
        )
    } else {
        let offset = if shift > 31 { shift - 64 } else { shift };
        (scale + 32, offset * 64)
    };
    let clamp = |value: i32| (value >> 6).clamp(0, 255) as u8;
    [
        std::array::from_fn(|sample| clamp(scale * sample as i32 + offset + 32)),
        std::array::from_fn(|sample| clamp(scale * (sample as i32 - 128) + 128 * 64 + 32)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plane(width: usize, height: usize) -> Plane {
        Plane {
            data: (0..height)
                .flat_map(|line| (0..width).map(move |column| (line * 16 + column) as u8))
                .collect(),
            stride: width,
            width,
            height,
        }
    }

    fn sample(reference: &Reference<'_>, x: i32, line: i32) -> u8 {
        let mut patch = [0; PATCH * PATCH];
        reference.fetch(x, line, (1, 1), &mut patch).0[0]
    }

    #[test]
    fn edges_repeat_by_frame_or_by_field() {
        let plane = plane(4, 6);
        let mut reference = Reference {
            plane: &plane,
            lines: Lines::All,
            interlaced: false,
            luts: [None; 2],
        };
        assert_eq!(sample(&reference, 2, 3), 0x32);
        assert_eq!(sample(&reference, -5, -1), 0x00);
        assert_eq!(sample(&reference, 9, 7), 0x53);
        reference.interlaced = true;
        assert_eq!(sample(&reference, 0, -1), 0x10);
        assert_eq!(sample(&reference, 0, -2), 0x00);
        assert_eq!(sample(&reference, 0, 6), 0x40);
        assert_eq!(sample(&reference, 0, 7), 0x50);
        reference.lines = Lines::Bottom;
        assert_eq!(sample(&reference, 0, 1), 0x30);
        assert_eq!(sample(&reference, 0, -3), 0x10);
        assert_eq!(sample(&reference, 0, 3), 0x50);
    }

    #[test]
    fn neutral_and_inverting_intensity() {
        let [luma, chroma] = intensity_tables((32, 0));
        assert!((0..=255).all(|sample| luma[usize::from(sample)] == sample));
        assert!((0..=255).all(|sample| chroma[usize::from(sample)] == sample));
        let [luma, _] = intensity_tables((0, 0));
        assert_eq!((luma[0], luma[255]), (255, 0));
    }

    #[test]
    fn brightness_changes_by_field() {
        let plane = plane(4, 4);
        let lut = [7; 256];
        let reference = Reference {
            plane: &plane,
            lines: Lines::All,
            interlaced: true,
            luts: [None, Some(&lut)],
        };
        assert_eq!(sample(&reference, 0, 2), 0x20);
        assert_eq!(sample(&reference, 0, 3), 7);
    }
}
