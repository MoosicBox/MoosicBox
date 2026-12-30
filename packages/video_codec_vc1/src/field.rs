//! Macroblocks of field pictures (SMPTE ST 421, 10.3 and 10.4).

use crate::{
    bits::BitReader,
    coefficients::CODES,
    frame::Lines,
    grid::{ALL_INTRA, Shape, Vector},
    interlaced::Difference,
    picture::Kind,
    picture_decoder::{BACKWARD, Compensation, Displacement, FORWARD, Place, SliceDecoder},
    progressive::{chroma_vector, combine, median3, round_fast, wrap},
};

/// Vectors into the field of one parity, and those that take their place in the other.
const SAME: usize = 0;
const OPPOSITE: usize = 1;

/// How vectors into the nearer of two fields are lengthened for the farther one: short ones
/// more than long ones (figure 119).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stretch {
    /// The scale of short and of long vectors, in 256ths.
    scales: [i32; 2],
    /// Below which size a horizontal or vertical component is short.
    short: [i32; 2],
    /// What is added to long ones.
    offset: [i32; 2],
}

impl Stretch {
    const fn new(scales: [i32; 2], short: [i32; 2], offset: [i32; 2]) -> Self {
        Self {
            scales,
            short,
            offset,
        }
    }

    /// Lengthens one component, 0 the horizontal and 1 the vertical.
    const fn apply(&self, value: i32, component: usize) -> i32 {
        let size = value.abs();
        if size > [255, 63][component] {
            value
        } else if size < self.short[component] {
            (value * self.scales[0]) >> 8
        } else {
            ((value * self.scales[1]) >> 8) + value.signum() * self.offset[component]
        }
    }
}

/// How a predictor for one of two reference fields is made from a vector into the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Scaling {
    /// For the nearer field, in 256ths.
    shrink: i32,
    /// For the farther field.
    stretch: Stretch,
    /// The farther field is the one of the other parity.
    opposite_farther: bool,
}

/// Table 113: the other parity is one field away, the same parity in the field before it.
const NEAR_OPPOSITE: [Scaling; 4] = [
    scaling(128, Stretch::new([512, 219], [32, 8], [37, 10])),
    scaling(192, Stretch::new([341, 236], [48, 12], [20, 5])),
    scaling(213, Stretch::new([307, 242], [53, 13], [14, 4])),
    scaling(224, Stretch::new([293, 245], [56, 14], [11, 3])),
];

/// Table 114: the other parity is the first field of the same frame.
const SAME_FRAME: [Scaling; 4] = [
    scaling(128, Stretch::new([512, 219], [32, 8], [37, 10])),
    scaling(64, Stretch::new([1024, 204], [16, 4], [52, 13])),
    scaling(43, Stretch::new([1536, 200], [11, 3], [56, 14])),
    scaling(32, Stretch::new([2048, 198], [8, 2], [58, 15])),
];

/// Table 115: the same parity is the nearer one, in the next frame.
const NEAR_SAME: [Scaling; 4] = [
    farther_opposite(171, Stretch::new([384, 230], [43, 11], [26, 7])),
    farther_opposite(205, Stretch::new([320, 239], [51, 13], [17, 4])),
    farther_opposite(219, Stretch::new([299, 244], [55, 14], [12, 3])),
    farther_opposite(228, Stretch::new([288, 246], [57, 14], [10, 3])),
];

const fn scaling(shrink: i32, stretch: Stretch) -> Scaling {
    Scaling {
        shrink,
        stretch,
        opposite_farther: false,
    }
}

const fn farther_opposite(shrink: i32, stretch: Stretch) -> Scaling {
    Scaling {
        shrink,
        stretch,
        opposite_farther: true,
    }
}

/// How far the references of a field are, forward and backward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Distances([Scaling; 2]);

impl Distances {
    /// Of a P field whose frame has the given `REFDIST`.
    pub fn of_p(distance: u32, second: bool) -> Self {
        let table = if second { &SAME_FRAME } else { &NEAR_OPPOSITE };
        Self([table[distance.min(3) as usize]; 2])
    }

    /// Of a B field that is `fraction` 256ths of the way between frames `distance` apart
    /// (10.4.6.2 and 10.4.6.3).
    pub fn of_b(fraction: i32, distance: u32, second: bool) -> Self {
        let distance = distance.min(1 << 16) as i32;
        let before = (fraction * distance) >> 8;
        let after = (distance - before - 1).max(0);
        let [before, after] = [before, after].map(|distance| distance.clamp(0, 3) as usize);
        if second {
            // Backward, the fields lie as those before a first field do.
            Self([SAME_FRAME[before], NEAR_OPPOSITE[after]])
        } else {
            Self([NEAR_OPPOSITE[before], NEAR_SAME[after]])
        }
    }
}

/// What the neighbours say about a vector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Predictor {
    /// The predictors for the fields of the same and of the other parity.
    vectors: [(i32, i32); 2],
    /// More neighbours refer to the field of the other parity, or as many.
    opposite: bool,
    /// The neighbours above and to the left, for either field.
    above: Option<[(i32, i32); 2]>,
    left: Option<[(i32, i32); 2]>,
}

/// The type of a macroblock in a field picture (tables 111 and 112).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
struct Mode {
    intra: bool,
    four: bool,
    differential: bool,
    coded: bool,
}

impl Mode {
    const fn new(code: u16) -> Self {
        Self {
            intra: code < 2,
            four: code > 5,
            differential: code == 3 || code == 5,
            coded: matches!(code, 1 | 4 | 5 | 7),
        }
    }
}

impl SliceDecoder<'_, '_> {
    /// Table 94.
    pub fn field_p(&mut self, bits: &mut BitReader<'_>, place: Place) {
        self.picture.grid.macroblocks[place.index].smooth = true;
        let mode = self.read_field_mode(bits);
        if mode.intra {
            self.field_intra(bits, place, mode.coded);
            return;
        }
        if mode.four {
            self.field_four(bits, place, FORWARD);
        } else {
            let difference = self.read_optional_difference(bits, mode.differential);
            let vector = self.field_vector(bits, place, None, FORWARD, difference);
            self.set_vector(place, FORWARD, vector);
        }
        self.predict_field(place, [true, false]);
        let pattern = self.read_interlaced_pattern(bits, mode.coded);
        self.interlaced_residual(bits, place, pattern);
    }

    /// Table 95.
    pub fn field_b(&mut self, bits: &mut BitReader<'_>, place: Place) {
        let layer = self.picture.layer;
        let mode = self.read_field_mode(bits);
        if mode.intra {
            self.field_intra(bits, place, mode.coded);
            return;
        }
        let forward = layer.forward.flag(place.index, bits);
        let mut directions = [forward, !forward];
        let mut direct = false;
        if !forward && !mode.four {
            // Table 110.
            match bits.ones(2) {
                0 => {}
                1 => {
                    direct = true;
                    directions = [true; 2];
                }
                _ => directions = [true; 2],
            }
        }
        if direct {
            self.field_direct(place);
        } else if mode.four {
            let direction = usize::from(!forward);
            self.fill_direction(place, 1 - direction);
            self.field_four(bits, place, direction);
        } else {
            let both = directions == [true; 2];
            let second = both && bits.flag();
            let first = self.read_optional_difference(bits, mode.differential);
            let differences = if both {
                [first, self.read_optional_difference(bits, second)]
            } else {
                [first; 2]
            };
            for direction in [FORWARD, BACKWARD] {
                if directions[direction] {
                    let difference = differences[direction];
                    let vector = self.field_vector(bits, place, None, direction, difference);
                    self.set_vector(place, direction, vector);
                } else {
                    self.fill_direction(place, direction);
                }
            }
        }
        self.predict_field(place, directions);
        let pattern = self.read_interlaced_pattern(bits, mode.coded);
        self.interlaced_residual(bits, place, pattern);
    }

    fn read_field_mode(&self, bits: &mut BitReader<'_>) -> Mode {
        let layer = self.picture.layer;
        let tables = if layer.motion.mixed {
            &CODES.field_mode_mixed
        } else {
            &CODES.field_mode
        };
        Mode::new(tables[layer.mode_table].read(bits))
    }

    fn field_intra(&mut self, bits: &mut BitReader<'_>, place: Place, coded: bool) {
        self.picture.grid.macroblocks[place.index].intra = ALL_INTRA;
        self.read_quantizer(bits);
        let ac_prediction = bits.flag();
        let pattern = self.read_interlaced_pattern(bits, coded);
        self.intra_macroblock(bits, place, pattern, ac_prediction);
    }

    fn two_references(&self) -> bool {
        self.picture.layer.kind == Kind::B || self.picture.layer.two_references
    }

    fn read_optional_difference(&self, bits: &mut BitReader<'_>, present: bool) -> Difference {
        if present {
            self.read_field_difference(bits, self.two_references())
        } else {
            Difference::default()
        }
    }

    /// Reads a vector for each luma block.
    fn field_four(&mut self, bits: &mut BitReader<'_>, place: Place, direction: usize) {
        let table = self.picture.layer.four_vector_table;
        self.picture.grid.macroblocks[place.index].shape = Shape::Four;
        let differing = CODES.four_vector_pattern[table].read(bits);
        for block in 0..4 {
            let present = differing >> (3 - block) & 1 != 0;
            let difference = self.read_optional_difference(bits, present);
            let vector = self.field_vector(bits, place, Some(block), direction, difference);
            self.picture.grid.vectors[direction][place.index][block] = vector;
        }
    }

    /// Fills the vectors of a direction that a B macroblock does not use with the predictor.
    fn fill_direction(&mut self, place: Place, direction: usize) {
        let predictor = self.field_predictor(place, None, direction);
        let (x, y) = predictor.vectors[usize::from(predictor.opposite)];
        let vector = Vector {
            opposite: predictor.opposite,
            ..Vector::new(x, y)
        };
        self.set_vector(place, direction, vector);
    }

    /// Scales a vector into the field of one parity for the other one, `to`.
    fn rescale_vector(&self, (x, y): (i32, i32), to: usize, direction: usize) -> (i32, i32) {
        let scaling = &self.picture.distances.0[direction];
        if (to == OPPOSITE) != scaling.opposite_farther {
            return ((x * scaling.shrink) >> 8, (y * scaling.shrink) >> 8);
        }
        let [range_x, range_y] = self.picture.layer.range.map(|bits| 1 << (bits - 1));
        let half = range_y / 2;
        let bias = i32::from(to == OPPOSITE && self.is_bottom());
        (
            scaling.stretch.apply(x, 0).clamp(-range_x, range_x - 1),
            scaling
                .stretch
                .apply(y, 1)
                .clamp(bias - half, half - 1 + bias),
        )
    }

    fn is_bottom(&self) -> bool {
        self.picture.lines == Lines::Bottom
    }

    /// Figures 117 and 118.
    fn field_predictor(&self, place: Place, block: Option<usize>, direction: usize) -> Predictor {
        let two = self.two_references();
        let mut counts = [0; 2];
        // Neighbours above and left of the current macroblock count unless they are intra;
        // blocks of this one always do.
        let positions = self.neighbour_macroblocks(place, block);
        let candidates = self.candidates(place, block, direction, 2);
        let [above, corner, left] = std::array::from_fn(|index| {
            let vector = candidates[index]?;
            if self.picture.grid.macroblocks[positions[index]].intra != 0 {
                return None;
            }
            let field = usize::from(vector.opposite);
            counts[field] += 1;
            let mut fields = [vector.xy(); 2];
            if two {
                fields[1 - field] = self.rescale_vector(vector.xy(), 1 - field, direction);
            }
            Some(fields)
        });
        // Without a row above, only the vector to the left is left.
        let corner = if candidates[0].is_none() || self.picture.grid.columns == 1 {
            None
        } else {
            corner
        };
        let all = [above, corner, left];
        let count = all.iter().flatten().count();
        let vectors = if count < 2 {
            all.into_iter().flatten().next().unwrap_or_default()
        } else {
            let [a, b, c] = all.map(Option::unwrap_or_default);
            [SAME, OPPOSITE].map(|field| {
                (
                    median3(a[field].0, b[field].0, c[field].0),
                    median3(a[field].1, b[field].1, c[field].1),
                )
            })
        };
        Predictor {
            vectors,
            opposite: counts[SAME] <= counts[OPPOSITE],
            above,
            left,
        }
    }

    /// The indexes of the macroblocks with the candidates of
    /// [`candidates`](Self::candidates), or of this one where there is none.
    fn neighbour_macroblocks(&self, place: Place, block: Option<usize>) -> [usize; 3] {
        let columns = self.picture.grid.columns;
        let at = |across: isize, up: usize| {
            place
                .index
                .checked_sub(up * columns)
                .and_then(|index| index.checked_add_signed(across))
                .unwrap_or(place.index)
        };
        let first = place.column == 0;
        let last = place.column + 1 == columns;
        match block {
            None => [at(0, 1), if last { at(-1, 1) } else { at(1, 1) }, at(-1, 0)],
            Some(0) => [
                at(0, 1),
                if first { at(0, 1) } else { at(-1, 1) },
                at(-1, 0),
            ],
            Some(1) => [at(0, 1), if last { at(0, 1) } else { at(1, 1) }, at(0, 0)],
            Some(2) => [at(0, 0), at(0, 0), at(-1, 0)],
            Some(_) => [at(0, 0); 3],
        }
    }

    /// Predicts a vector, with the hybrid choice in P fields, and adds its difference
    /// (10.3.5.4.3.5 and 10.3.5.4.4.1).
    fn field_vector(
        &self,
        bits: &mut BitReader<'_>,
        place: Place,
        block: Option<usize>,
        direction: usize,
        difference: Difference,
    ) -> Vector {
        let layer = self.picture.layer;
        let two = self.two_references();
        let predictor = self.field_predictor(place, block, direction);
        let opposite = if two {
            predictor.opposite != difference.other_field
        } else {
            !layer.farther_reference
        };
        let field = usize::from(opposite);
        let mut vector = predictor.vectors[field];
        if layer.kind == Kind::P
            && let (Some(above), Some(left)) = (predictor.above, predictor.left)
        {
            let limit = if layer.motion.half { 16 } else { 32 };
            let far =
                |other: (i32, i32)| (vector.0 - other.0).abs() + (vector.1 - other.1).abs() > limit;
            if far(above[field]) || far(left[field]) {
                vector = if bits.flag() {
                    above[field]
                } else {
                    left[field]
                };
            }
        }
        let [range_x, range_y] = layer.range;
        let bias = i32::from(opposite && self.is_bottom());
        let y = wrap(vector.1 + difference.y - bias, range_y - u32::from(two)) + bias;
        Vector {
            opposite,
            ..Vector::new(wrap(vector.0 + difference.x, range_x), y)
        }
    }

    /// Figures 125 and 126.
    fn field_direct(&mut self, place: Place) {
        let mut vector = Vector::default();
        let mut half = false;
        if let Some(colocated) = self.picture.colocated
            && let Some(vectors) = colocated.grid.vectors[FORWARD].get(place.index)
            && colocated.grid.macroblocks[place.index].intra == 0
        {
            half = colocated.grid.half;
            vector = if colocated.grid.macroblocks[place.index].shape == Shape::Four {
                one_of_four(*vectors, |same, opposite| opposite > same)
            } else {
                vectors[0]
            };
        }
        let scale = self.picture.layer.fraction.scale();
        let (rounding, shift) = if self.picture.layer.motion.half {
            (255, 9)
        } else {
            (128, 8)
        };
        let unit = if half { 2 } else { 1 };
        for (direction, scale) in [scale, scale - 256].into_iter().enumerate() {
            let component = |value: i16| (i32::from(value) * unit * scale + rounding) >> shift;
            let scaled = Vector {
                opposite: vector.opposite,
                ..Vector::new(component(vector.x), component(vector.y))
            };
            self.set_vector(place, direction, scaled);
        }
    }

    /// A vector as the place it points to in the field it refers to.
    fn field_displacement(&self, vector: Vector) -> Displacement {
        let bottom = self.is_bottom();
        let source = bottom != vector.opposite;
        // Lines of the bottom field stand half a line lower than those of the top field.
        let shift = match (vector.opposite, bottom) {
            (false, _) => 0,
            (true, false) => -2,
            (true, true) => 2,
        };
        let (x, y) = vector.xy();
        Displacement {
            source: usize::from(source),
            lines: Lines::field(source),
            x,
            y: y + shift,
        }
    }

    /// Predicts a macroblock from its vectors.
    fn predict_field(&mut self, place: Place, directions: [bool; 2]) {
        let four = self.picture.grid.macroblocks[place.index].shape == Shape::Four;
        let unit = if self.picture.layer.motion.half { 2 } else { 1 };
        let vectors = self.picture.grid.vectors.each_ref().map(|all| {
            all[place.index].map(|vector| Vector {
                x: vector.x * unit,
                y: vector.y * unit,
                ..vector
            })
        });
        let mut request = Compensation {
            plane: 0,
            x: place.column * 16,
            y: place.row * 16,
            size: (16, 16),
            target: self.picture.lines,
            vectors: [None; 2],
        };
        let at = |decoder: &Self, block: usize| {
            [FORWARD, BACKWARD].map(|direction| {
                directions[direction].then(|| decoder.field_displacement(vectors[direction][block]))
            })
        };
        if four {
            for block in 0..4 {
                let vectors = at(self, block);
                self.predict_block(&Compensation {
                    x: request.x + block % 2 * 8,
                    y: request.y + block / 2 * 8,
                    size: (8, 8),
                    vectors,
                    ..request
                });
            }
        } else {
            request.vectors = at(self, 0);
            self.predict_block(&request);
        }

        let chroma = vectors.map(|vectors| {
            let vector = if four {
                // Figure 123: with as many of either, those into the field of this parity.
                one_of_four(vectors, |same, opposite| opposite > same)
            } else {
                vectors[0]
            };
            let (x, y) = chroma_vector(vector.xy());
            Vector {
                opposite: vector.opposite,
                ..Vector::new(x, y)
            }
        });
        let direction = usize::from(!directions[FORWARD]);
        self.picture.grid.macroblocks[place.index].chroma = chroma[direction];
        request.x /= 2;
        request.y /= 2;
        request.size = (8, 8);
        for direction in [FORWARD, BACKWARD] {
            let mut vector = chroma[direction];
            if self.picture.fast_chroma {
                vector = Vector {
                    opposite: vector.opposite,
                    ..Vector::new(
                        round_fast(i32::from(vector.x)),
                        round_fast(i32::from(vector.y)),
                    )
                };
            }
            request.vectors[direction] =
                directions[direction].then(|| self.field_displacement(vector));
        }
        for plane in 1..3 {
            request.plane = plane;
            self.predict_block(&request);
        }
    }
}

/// One vector for four, of those into the field that `choose` picks by how many of them refer
/// to the field of the same and of the other parity.
fn one_of_four(vectors: [Vector; 4], choose: impl Fn(usize, usize) -> bool) -> Vector {
    let crossing = vectors.iter().filter(|vector| vector.opposite).count();
    let opposite = choose(4 - crossing, crossing);
    let mut chosen = [(0, 0); 4];
    let mut count = 0;
    for vector in vectors {
        if vector.opposite == opposite {
            chosen[count] = vector.xy();
            count += 1;
        }
    }
    let (x, y) = combine(&chosen[..count]).unwrap_or_default();
    Vector {
        opposite,
        ..Vector::new(x, y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretching_joins_up_at_the_zones() {
        let Scaling { stretch, .. } = NEAR_OPPOSITE[0];
        assert_eq!(stretch.apply(10, 0), 20);
        assert_eq!(stretch.apply(-10, 0), -20);
        assert_eq!(stretch.apply(31, 0), 62);
        assert_eq!(stretch.apply(32, 0), 64);
        assert_eq!(stretch.apply(300, 0), 300);
        assert_eq!(stretch.apply(7, 1), 14);
        assert_eq!(stretch.apply(8, 1), 16);
        assert_eq!(stretch.apply(64, 1), 64);
    }

    #[test]
    fn distances_of_b_fields_split_that_of_their_reference() {
        assert_eq!(
            Distances::of_b(128, 2, false).0,
            [NEAR_OPPOSITE[1], NEAR_SAME[0]]
        );
        assert_eq!(
            Distances::of_b(128, 0, true).0,
            [SAME_FRAME[0], NEAR_OPPOSITE[0]]
        );
        assert_eq!(Distances::of_p(9, true).0, [SAME_FRAME[3]; 2]);
    }

    #[test]
    fn four_vectors_follow_the_majority_of_fields() {
        let vector = |x, y, opposite| Vector { x, y, opposite };
        let two_and_two = [
            vector(1, 1, false),
            vector(9, 9, true),
            vector(4, -4, false),
            vector(9, 9, true),
        ];
        let choose = |same, opposite| opposite > same;
        assert_eq!(one_of_four(two_and_two, choose), vector(2, -1, false));
        let three = [
            vector(1, 1, true),
            vector(5, 5, true),
            vector(7, 0, true),
            vector(0, 0, false),
        ];
        assert_eq!(one_of_four(three, choose), vector(5, 1, true));
    }
}
