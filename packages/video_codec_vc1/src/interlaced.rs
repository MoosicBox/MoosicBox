//! Macroblocks of interlaced P and B frames (SMPTE ST 421, 10.7 and 10.8).

use crate::{
    bits::BitReader,
    coefficients::CODES,
    frame::Lines,
    grid::{ALL_INTRA, Shape, Vector},
    picture_decoder::{BACKWARD, Compensation, Displacement, FORWARD, Place, SliceDecoder},
    progressive::{chroma_vector, halve, median3, wrap},
};

/// The difference of a motion vector from its predictor in interlaced pictures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Difference {
    pub x: i32,
    pub y: i32,
    /// With two reference fields: it is from the predictor for the less likely one.
    pub other_field: bool,
}

/// What `MBMODE` says in interlaced frames.
#[derive(Debug, Clone, Copy)]
struct Mode {
    /// `None` for intra macroblocks.
    shape: Option<Shape>,
    /// A lone vector has a difference from its predictor.
    differential: bool,
    field_transform: bool,
    coded: bool,
}

impl Mode {
    /// One vector without anything else, as in skipped macroblocks.
    const SKIPPED: Self = Self {
        shape: Some(Shape::One),
        differential: false,
        field_transform: false,
        coded: false,
    };

    /// The meaning of a value of [`crate::tables::FRAME_MB_MODE`].
    fn new(code: u16) -> Self {
        let shape = match code >> 3 {
            0 => Some(Shape::One),
            1 => Some(Shape::TwoFields),
            2 => Some(Shape::Four),
            3 => Some(Shape::FourFields),
            _ => None,
        };
        let coded = code & 3 != 2;
        Self {
            shape,
            differential: code & 4 != 0,
            field_transform: if coded {
                code & 3 == 1
            } else {
                shape.is_some_and(Shape::by_field)
            },
            coded,
        }
    }
}

/// The vertical chroma component of a vector within a field.
const fn field_chroma(y: i32) -> i32 {
    const PART: [i32; 16] = [0, 0, 1, 2, 4, 4, 5, 6, 2, 2, 3, 8, 6, 6, 7, 12];
    (y >> 4) * 8 + PART[(y & 15) as usize]
}

/// A vector for lines of field `field` of an interlaced frame, as one within the field that it
/// points into.
const fn into_field(field: usize, (x, y): (i32, i32)) -> Displacement {
    let line = (field as i32 * 4 + y) >> 2;
    Displacement {
        source: 0,
        lines: Lines::field(line & 1 != 0),
        x,
        y: (line >> 1) * 4 + (y & 3),
    }
}

/// The predictor among vectors for whole macroblocks or blocks.
fn frame_predictor(candidates: [Option<(i32, i32)>; 3]) -> (i32, i32) {
    let mut present = candidates.iter().flatten();
    match (present.next(), present.next()) {
        (None, _) => (0, 0),
        (Some(&only), None) => only,
        _ => {
            let [a, b, c] = candidates.map(Option::unwrap_or_default);
            (median3(a.0, b.0, c.0), median3(a.1, b.1, c.1))
        }
    }
}

/// The predictor among vectors for lines of one field.
fn field_predictor(candidates: [Option<(i32, i32)>; 3]) -> (i32, i32) {
    let opposite = |vector: &(i32, i32)| vector.1 & 4 != 0;
    let present = || candidates.iter().flatten();
    let crossing = present().filter(|vector| opposite(vector)).count();
    let count = present().count();
    if count == 3 && (crossing == 0 || crossing == 3) {
        return frame_predictor(candidates);
    }
    let wanted = crossing > count - crossing;
    present()
        .find(|vector| opposite(vector) == wanted)
        .copied()
        .unwrap_or_default()
}

impl SliceDecoder<'_, '_> {
    /// Table 91.
    pub fn interlaced_p(&mut self, bits: &mut BitReader<'_>, place: Place) {
        let layer = self.picture.layer;
        self.picture.grid.macroblocks[place.index].smooth = true;
        let mode = if layer.skipped.flag(place.index, bits) {
            Mode::SKIPPED
        } else {
            self.read_frame_mode(bits)
        };
        let Some(shape) = mode.shape else {
            self.interlaced_intra(bits, place);
            return;
        };
        let pattern = self.read_interlaced_pattern(bits, mode.coded);
        let differing = match shape {
            Shape::One => u16::from(mode.differential) * 0b1000,
            Shape::TwoFields => {
                let fields = CODES.two_vector_pattern[layer.two_vector_table].read(bits);
                (fields & 2) << 2 | (fields & 1) << 1
            }
            Shape::Four | Shape::FourFields => {
                CODES.four_vector_pattern[layer.four_vector_table].read(bits)
            }
        };
        let macroblock = &mut self.picture.grid.macroblocks[place.index];
        macroblock.shape = shape;
        macroblock.field_transform = mode.field_transform;
        let blocks: &[usize] = match shape {
            Shape::One => &[0],
            Shape::TwoFields => &[0, 2],
            Shape::Four | Shape::FourFields => &[0, 1, 2, 3],
        };
        for &block in blocks {
            let difference = if differing >> (3 - block) & 1 != 0 {
                self.read_field_difference(bits, false)
            } else {
                Difference::default()
            };
            let predictor = self.interlaced_predictor(place, shape, block, FORWARD);
            let vector = self.interlaced_sum(predictor, difference);
            let vectors = &mut self.picture.grid.vectors[FORWARD][place.index];
            match shape {
                Shape::One => vectors.fill(vector),
                Shape::TwoFields => vectors[block..block + 2].fill(vector),
                Shape::Four | Shape::FourFields => vectors[block] = vector,
            }
        }
        self.predict_interlaced(place, [[true, false]; 2]);
        self.interlaced_residual(bits, place, pattern);
    }

    /// Table 92.
    pub fn interlaced_b(&mut self, bits: &mut BitReader<'_>, place: Place) {
        let layer = self.picture.layer;
        let skipped = layer.skipped.flag(place.index, bits);
        let mode = if skipped {
            Mode::SKIPPED
        } else {
            self.read_frame_mode(bits)
        };
        let Some(shape) = mode.shape else {
            self.interlaced_intra(bits, place);
            return;
        };
        let direct = layer.direct.flag(place.index, bits);
        let directions = if direct {
            [true; 2]
        } else {
            self.read_directions(bits)
        };
        let both = directions == [true; 2];
        // Four vectors for one direction are not in B frames; what damage makes of them
        // still has two fields or one vector.
        let shape = if shape.by_field() {
            Shape::TwoFields
        } else {
            Shape::One
        };
        let by_field = shape == Shape::TwoFields;
        let switched = by_field && !both && bits.flag();
        let macroblock = &mut self.picture.grid.macroblocks[place.index];
        macroblock.shape = shape;
        macroblock.field_transform = mode.field_transform;
        let pattern = self.read_interlaced_pattern(bits, mode.coded);
        if direct {
            self.interlaced_direct(place, by_field);
            self.predict_interlaced(place, [[true; 2]; 2]);
            self.interlaced_residual(bits, place, pattern);
            return;
        }

        // Which vectors differ from their predictors: for each field forward and backward.
        let first = usize::from(!directions[FORWARD]);
        let used = [
            directions,
            if switched {
                [!directions[0], !directions[1]]
            } else {
                directions
            },
        ];
        let mut differing = [[false; 2]; 2];
        if by_field && both {
            let code = CODES.four_vector_pattern[layer.four_vector_table].read(bits);
            differing =
                [[code & 8, code & 4], [code & 2, code & 1]].map(|field| field.map(|bit| bit != 0));
        } else if by_field {
            let code = CODES.two_vector_pattern[layer.two_vector_table].read(bits);
            differing[0][first] = code & 2 != 0;
            differing[1][first ^ usize::from(switched)] = code & 1 != 0;
        } else if both && !skipped {
            let code = CODES.two_vector_pattern[layer.two_vector_table].read(bits);
            differing[0] = [code & 2 != 0, code & 1 != 0];
        } else {
            differing[0][first] = mode.differential;
        }

        let predictors = [FORWARD, BACKWARD].map(|direction| {
            if both || by_field {
                [0, 2].map(|block| self.interlaced_predictor(place, shape, block, direction))
            } else if directions[direction] {
                [self.interlaced_predictor(place, Shape::One, 0, direction); 2]
            } else {
                // The other direction is filled as if it had a vector for each field, of
                // which the upper is kept.
                [self.interlaced_predictor(place, Shape::TwoFields, 0, direction); 2]
            }
        });
        let mut vectors = predictors.map(|fields| fields.map(|(x, y)| Vector::new(x, y)));
        for field in 0..if by_field { 2 } else { 1 } {
            for direction in [FORWARD, BACKWARD] {
                if !used[field][direction] {
                    continue;
                }
                let difference = if differing[field][direction] {
                    self.read_field_difference(bits, false)
                } else {
                    Difference::default()
                };
                vectors[direction][field] =
                    self.interlaced_sum(predictors[direction][field], difference);
            }
        }
        if !by_field {
            vectors = vectors.map(|[vector, _]| [vector; 2]);
        } else if switched {
            // Both fields of a direction hold the one vector there is for it.
            vectors[first][1] = vectors[first][0];
            vectors[1 - first][0] = vectors[1 - first][1];
        }
        for direction in [FORWARD, BACKWARD] {
            let [top, bottom] = vectors[direction];
            self.picture.grid.vectors[direction][place.index] = [top, top, bottom, bottom];
        }
        self.predict_interlaced(place, used);
        self.interlaced_residual(bits, place, pattern);
    }

    fn read_frame_mode(&self, bits: &mut BitReader<'_>) -> Mode {
        let layer = self.picture.layer;
        let tables = if layer.four_switch {
            &CODES.frame_mode_four
        } else {
            &CODES.frame_mode
        };
        Mode::new(tables[layer.mode_table].read(bits))
    }

    /// The pattern of coded blocks of an interlaced P or B picture, if there is one.
    pub fn read_interlaced_pattern(&self, bits: &mut BitReader<'_>, coded: bool) -> u8 {
        if coded {
            CODES.interlaced_pattern[self.picture.layer.pattern_table].read(bits) as u8
        } else {
            0
        }
    }

    /// The quantizer and coefficients of an inter macroblock.
    pub fn interlaced_residual(&mut self, bits: &mut BitReader<'_>, place: Place, pattern: u8) {
        if pattern != 0 {
            self.read_quantizer(bits);
            self.inter_blocks(bits, place, pattern);
        }
    }

    fn interlaced_intra(&mut self, bits: &mut BitReader<'_>, place: Place) {
        let field_transform = bits.flag();
        let macroblock = &mut self.picture.grid.macroblocks[place.index];
        macroblock.intra = ALL_INTRA;
        macroblock.field_transform = field_transform;
        let coded = bits.flag();
        let pattern = self.read_interlaced_pattern(bits, coded);
        let ac_prediction = bits.flag();
        self.read_quantizer(bits);
        self.intra_macroblock(bits, place, pattern, ac_prediction);
    }

    /// Figures 113 and 114.
    pub fn read_field_difference(&self, bits: &mut BitReader<'_>, two: bool) -> Difference {
        const SHORT: [i32; 9] = [0, 1, 2, 4, 8, 16, 32, 64, 128];
        const EXTENDED: [i32; 9] = [0, 1, 3, 7, 15, 31, 63, 127, 255];
        let layer = self.picture.layer;
        let table = layer.motion_table;
        let (index, escape) = if two {
            (CODES.two_reference_motion[table].read(bits), 125)
        } else {
            (CODES.one_reference_motion[table].read(bits), 71)
        };
        if index == escape {
            let [x, y] = layer.range.map(|size| bits.read(size) as i32);
            let other_field = two && y & 1 != 0;
            return Difference {
                x,
                y: if two { (y + (y & 1)) >> 1 } else { y },
                other_field,
            };
        }
        let mut component = |size: u32, index: usize, extended: bool| {
            let offsets = if extended { EXTENDED } else { SHORT };
            let value = bits.read(size) as i32;
            let size = (value >> 1) + offsets[index];
            if value & 1 != 0 { -size } else { size }
        };
        let [extended_x, extended_y] = layer.extended_differential;
        let (across, down) = ((index + 1) % 9, (index + 1) / 9);
        let x = if across == 0 {
            0
        } else {
            let size = u32::from(across) + u32::from(extended_x);
            component(size, usize::from(across), extended_x)
        };
        let vertical = if two { down >> 1 } else { down };
        let y = if vertical == 0 {
            0
        } else {
            let size = u32::from(vertical) + u32::from(extended_y);
            component(size, usize::from(vertical), extended_y)
        };
        Difference {
            x,
            y,
            other_field: two && down & 1 != 0,
        }
    }

    const fn interlaced_sum(&self, predictor: (i32, i32), difference: Difference) -> Vector {
        let [x, y] = self.picture.layer.range;
        Vector::new(
            wrap(predictor.0 + difference.x, x),
            wrap(predictor.1 + difference.y, y),
        )
    }

    /// The candidate vector of the macroblock `across` and `up` from this one: at `block` if
    /// it has one for each, for lines of `field` or for whole blocks.
    fn interlaced_candidate(
        &self,
        place: Place,
        neighbour: (isize, usize),
        block: usize,
        field: Option<usize>,
        direction: usize,
    ) -> Option<(i32, i32)> {
        let at = |block| {
            self.vector_at(place, neighbour, block, direction)
                .map(Vector::xy)
        };
        let vector = at(block)?;
        let grid = &self.picture.grid;
        let index = place.index - neighbour.1 * grid.columns;
        let macroblock = &grid.macroblocks[index.checked_add_signed(neighbour.0)?];
        if macroblock.intra != 0 {
            return None;
        }
        let side = block & 1;
        match (macroblock.shape, field) {
            (Shape::One | Shape::Four, _) => Some(vector),
            (_, Some(field)) => at(2 * field + side),
            (_, None) => {
                let (top, bottom) = (at(side)?, at(2 + side)?);
                Some(((top.0 + bottom.0 + 1) >> 1, (top.1 + bottom.1 + 1) >> 1))
            }
        }
    }

    /// The predictor of the vector at `block` of a macroblock of the given shape.
    fn interlaced_predictor(
        &self,
        place: Place,
        shape: Shape,
        block: usize,
        direction: usize,
    ) -> (i32, i32) {
        let field = shape.by_field().then_some(block / 2);
        let candidate =
            |neighbour, block| self.interlaced_candidate(place, neighbour, block, field, direction);
        let current =
            |block: usize| Some(self.picture.grid.vectors[direction][place.index][block].xy());
        let corner = || {
            if place.column + 1 == self.picture.grid.columns {
                candidate((-1, 1), 3)
            } else {
                candidate((1, 1), 2)
            }
        };
        let right = block & 1;
        let candidates = match (shape, block) {
            (Shape::Four, 2) => [candidate((-1, 0), 3), current(0), current(1)],
            (Shape::Four, 3) => [current(2), current(0), current(1)],
            _ => [
                if right == 1 {
                    current(block - 1)
                } else {
                    candidate((-1, 0), block / 2 * 2 + 1)
                },
                candidate((0, 1), 2 + right),
                corner(),
            ],
        };
        if field.is_some() {
            field_predictor(candidates)
        } else {
            frame_predictor(candidates)
        }
    }

    /// Vectors of direct mode, from those of the next reference.
    fn interlaced_direct(&mut self, place: Place, by_field: bool) {
        let mut fields = self
            .picture
            .colocated
            .filter(|colocated| {
                let macroblock = colocated.grid.macroblocks.get(place.index);
                macroblock.is_some_and(|macroblock| macroblock.intra == 0)
            })
            .map_or([(0, 0); 2], |colocated| {
                let vectors = colocated.grid.vectors[FORWARD][place.index];
                [vectors[0].xy(), vectors[2].xy()]
            });
        if !by_field {
            fields[1] = fields[0];
        }
        let scale = self.picture.layer.fraction.scale();
        for (direction, scale) in [scale, scale - 256].into_iter().enumerate() {
            let [top, bottom] =
                fields.map(|(x, y)| Vector::new((x * scale + 128) >> 8, (y * scale + 128) >> 8));
            self.picture.grid.vectors[direction][place.index] = [top, top, bottom, bottom];
        }
    }

    /// Predicts a macroblock from its vectors, for each field from the given directions.
    fn predict_interlaced(&mut self, place: Place, directions: [[bool; 2]; 2]) {
        let shape = self.picture.grid.macroblocks[place.index].shape;
        if shape == Shape::One {
            self.predict_whole(place, directions[0]);
            return;
        }
        let vectors = self
            .picture
            .grid
            .vectors
            .each_ref()
            .map(|all| all[place.index]);
        let four = shape != Shape::TwoFields;
        let width = if four { 8 } else { 16 };
        #[allow(clippy::needless_range_loop)]
        for block in 0..4 {
            let (side, lower) = (block % 2, block / 2);
            if side == 1 && !four {
                continue;
            }
            let displacements = |chroma: bool| {
                [FORWARD, BACKWARD].map(|direction| {
                    directions[lower][direction].then(|| {
                        let (x, y) = vectors[direction][block].xy();
                        if shape == Shape::Four {
                            let vector = if chroma {
                                chroma_vector((x, y))
                            } else {
                                (x, y)
                            };
                            Displacement::whole(vector)
                        } else if chroma {
                            into_field(lower, (halve(x), field_chroma(y)))
                        } else {
                            into_field(lower, (x, y))
                        }
                    })
                })
            };
            let luma = displacements(false);
            let chroma = displacements(true);
            // Lines of the frame, or of the field that is predicted.
            let (target, y) = if shape == Shape::Four {
                (Lines::All, place.row * 16 + lower * 8)
            } else {
                (Lines::field(lower == 1), place.row * 8)
            };
            for plane in 0..3 {
                let scale = if plane == 0 { 1 } else { 2 };
                self.predict_block(&Compensation {
                    plane,
                    x: (place.column * 16 + side * 8) / scale,
                    y: y / scale,
                    size: (width / scale, 8 / scale),
                    target,
                    vectors: if plane == 0 { luma } else { chroma },
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_vectors_choose_the_field_they_start_in() {
        let displacement = into_field(0, (3, 5));
        assert_eq!((displacement.lines, displacement.y), (Lines::Bottom, 1));
        let displacement = into_field(1, (3, 5));
        assert_eq!((displacement.lines, displacement.y), (Lines::Top, 5));
        let displacement = into_field(0, (0, -1));
        assert_eq!((displacement.lines, displacement.y), (Lines::Bottom, -1));
    }

    #[test]
    fn field_predictors_follow_the_majority() {
        let (same, opposite) = (Some((1, 8)), Some((5, 4)));
        assert_eq!(field_predictor([same, opposite, opposite]), (5, 4));
        assert_eq!(field_predictor([opposite, same, None]), (1, 8));
        assert_eq!(field_predictor([None, None, opposite]), (5, 4));
        assert_eq!(field_predictor([None; 3]), (0, 0));
        assert_eq!(
            field_predictor([Some((1, 0)), Some((3, 8)), Some((2, 1))]),
            (2, 1)
        );
    }

    #[test]
    fn frame_predictors_take_a_missing_vector_as_zero() {
        assert_eq!(frame_predictor([Some((4, 4)), None, Some((6, -2))]), (4, 0));
        assert_eq!(frame_predictor([None, Some((6, -2)), None]), (6, -2));
    }
}
