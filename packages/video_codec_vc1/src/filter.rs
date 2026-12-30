//! Overlap smoothing and deblocking (SMPTE ST 421, 8.5, 8.6, 10.9 and 10.10).

use std::ops::Range;

use crate::{
    frame::{Frame, Lines, Plane},
    grid::{Grid, Macroblock},
    picture::{Coding, Kind},
};

/// Inverse transformed intra blocks before they are smoothed and turned into samples.
#[derive(Debug, Clone, Default)]
pub struct Residual {
    planes: [Vec<i16>; 3],
    /// The columns of macroblocks.
    columns: usize,
}

/// The size of a macroblock in plane `plane`.
pub const fn macroblock_size(plane: usize) -> usize {
    if plane == 0 { 16 } else { 8 }
}

impl Residual {
    pub fn new(columns: usize, rows: usize) -> Self {
        let plane = |size: usize| vec![0; columns * rows * size * size];
        Self {
            planes: [plane(16), plane(8), plane(8)],
            columns,
        }
    }

    /// A plane and its stride.
    pub fn plane_mut(&mut self, plane: usize) -> (&mut [i16], usize) {
        (
            &mut self.planes[plane],
            self.columns * macroblock_size(plane),
        )
    }

    /// Smooths the intra blocks of `rows`, which are one slice, and writes them to `frame`.
    pub fn finish(
        &mut self,
        grid: &Grid,
        rows: Range<usize>,
        coding: Coding,
        frame: &mut Frame,
        lines: Lines,
    ) {
        for (plane, target) in frame.planes.iter_mut().enumerate() {
            self.smooth_vertical_edges(plane, grid, rows.clone());
            if coding != Coding::InterlacedFrame {
                self.smooth_horizontal_edges(plane, grid, rows.clone());
            }
            self.write(plane, grid, rows.clone(), target, lines);
        }
    }

    fn smooth_vertical_edges(&mut self, plane: usize, grid: &Grid, rows: Range<usize>) {
        let blocks = if plane == 0 { 2 } else { 1 };
        let (data, stride) = self.plane_mut(plane);
        for row in rows.start * blocks..rows.end * blocks {
            for column in 1..grid.columns * blocks {
                if !(smooth(grid, plane, column - 1, row) && smooth(grid, plane, column, row)) {
                    continue;
                }
                for line in 0..8 {
                    let at = (row * 8 + line) * stride + column * 8 - 2;
                    let four = &mut data[at..at + 4];
                    let smoothed = overlap([four[0], four[1], four[2], four[3]], line);
                    four.copy_from_slice(&smoothed);
                }
            }
        }
    }

    fn smooth_horizontal_edges(&mut self, plane: usize, grid: &Grid, rows: Range<usize>) {
        let blocks = if plane == 0 { 2 } else { 1 };
        let (data, stride) = self.plane_mut(plane);
        for row in rows.start * blocks + 1..rows.end * blocks {
            for column in 0..grid.columns * blocks {
                if !(smooth(grid, plane, column, row - 1) && smooth(grid, plane, column, row)) {
                    continue;
                }
                for index in 0..8 {
                    let at = (row * 8 - 2) * stride + column * 8 + index;
                    let places = [at, at + stride, at + 2 * stride, at + 3 * stride];
                    let smoothed = overlap(places.map(|place| data[place]), index);
                    for (place, value) in places.into_iter().zip(smoothed) {
                        data[place] = value;
                    }
                }
            }
        }
    }

    fn write(
        &self,
        plane: usize,
        grid: &Grid,
        rows: Range<usize>,
        target: &mut Plane,
        lines: Lines,
    ) {
        let blocks = if plane == 0 { 2 } else { 1 };
        let (first, step) = lines.first_and_step();
        let stride = self.columns * macroblock_size(plane);
        for row in rows.start * blocks..rows.end * blocks {
            for column in 0..grid.columns * blocks {
                if !intra(grid, plane, column, row).0 {
                    continue;
                }
                for line in row * 8..row * 8 + 8 {
                    let source = &self.planes[plane][line * stride + column * 8..][..8];
                    let at = (line * step + first) * target.stride + column * 8;
                    for (sample, &value) in target.data[at..at + 8].iter_mut().zip(source) {
                        *sample = (value + 128).clamp(0, 255) as u8;
                    }
                }
            }
        }
    }
}

/// Whether a block, counted in blocks of the plane, is intra, and its macroblock.
fn intra(grid: &Grid, plane: usize, column: usize, row: usize) -> (bool, &Macroblock) {
    let (at, block) = if plane == 0 {
        (
            row / 2 * grid.columns + column / 2,
            row % 2 * 2 + column % 2,
        )
    } else {
        (row * grid.columns + column, plane + 3)
    };
    let macroblock = &grid.macroblocks[at];
    (macroblock.intra >> block & 1 != 0, macroblock)
}

fn smooth(grid: &Grid, plane: usize, column: usize, row: usize) -> bool {
    let (intra, macroblock) = intra(grid, plane, column, row);
    intra && macroblock.smooth
}

/// Smooths two values on each side of an edge; the rounding alternates along the edge.
fn overlap(values: [i16; 4], index: usize) -> [i16; 4] {
    let [a, b, c, d] = values.map(i32::from);
    let (r0, r1) = if index.is_multiple_of(2) {
        (4, 3)
    } else {
        (3, 4)
    };
    [
        7 * a + d + r0,
        -a + 7 * b + c + d + r1,
        a + b + 7 * c - d + r0,
        a + 7 * d + r1,
    ]
    .map(|sum| (sum >> 3) as i16)
}

/// A plane as the deblocking filter sees it: the lines of a picture, frame or field.
struct Edges<'a> {
    data: &'a mut [u8],
    /// From line to line of the picture.
    stride: usize,
    strength: i32,
}

impl Edges<'_> {
    /// Filters four sample pairs along an edge. `at` is the first sample after the edge,
    /// `across` the step over the edge and `along` the one to the next pair.
    fn segment(&mut self, at: usize, across: usize, along: usize) {
        let start = at - 4 * across;
        let Some(window) = self.data.get_mut(start..=at + 3 * across + 3 * along) else {
            return;
        };
        if deblock(window, 2 * along, across, self.strength) {
            deblock(window, 0, across, self.strength);
            deblock(window, along, across, self.strength);
            deblock(window, 3 * along, across, self.strength);
        }
    }

    /// The edge above line `y`, from column `x` on.
    fn horizontal(&mut self, x: usize, y: usize) {
        self.segment(y * self.stride + x, self.stride, 1);
    }

    /// The edge before column `x`, from line `y` on.
    fn vertical(&mut self, x: usize, y: usize) {
        self.segment(y * self.stride + x, 1, self.stride);
    }

    /// Interlaced frames: the edge above line `y`, among lines of its field.
    fn horizontal_by_field(&mut self, x: usize, y: usize) {
        self.segment(y * self.stride + x, 2 * self.stride, 1);
    }

    fn vertical_by_field(&mut self, x: usize, y: usize) {
        self.segment(y * self.stride + x, 1, 2 * self.stride);
    }
}

/// Figures 82 and 83: filters the pair in the middle of eight samples, and says whether the
/// others of its segment are to be filtered too.
#[inline]
fn deblock(window: &mut [u8], at: usize, across: usize, strength: i32) -> bool {
    let p = |index: usize| i32::from(window[at + (index - 1) * across]);
    let (p4, p5) = (p(4), p(5));
    let a0 = (2 * (p(3) - p(6)) - 5 * (p4 - p5) + 4) >> 3;
    if a0.abs() >= strength {
        return false;
    }
    let clip = (p4 - p5) / 2;
    if clip == 0 {
        return false;
    }
    let a1 = (2 * (p(1) - p4) - 5 * (p(2) - p(3)) + 4) >> 3;
    let a2 = (2 * (p5 - p(8)) - 5 * (p(6) - p(7)) + 4) >> 3;
    let a3 = a1.abs().min(a2.abs());
    if a3 >= a0.abs() {
        return false;
    }
    let d = 5 * (a0.signum() * a3 - a0) / 8;
    let d = if clip > 0 {
        d.clamp(0, clip)
    } else {
        d.clamp(clip, 0)
    };
    window[at + 3 * across] = (p4 - d) as u8;
    window[at + 4 * across] = (p5 + d) as u8;
    true
}

/// Which sub-block edges of 8x4, 4x8 and 4x4 transforms are inside a block.
const fn splits(transform: u8) -> (bool, bool) {
    (transform & 1 != 0, transform & 2 != 0)
}

/// Deblocks the macroblocks of `rows`, which are one slice.
pub fn deblock_slice(
    frame: &mut Frame,
    lines: Lines,
    grid: &Grid,
    rows: Range<usize>,
    (kind, coding): (Kind, Coding),
    strength: u32,
) {
    let (first, step) = lines.first_and_step();
    for (index, plane) in frame.planes.iter_mut().enumerate() {
        let mut edges = Edges {
            data: &mut plane.data[first * plane.stride..],
            stride: plane.stride * step,
            strength: strength as i32,
        };
        if coding == Coding::InterlacedFrame {
            interlaced_plane(&mut edges, index, grid, rows.clone());
        } else {
            plane_edges(&mut edges, index, grid, rows.clone(), (kind, coding));
        }
    }
}

/// Progressive and field pictures: horizontal edges of blocks and of sub-blocks, then
/// vertical ones.
fn plane_edges(
    edges: &mut Edges<'_>,
    plane: usize,
    grid: &Grid,
    rows: Range<usize>,
    (kind, coding): (Kind, Coding),
) {
    let blocks = if plane == 0 { 2 } else { 1 };
    let (columns, rows) = (
        grid.columns * blocks,
        rows.start * blocks..rows.end * blocks,
    );
    let block = |column: usize, row: usize| {
        let (at, block) = if plane == 0 {
            (
                row / 2 * grid.columns + column / 2,
                row % 2 * 2 + column % 2,
            )
        } else {
            (row * grid.columns + column, plane + 3)
        };
        let macroblock = &grid.macroblocks[at];
        let vector = if plane == 0 {
            grid.vectors[0][at][block]
        } else {
            macroblock.chroma
        };
        Block {
            intra: macroblock.intra >> block & 1 != 0,
            coded: macroblock.coded[block],
            splits: splits(macroblock.transforms[block]),
            vector,
        }
    };
    let every = kind != Kind::P;
    let inside = kind == Kind::P || kind == Kind::B && coding == Coding::Fields;
    // Two quarters of blocks on the sides of an edge.
    let filtered = |before: &Block, first: u8, after: &Block, second: u8| {
        every
            || before.intra
            || after.intra
            || before.vector != after.vector
            || before.coded >> first & 1 != 0
            || after.coded >> second & 1 != 0
    };
    for row in rows.clone().skip(1) {
        for column in 0..columns {
            let (above, below) = (block(column, row - 1), block(column, row));
            for half in 0..2 {
                if filtered(&above, 2 + half, &below, half) {
                    edges.horizontal(column * 8 + usize::from(half) * 4, row * 8);
                }
            }
        }
    }
    if inside {
        for row in rows.clone() {
            for column in 0..columns {
                let block = block(column, row);
                for half in 0..2 {
                    if block.splits.0 && block.coded >> half & 0b101 != 0 {
                        edges.horizontal(column * 8 + half * 4, row * 8 + 4);
                    }
                }
            }
        }
    }
    for row in rows.clone() {
        for column in 1..columns {
            let (left, right) = (block(column - 1, row), block(column, row));
            for half in 0..2 {
                if filtered(&left, 1 + 2 * half, &right, 2 * half) {
                    edges.vertical(column * 8, row * 8 + usize::from(half) * 4);
                }
            }
        }
    }
    if inside {
        for row in rows {
            for column in 0..columns {
                let block = block(column, row);
                for half in 0..2 {
                    if block.splits.1 && block.coded >> (2 * half) & 0b11 != 0 {
                        edges.vertical(column * 8 + 4, row * 8 + half * 4);
                    }
                }
            }
        }
    }
}

struct Block {
    intra: bool,
    coded: u8,
    splits: (bool, bool),
    vector: crate::grid::Vector,
}

/// Figures 153 to 156: interlaced frames, in which only lines of the same field are
/// filtered together. In I pictures all transforms are 8x8, for which the figures agree.
fn interlaced_plane(edges: &mut Edges<'_>, plane: usize, grid: &Grid, rows: Range<usize>) {
    let split = |macroblock: &Macroblock, block: usize| {
        if macroblock.coded[block] == 0 {
            (false, false)
        } else {
            splits(macroblock.transforms[block])
        }
    };
    let size = macroblock_size(plane);
    for row in rows.clone() {
        let (first, last) = (row == rows.start, row + 1 == rows.end);
        for column in 0..grid.columns {
            let macroblock = &grid.macroblocks[row * grid.columns + column];
            let (x, y) = (column * size, row * size);
            let mut both_lines = |x: usize, line: usize| {
                for line in [line, line + 1] {
                    edges.horizontal_by_field(x, y + line);
                    edges.horizontal_by_field(x + 4, y + line);
                }
            };
            if plane > 0 {
                if !first && !last && split(macroblock, plane + 3).0 {
                    both_lines(x, 4);
                }
                if !last {
                    both_lines(x, 8);
                }
            } else if macroblock.field_transform {
                for block in 0..4 {
                    let (x, y) = (x + block % 2 * 8, y + block / 2);
                    let middle = split(macroblock, block).0.then_some(8);
                    for line in middle.into_iter().chain((!last).then_some(16)) {
                        edges.horizontal_by_field(x, y + line);
                        edges.horizontal_by_field(x + 4, y + line);
                    }
                }
            } else {
                for block in 0..4 {
                    let (x, lower) = (x + block % 2 * 8, block / 2 == 1);
                    let at_border = if lower { last } else { first };
                    if !at_border && split(macroblock, block).0 {
                        both_lines(x, if lower { 12 } else { 4 });
                    }
                    if !(lower && last) {
                        both_lines(x, if lower { 16 } else { 8 });
                    }
                }
            }
        }
    }
    for row in rows {
        for column in 0..grid.columns {
            let macroblock = &grid.macroblocks[row * grid.columns + column];
            let (x, y) = (column * size, row * size);
            let last = column + 1 == grid.columns;
            let blocks = if plane == 0 {
                0..4
            } else {
                plane + 3..plane + 4
            };
            for block in blocks {
                let (x, lines, inner) = if plane > 0 {
                    (x, [y, y + 1], false)
                } else if macroblock.field_transform {
                    let line = y + block / 2;
                    (x + block % 2 * 8, [line, line + 8], block % 2 == 0)
                } else {
                    let line = y + block / 2 * 8;
                    (x + block % 2 * 8, [line, line + 1], block % 2 == 0)
                };
                let middle = split(macroblock, block).1.then_some(4);
                for edge in middle.into_iter().chain((inner || !last).then_some(8)) {
                    for line in lines {
                        edges.vertical_by_field(x + edge, line);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::ALL_INTRA;

    #[test]
    fn overlap_keeps_flat_areas_and_smooths_steps() {
        assert_eq!(overlap([5; 4], 0), [5; 4]);
        assert_eq!(overlap([-300; 4], 1), [-300; 4]);
        // (0 + 80 + 4) >> 3, (160 + 3) >> 3, (560 - 80 + 4) >> 3, (560 + 3) >> 3.
        assert_eq!(overlap([0, 0, 80, 80], 0), [10, 20, 60, 70]);
    }

    #[test]
    fn small_steps_are_filtered_and_large_ones_kept() {
        let mut window = [100, 100, 100, 100, 104, 104, 104, 104];
        assert!(deblock(&mut window, 0, 1, 10));
        // a0 = (-8 + 20 + 4) >> 3 = 2, d = -10 / 8 = -1.
        assert_eq!(window, [100, 100, 100, 101, 103, 104, 104, 104]);
        let mut window = [100, 100, 100, 100, 200, 200, 200, 200];
        assert!(!deblock(&mut window, 0, 1, 10));
        assert_eq!(window, [100, 100, 100, 100, 200, 200, 200, 200]);
    }

    fn step_frame() -> Frame {
        let mut frame = Frame::new(32, 32, 2, 2);
        for line in frame.planes[0].data.as_chunks_mut::<32>().0 {
            line[..8].fill(100);
            line[8..].fill(104);
        }
        frame
    }

    #[test]
    fn unchanged_blocks_with_equal_motion_are_not_filtered() {
        let mut grid = Grid::new(2, 2);
        let before = step_frame();
        let mut frame = before.clone();
        let what = (Kind::P, Coding::Progressive);
        deblock_slice(&mut frame, Lines::All, &grid, 0..2, what, 10);
        assert_eq!(frame, before);
        grid.macroblocks[0].coded[1] = 0b0100;
        deblock_slice(&mut frame, Lines::All, &grid, 0..2, what, 10);
        let line = |line: usize| &frame.planes[0].data[line * 32 + 6..line * 32 + 10];
        assert_eq!(line(3), [100, 100, 104, 104]);
        assert_eq!(line(4), [100, 101, 103, 104]);
        assert_eq!(line(7), [100, 101, 103, 104]);
        assert_eq!(line(8), [100, 100, 104, 104]);
    }

    #[test]
    fn intra_blocks_are_written_with_their_offset() {
        let mut grid = Grid::new(1, 1);
        grid.macroblocks[0].intra = ALL_INTRA & !1;
        let mut residual = Residual::new(1, 1);
        residual.planes[0].fill(300);
        residual.planes[1].fill(-3);
        let mut frame = Frame::new(16, 16, 1, 1);
        residual.finish(&grid, 0..1, Coding::Progressive, &mut frame, Lines::All);
        assert_eq!(frame.planes[0].data[0], 128);
        assert_eq!(frame.planes[0].data[8], 255);
        assert_eq!(frame.planes[1].data[0], 125);
    }
}
