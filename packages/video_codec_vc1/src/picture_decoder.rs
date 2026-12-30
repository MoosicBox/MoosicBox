//! Decoding the macroblocks of one picture: what all kinds of pictures share.

use std::ops::Range;

use crate::{
    Vc1Error,
    bits::BitReader,
    coefficients::{
        Border, Borders, CODES, Escape, Quantizer, only_dc, read_dc_difference, read_levels,
        rescale,
    },
    filter::{Residual, deblock_slice, macroblock_size},
    frame::{Frame, Lines, Lut, Reference},
    grid::{ALL_INTRA, Grid, Vector},
    motion::{PREDICTION, Prediction, average, predict},
    picture::{Coding, Kind, Layer, Overlap, Varying},
    tables,
    transform::{Block, inverse, inverse_flat},
};

/// Forward and backward prediction.
pub const FORWARD: usize = 0;
pub const BACKWARD: usize = 1;

/// Where predictions come from.
#[derive(Clone, Copy, Default)]
pub struct Source<'a> {
    /// `None` for the frame that is being decoded, whose first field the second refers to.
    pub frame: Option<&'a Frame>,
    /// Whether it was coded in fields or as an interlaced frame.
    pub interlaced: bool,
    /// Changes of brightness, for even and odd lines, each for luma and chroma.
    pub luts: [Option<&'a [Lut; 2]>; 2],
}

/// The picture after a B picture, by which direct mode predicts vectors.
#[derive(Clone, Copy)]
pub struct Colocated<'a> {
    pub grid: &'a Grid,
}

/// What a picture is decoded with and into.
pub struct Picture<'a> {
    pub layer: &'a Layer,
    pub loop_filter: bool,
    pub overlap: bool,
    pub fast_chroma: bool,
    pub rounding: i32,
    /// Forward and backward references. Field pictures have two of each, by parity: the top
    /// and the bottom field.
    pub sources: [[Source<'a>; 2]; 2],
    /// Field pictures: how vectors are scaled between references, see [`crate::field`].
    pub distances: crate::field::Distances,
    pub colocated: Option<Colocated<'a>>,
    pub frame: &'a mut Frame,
    pub lines: Lines,
    pub grid: &'a mut Grid,
    pub residual: &'a mut Residual,
}

/// A macroblock's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub column: usize,
    pub row: usize,
    pub index: usize,
}

/// Decodes the macroblocks of one slice.
pub struct SliceDecoder<'p, 'a> {
    pub picture: &'p mut Picture<'a>,
    /// The first row, before which nothing is used for prediction.
    pub first_row: usize,
    escape: Escape,
    /// The borders of the macroblocks in the current row and the row above.
    borders: [Vec<Borders>; 2],
    pub quantizer: Quantizer,
    /// Which luma blocks of the macroblocks around have AC coefficients (I pictures).
    patterns: Vec<u8>,
}

/// The neighbours of a block: how far left and up their macroblock is, and which block.
type Neighbour = (usize, usize, usize);
const LEFT: [Neighbour; 6] = [
    (1, 0, 1),
    (0, 0, 0),
    (1, 0, 3),
    (0, 0, 2),
    (1, 0, 4),
    (1, 0, 5),
];
const ABOVE: [Neighbour; 6] = [
    (0, 1, 2),
    (0, 1, 3),
    (0, 0, 0),
    (0, 0, 1),
    (0, 1, 4),
    (0, 1, 5),
];
const CORNER: [Neighbour; 6] = [
    (1, 1, 3),
    (0, 1, 2),
    (1, 0, 1),
    (0, 0, 0),
    (1, 1, 4),
    (1, 1, 5),
];

/// The direction from which an intra block is predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    None,
    Left,
    Above,
}

/// How the transforms of a macroblock are chosen, as its first coded block sees it.
#[derive(Debug, Clone, Copy)]
struct Transforms {
    /// The type, once known for all blocks or for the next.
    kind: u8,
    /// Halves with coefficients, where the macroblock says so for its first coded block.
    halves: Option<u8>,
    /// Every block but the first says its own type.
    by_block: bool,
}

impl<'p, 'a> SliceDecoder<'p, 'a> {
    pub fn new(picture: &'p mut Picture<'a>, first_row: usize) -> Self {
        let columns = picture.grid.columns;
        let layer = picture.layer;
        Self {
            first_row,
            escape: Escape::new(layer.quantizer <= 7 || layer.varying != Varying::No),
            borders: std::array::from_fn(|_| vec![Borders::default(); columns]),
            quantizer: Quantizer::new(layer.quantizer, layer.half_step, layer.uniform),
            patterns: vec![0; columns + 1],
            picture,
        }
    }

    /// Decodes the rows of the slice from `bits`, and filters them.
    pub fn decode(mut self, bits: &mut BitReader<'_>, end_row: usize) -> Result<(), Vc1Error> {
        let columns = self.picture.grid.columns;
        let rows = self.first_row..end_row;
        let mut result = Ok(());
        for row in rows.clone() {
            self.borders.swap(0, 1);
            for column in 0..columns {
                let index = row * columns + column;
                self.macroblock(bits, Place { column, row, index });
            }
            if bits.overrun() {
                // What is missing stays as it was predicted or as grey.
                result = Err(Vc1Error::Damaged("a picture that is cut".to_string()));
                break;
            }
        }
        self.finish(rows);
        result
    }

    fn finish(self, rows: Range<usize>) {
        let picture = self.picture;
        let (kind, coding) = (picture.layer.kind, picture.layer.coding);
        if smooths(picture) {
            picture.residual.finish(
                picture.grid,
                rows.clone(),
                coding,
                picture.frame,
                picture.lines,
            );
        }
        if picture.loop_filter {
            deblock_slice(
                picture.frame,
                picture.lines,
                picture.grid,
                rows,
                (kind, coding),
                picture.layer.quantizer,
            );
        }
    }

    fn macroblock(&mut self, bits: &mut BitReader<'_>, place: Place) {
        let layer = self.picture.layer;
        let size = (self.picture.grid.columns, self.picture.grid.rows);
        self.set_quantizer(layer.quantizer_at(place.column, place.row, size));
        match (layer.kind, layer.coding) {
            (Kind::I | Kind::Bi, _) => self.intra_picture(bits, place),
            (Kind::Skipped, _) => {}
            (Kind::P, Coding::Progressive) => self.progressive_p(bits, place),
            (Kind::B, Coding::Progressive) => self.progressive_b(bits, place),
            (Kind::P, Coding::InterlacedFrame) => self.interlaced_p(bits, place),
            (Kind::B, Coding::InterlacedFrame) => self.interlaced_b(bits, place),
            (Kind::P, Coding::Fields) => self.field_p(bits, place),
            (Kind::B, Coding::Fields) => self.field_b(bits, place),
        }
    }

    const fn set_quantizer(&mut self, quantizer: u32) {
        let layer = self.picture.layer;
        let half_step = layer.half_step && quantizer == layer.quantizer;
        self.quantizer = Quantizer::new(quantizer, half_step, layer.uniform);
    }

    /// Reads `MQDIFF` and `ABSMQ` where the picture has them.
    pub fn read_quantizer(&mut self, bits: &mut BitReader<'_>) {
        let layer = self.picture.layer;
        if matches!(layer.varying, Varying::TwoLevels | Varying::Any) {
            let quantizer = layer.read_macroblock_quantizer(bits, layer.quantizer);
            self.set_quantizer(quantizer);
        }
    }

    /// Tables 28, 90 and 93.
    fn intra_picture(&mut self, bits: &mut BitReader<'_>, place: Place) {
        let layer = self.picture.layer;
        let field_transform = layer.coding == Coding::InterlacedFrame
            && layer.field_transform.flag(place.index, bits);
        let pattern = self.read_intra_pattern(bits, place);
        let ac_prediction = layer.ac_prediction.flag(place.index, bits);
        let smooth = match &layer.overlap {
            Overlap::None => false,
            Overlap::All => true,
            Overlap::Flagged(plane) => plane.flag(place.index, bits),
        };
        self.read_quantizer(bits);
        let macroblock = &mut self.picture.grid.macroblocks[place.index];
        macroblock.intra = ALL_INTRA;
        macroblock.smooth = smooth;
        macroblock.field_transform = field_transform;
        self.intra_macroblock(bits, place, pattern, ac_prediction);
    }

    /// Reads the pattern of coded blocks in an I picture, whose luma part is predicted
    /// (figure 34).
    fn read_intra_pattern(&mut self, bits: &mut BitReader<'_>, place: Place) -> u8 {
        let code = CODES.intra_pattern.read(bits) as u8;
        // Patterns of the macroblock above and left of it; bits 5 to 2 are blocks 0 to 3.
        if place.column == 0 {
            self.patterns[0] = 0;
        }
        let column = place.column + 1;
        let first = place.row == self.first_row;
        let above = if first { 0 } else { self.patterns[column] };
        // `corners` holds the pattern above left in its lowest bit position of block 3.
        let corner = self.patterns[0] >> 6 & 1;
        let left = if place.column == 0 {
            0
        } else {
            self.patterns[column - 1]
        };
        let predicted = |a: u8, diagonal: u8, b: u8| if diagonal == b { a } else { b };
        let bit = |pattern: u8, block: u8| pattern >> (5 - block) & 1;
        let corner = if place.column == 0 || first {
            0
        } else {
            corner
        };
        let (l1, l3) = (bit(left, 1), bit(left, 3));
        let (t2, t3) = (bit(above, 2), bit(above, 3));
        let y0 = predicted(l1, corner, t2) ^ bit(code, 0);
        let y1 = predicted(y0, t2, t3) ^ bit(code, 1);
        let y2 = predicted(l3, l1, y0) ^ bit(code, 2);
        let y3 = predicted(y2, y0, y1) ^ bit(code, 3);
        // Kept for the macroblock to the right, before it is overwritten.
        self.patterns[0] = t3 << 6;
        let pattern = y0 << 5 | y1 << 4 | y2 << 3 | y3 << 2 | code & 3;
        self.patterns[column] = pattern;
        pattern
    }

    /// Decodes the six blocks of an intra macroblock.
    pub fn intra_macroblock(
        &mut self,
        bits: &mut BitReader<'_>,
        place: Place,
        pattern: u8,
        ac_prediction: bool,
    ) {
        self.begin_borders(place);
        for block in 0..6 {
            let coded = pattern >> (5 - block) & 1 != 0;
            self.intra_block(bits, place, block, coded, ac_prediction);
        }
    }

    /// Notes with which steps the coefficients of a macroblock are quantized.
    pub fn begin_borders(&mut self, place: Place) {
        let borders = &mut self.borders[1][place.column];
        borders.dc_step = self.quantizer.dc_step;
        borders.ac_step = self.quantizer.ac_step();
    }

    /// The borders of a neighbouring block, if it is intra and in this slice.
    fn neighbour(&self, place: Place, (left, up, block): Neighbour) -> Option<(&Borders, &Border)> {
        let column = place.column.checked_sub(left)?;
        if place.row - self.first_row < up {
            return None;
        }
        let grid = &self.picture.grid;
        let index = place.index - left - up * grid.columns;
        (grid.macroblocks[index].intra >> block & 1 != 0).then(|| {
            let borders = &self.borders[1 - up][column];
            (borders, &borders.blocks[block])
        })
    }

    /// Whether an intra block has a neighbour from which it can be predicted.
    pub fn has_predictor(&self, place: Place, block: usize) -> bool {
        self.neighbour(place, LEFT[block]).is_some()
            || self.neighbour(place, ABOVE[block]).is_some()
    }

    /// The predicted DC coefficient, and the direction it came from (figures 40 and 58).
    fn predict_dc(&self, place: Place, block: usize) -> (i32, Direction) {
        let dc = |neighbour: Neighbour| {
            self.neighbour(place, neighbour).map(|(borders, border)| {
                rescale(border.dc, borders.dc_step, self.quantizer.dc_step)
            })
        };
        match (dc(LEFT[block]), dc(ABOVE[block])) {
            (Some(left), Some(above)) => {
                let corner = dc(CORNER[block]).unwrap_or(0);
                if (corner - above).abs() <= (corner - left).abs() {
                    (left, Direction::Left)
                } else {
                    (above, Direction::Above)
                }
            }
            (Some(left), None) => (left, Direction::Left),
            (None, Some(above)) => (above, Direction::Above),
            (None, None) => (0, Direction::None),
        }
    }

    pub fn intra_block(
        &mut self,
        bits: &mut BitReader<'_>,
        place: Place,
        block: usize,
        coded: bool,
        ac_prediction: bool,
    ) {
        let layer = self.picture.layer;
        let chroma = block > 3;
        let difference = read_dc_difference(bits, layer.high_dc, chroma, self.quantizer);
        let (predictor, direction) = self.predict_dc(place, block);
        let dc = (predictor + difference).clamp(-2048, 2047);
        let mut levels: Block = [0; 64];
        if coded {
            let scan = intra_scan(layer, ac_prediction, direction);
            let set = if chroma {
                layer.other_set
            } else {
                layer.luma_set
            };
            read_levels(bits, set, &mut self.escape, 1, 64, |index, level| {
                levels[usize::from(scan[index])] = level as i16;
            });
        }
        if ac_prediction {
            self.predict_ac(place, block, direction, &mut levels);
        }
        self.borders[1][place.column].blocks[block] = Border {
            dc: dc as i16,
            row: std::array::from_fn(|index| levels[index + 1]),
            column: std::array::from_fn(|index| levels[index * 8 + 8]),
        };
        let dc = (dc * i32::from(self.quantizer.dc_step)).clamp(-2048, 2047) as i16;
        if only_dc(&levels) {
            levels.fill(inverse_flat(dc, 8, 8));
        } else {
            for level in &mut levels {
                if *level != 0 {
                    *level = self.quantizer.restore(i32::from(*level));
                }
            }
            levels[0] = dc;
            inverse(&mut levels, 0, 8, 8);
        }
        self.put_intra(place, block, &levels);
    }

    fn predict_ac(&self, place: Place, block: usize, direction: Direction, levels: &mut Block) {
        let (neighbour, step) = match direction {
            Direction::None => return,
            Direction::Left => (LEFT[block], 8),
            Direction::Above => (ABOVE[block], 1),
        };
        let Some((borders, border)) = self.neighbour(place, neighbour) else {
            return;
        };
        let values = if step == 1 {
            &border.row
        } else {
            &border.column
        };
        for (index, &value) in values.iter().enumerate() {
            let predicted = rescale(value, borders.ac_step, self.quantizer.ac_step());
            let level = &mut levels[(index + 1) * step];
            *level = (i32::from(*level) + predicted).clamp(-2048, 2047) as i16;
        }
    }

    /// Writes an intra block to the frame, or puts it aside for smoothing.
    fn put_intra(&mut self, place: Place, block: usize, values: &Block) {
        let picture = &mut *self.picture;
        let field = picture.grid.macroblocks[place.index].field_transform;
        let (plane, x, y, step) = block_position(place, block, field);
        if smooths(picture) {
            let (data, stride) = picture.residual.plane_mut(plane);
            for (line, values) in values.as_chunks::<8>().0.iter().enumerate() {
                let at = (y + line * step) * stride + x;
                data[at..at + 8].copy_from_slice(values);
            }
            return;
        }
        let (first, lines) = picture.lines.first_and_step();
        let target = &mut picture.frame.planes[plane];
        for (line, values) in values.as_chunks::<8>().0.iter().enumerate() {
            let at = ((y + line * step) * lines + first) * target.stride + x;
            for (sample, &value) in target.data[at..at + 8].iter_mut().zip(values) {
                *sample = (value + 128).clamp(0, 255) as u8;
            }
        }
    }

    /// Reads and adds the differences of the inter blocks whose bits are set in `coded`,
    /// block 0 in bit 5.
    pub fn inter_blocks(&mut self, bits: &mut BitReader<'_>, place: Place, coded: u8) {
        let mut transforms = self.read_transforms(bits, coded);
        for block in 0..6 {
            if coded >> (5 - block) & 1 != 0 {
                self.inter_block(bits, place, block, &mut transforms);
            }
        }
    }

    /// Reads `TTMB` for a macroblock with coded blocks where the picture says so.
    pub fn read_transforms(&self, bits: &mut BitReader<'_>, coded: u8) -> TransformChoice {
        let layer = self.picture.layer;
        if let Some(kind) = layer.transform {
            return TransformChoice(Transforms {
                kind,
                halves: None,
                by_block: false,
            });
        }
        if coded == 0 {
            return TransformChoice(Transforms {
                kind: 0,
                halves: None,
                by_block: false,
            });
        }
        let code = CODES.macroblock_transform[layer.transform_table()].read(bits) as u8;
        TransformChoice(Transforms {
            kind: code & 3,
            halves: Some(code >> 2 & 3),
            by_block: code & 16 == 0,
        })
    }

    pub fn inter_block(
        &mut self,
        bits: &mut BitReader<'_>,
        place: Place,
        block: usize,
        TransformChoice(transforms): &mut TransformChoice,
    ) {
        let layer = self.picture.layer;
        let table = layer.transform_table();
        let first = transforms.halves.take();
        let halves = if first.is_none() && transforms.by_block {
            let code = CODES.block_transform[table].read(bits) as u8;
            transforms.kind = code & 3;
            Some(code >> 2)
        } else {
            first
        };
        let kind = transforms.kind;
        // Which quarters have coefficients, the first in bit 0.
        let coded = match kind {
            0 => 0b1111,
            3 => {
                let pattern = CODES.subblock_pattern[table].read(bits) as u8;
                pattern.reverse_bits() >> 4
            }
            _ => {
                // Table 68, where the macroblock or block has not said it.
                let halves = halves.unwrap_or_else(|| [3, 1, 2][bits.ones(2) as usize]);
                let (first, second) = if kind == 1 {
                    (0b0011, 0b1100)
                } else {
                    (0b0101, 0b1010)
                };
                (if halves & 2 != 0 { first } else { 0 })
                    | (if halves & 1 != 0 { second } else { 0 })
            }
        };
        let macroblock = &mut self.picture.grid.macroblocks[place.index];
        macroblock.transforms[block] = kind;
        macroblock.coded[block] = coded;
        let field = macroblock.field_transform;
        let scans = if layer.coding == Coding::Progressive {
            [
                &tables::INTER_8X8[..],
                &tables::INTER_8X4,
                &tables::INTER_4X8,
                &tables::INTER_4X4,
            ]
        } else {
            [
                &tables::INTERLACE_8X8[..],
                &tables::INTERLACE_8X4,
                &tables::INTERLACE_4X8,
                &tables::INTERLACE_4X4,
            ]
        };
        let scan = scans[usize::from(kind)];
        let (width, height) = [(8, 8), (8, 4), (4, 8), (4, 4)][usize::from(kind)];
        let parts: &[usize] = [&[0][..], &[0, 2], &[0, 1], &[0, 1, 2, 3]][usize::from(kind)];
        let mut values: Block = [0; 64];
        for &quarter in parts {
            if coded >> quarter & 1 == 0 {
                continue;
            }
            let at = quarter % 2 * 4 + quarter / 2 * 32;
            let quantizer = self.quantizer;
            // Wherever only the first coefficient is set, all values are the same.
            let mut others = false;
            read_levels(
                bits,
                layer.other_set,
                &mut self.escape,
                0,
                scan.len(),
                |index, level| {
                    let position = usize::from(scan[index]);
                    let position = if width == 8 {
                        position
                    } else {
                        position / 4 * 8 + position % 4
                    };
                    others |= position != 0;
                    values[at + position] = quantizer.restore(level);
                },
            );
            if others {
                inverse(&mut values, at, width, height);
            } else {
                let value = inverse_flat(values[at], width, height);
                for row in values[at..].chunks_mut(8).take(height) {
                    row[..width].fill(value);
                }
            }
        }
        let (plane, x, y, step) = block_position(place, block, field);
        let (first, lines) = self.picture.lines.first_and_step();
        let target = &mut self.picture.frame.planes[plane];
        for (line, values) in values.as_chunks::<8>().0.iter().enumerate() {
            let at = ((y + line * step) * lines + first) * target.stride + x;
            for (sample, &value) in target.data[at..at + 8].iter_mut().zip(values) {
                *sample = (i16::from(*sample) + value).clamp(0, 255) as u8;
            }
        }
    }

    /// Predicts a block of plane `plane` whose first sample stands at `x` and `y` of the
    /// picture, displaced by `vector` in quarter samples.
    #[inline]
    pub fn compensate(&self, request: &Compensation) -> Prediction {
        let mut prediction = [0; PREDICTION * PREDICTION];
        let mut second = false;
        for (direction, vector) in request.vectors.into_iter().enumerate() {
            let Some(vector) = vector else {
                continue;
            };
            if second {
                let mut other = [0; PREDICTION * PREDICTION];
                self.compensate_one(request, direction, vector, &mut other);
                average(&mut prediction, &other);
            } else {
                self.compensate_one(request, direction, vector, &mut prediction);
                second = true;
            }
        }
        prediction
    }

    fn compensate_one(
        &self,
        request: &Compensation,
        direction: usize,
        displacement: Displacement,
        target: &mut Prediction,
    ) {
        let picture = &*self.picture;
        let source = &picture.sources[direction][displacement.source];
        let chroma = usize::from(request.plane > 0);
        let reference = Reference {
            plane: &source.frame.unwrap_or(picture.frame).planes[request.plane],
            lines: displacement.lines,
            interlaced: source.interlaced,
            luts: source.luts.map(|luts| luts.map(|luts| &luts[chroma])),
        };
        let position = (
            request.x as i32 * 4 + displacement.x,
            request.y as i32 * 4 + displacement.y,
        );
        predict(
            &reference,
            position,
            request.size,
            chroma == 1 || picture.layer.motion.bilinear,
            picture.rounding,
            target,
        );
    }

    /// Writes a prediction to the picture, or in an interlaced frame to one of its fields.
    pub fn put_prediction(
        &mut self,
        plane: usize,
        (x, y): (usize, usize),
        (width, height): (usize, usize),
        lines: Lines,
        prediction: &Prediction,
    ) {
        let (first, step) = lines.first_and_step();
        let target = &mut self.picture.frame.planes[plane];
        for (line, values) in prediction
            .as_chunks::<PREDICTION>()
            .0
            .iter()
            .take(height)
            .enumerate()
        {
            let at = ((y + line) * step + first) * target.stride + x;
            target.data[at..at + width].copy_from_slice(&values[..width]);
        }
    }

    /// Predicts one macroblock or block and writes it.
    pub fn predict_block(&mut self, request: &Compensation) {
        let prediction = self.compensate(request);
        let position = (request.x, request.y);
        let lines = request.target;
        self.put_prediction(request.plane, position, request.size, lines, &prediction);
    }

    /// Keeps the vectors of a macroblock that has one in each direction it uses.
    pub fn set_vector(&mut self, place: Place, direction: usize, vector: Vector) {
        self.picture.grid.vectors[direction][place.index] = [vector; 4];
    }
}

/// The transforms of a macroblock, as they are read block by block.
pub struct TransformChoice(Transforms);

/// A prediction to be made.
#[derive(Debug, Clone, Copy)]
pub struct Compensation {
    pub plane: usize,
    /// The place of the block among the lines `target`, in samples of its plane.
    pub x: usize,
    pub y: usize,
    pub size: (usize, usize),
    /// Which lines of the frame are written.
    pub target: Lines,
    /// Where the prediction comes from in each direction.
    pub vectors: [Option<Displacement>; 2],
}

/// Where a prediction is found in one direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Displacement {
    /// Field pictures: the parity of the field, 1 for the bottom field.
    pub source: usize,
    /// Which lines of the reference are used.
    pub lines: Lines,
    /// The distance from the block's place in quarter samples of those lines.
    pub x: i32,
    pub y: i32,
}

impl Displacement {
    /// A vector into a whole frame.
    pub const fn whole((x, y): (i32, i32)) -> Self {
        Self {
            source: 0,
            lines: Lines::All,
            x,
            y,
        }
    }
}

/// Whether intra blocks are smoothed in this picture.
pub fn smooths(picture: &Picture<'_>) -> bool {
    match picture.layer.kind {
        Kind::I | Kind::Bi => picture.layer.overlap != Overlap::None,
        Kind::P => picture.overlap && picture.layer.quantizer >= 9,
        Kind::B | Kind::Skipped => false,
    }
}

/// The plane of a block, its first sample there, and the step between its lines.
const fn block_position(place: Place, block: usize, field: bool) -> (usize, usize, usize, usize) {
    if block > 3 {
        let size = macroblock_size(1);
        return (block - 3, place.column * size, place.row * size, 1);
    }
    let (x, y) = (place.column * 16 + block % 2 * 8, place.row * 16);
    if field {
        (0, x, y + block / 2, 2)
    } else {
        (0, x, y + block / 2 * 8, 1)
    }
}

/// The scan of an intra block (tables 73 and 8.3.6.1.5, 10.5.2).
fn intra_scan(layer: &Layer, ac_prediction: bool, direction: Direction) -> &'static [u8; 64] {
    let by_direction = |direction: Direction| {
        if direction == Direction::Above {
            &tables::INTRA_HORIZONTAL
        } else {
            &tables::INTRA_VERTICAL
        }
    };
    match (layer.coding, layer.kind.is_intra()) {
        (Coding::InterlacedFrame, _) => {
            if ac_prediction && direction != Direction::None {
                by_direction(direction)
            } else {
                &tables::INTERLACE_8X8
            }
        }
        (_, true) => {
            if ac_prediction {
                by_direction(direction)
            } else {
                &tables::INTRA_NORMAL
            }
        }
        (Coding::Progressive, false) => &tables::INTER_8X8,
        (Coding::Fields, false) => &tables::INTERLACE_8X8,
    }
}
