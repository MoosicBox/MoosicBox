//! Macroblocks of progressive P and B pictures (SMPTE ST 421, 8.3.5 and 8.4.5).

use crate::{
    bits::BitReader,
    coefficients::CODES,
    grid::{ALL_INTRA, Shape, Vector},
    picture_decoder::{BACKWARD, Compensation, Displacement, FORWARD, Place, SliceDecoder},
};

/// The difference of a motion vector from its predictor, and what is coded with it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Difference {
    x: i32,
    y: i32,
    intra: bool,
    /// Whether there are coefficients.
    more: bool,
}

pub fn median3(a: i32, b: i32, c: i32) -> i32 {
    a.max(b).min(a.min(b).max(c))
}

/// The mean of the middle two, rounded towards zero.
pub fn median4(values: [i32; 4]) -> i32 {
    let [a, b, c, d] = values;
    let largest = a.max(b).max(c).max(d);
    let smallest = a.min(b).min(c).min(d);
    (a + b + c + d - largest - smallest) / 2
}

/// One vector for up to four (figure 57); `None` with less than two.
pub fn combine(vectors: &[(i32, i32)]) -> Option<(i32, i32)> {
    let component = |component: fn(&(i32, i32)) -> i32| match *vectors {
        [ref a, ref b, ref c, ref d] => Some(median4([a, b, c, d].map(component))),
        [ref a, ref b, ref c] => Some(median3(component(a), component(b), component(c))),
        [ref a, ref b] => Some(i32::midpoint(component(a), component(b))),
        _ => None,
    };
    component(|vector| vector.0).zip(component(|vector| vector.1))
}

/// Wraps a sum into the range of vectors with `bits` bits.
pub const fn wrap(value: i32, bits: u32) -> i32 {
    let half = 1 << (bits - 1);
    ((value + half) & ((1 << bits) - 1)) - half
}

/// Halves a component for chroma, preferring half samples (`s_RndTbl`).
pub const fn halve(value: i32) -> i32 {
    (value + (value & 3 == 3) as i32) >> 1
}

/// The chroma vector of a luma vector.
pub const fn chroma_vector((x, y): (i32, i32)) -> (i32, i32) {
    (halve(x), halve(y))
}

/// Rounds quarter samples towards zero to half samples, for `FASTUVMC`.
pub const fn round_fast(value: i32) -> i32 {
    value - value % 2
}

impl SliceDecoder<'_, '_> {
    /// Table 29.
    pub fn progressive_p(&mut self, bits: &mut BitReader<'_>, place: Place) {
        let layer = self.picture.layer;
        let four = layer.motion.mixed && layer.four_vectors.flag(place.index, bits);
        let skipped = layer.skipped.flag(place.index, bits);
        self.picture.grid.macroblocks[place.index].smooth = true;
        if four {
            self.four_vectors(bits, place, skipped);
            return;
        }
        let difference = if skipped {
            Difference::default()
        } else {
            self.read_difference(bits)
        };
        if difference.intra {
            self.intra(bits, place, difference.more);
            return;
        }
        let vector = self.predict_vector(bits, place, None, FORWARD, true);
        let vector = self.add(vector, difference);
        self.set_vector(place, FORWARD, vector);
        self.predict_whole(place, [true, false]);
        if difference.more {
            self.residual(bits, place);
        }
    }

    /// An intra macroblock in a P or B picture.
    fn intra(&mut self, bits: &mut BitReader<'_>, place: Place, more: bool) {
        let layer = self.picture.layer;
        self.picture.grid.macroblocks[place.index].intra = ALL_INTRA;
        let (pattern, ac_prediction);
        if more {
            ac_prediction = bits.flag();
            pattern = CODES.inter_pattern[layer.pattern_table].read(bits) as u8;
            self.read_quantizer(bits);
        } else {
            self.read_quantizer(bits);
            ac_prediction = bits.flag();
            pattern = 0;
        }
        self.intra_macroblock(bits, place, pattern, ac_prediction);
    }

    /// The pattern, quantizer and coefficients of an inter macroblock.
    fn residual(&mut self, bits: &mut BitReader<'_>, place: Place) {
        let table = self.picture.layer.pattern_table;
        let pattern = CODES.inter_pattern[table].read(bits) as u8;
        self.read_quantizer(bits);
        self.inter_blocks(bits, place, pattern);
    }

    /// A macroblock with a vector for each luma block, some of which may be intra.
    fn four_vectors(&mut self, bits: &mut BitReader<'_>, place: Place, skipped: bool) {
        let layer = self.picture.layer;
        self.picture.grid.macroblocks[place.index].shape = Shape::Four;
        let pattern = if skipped {
            0
        } else {
            CODES.inter_pattern[layer.pattern_table].read(bits) as u8
        };
        let mut intra = 0_u8;
        let mut coded = pattern & 3;
        for block in 0..4 {
            let bit = 1 << (5 - block);
            let difference = if pattern & bit != 0 {
                self.read_difference(bits)
            } else {
                Difference::default()
            };
            if difference.more {
                coded |= bit;
            }
            if difference.intra {
                intra |= 1 << block;
                continue;
            }
            let vector = self.predict_vector(bits, place, Some(block), FORWARD, true);
            let vector = self.add(vector, difference);
            self.picture.grid.vectors[FORWARD][place.index][block] = vector;
        }
        if intra.count_ones() >= 3 {
            intra |= 0b11_0000;
        }
        self.picture.grid.macroblocks[place.index].intra = intra;
        self.predict_four(place, intra);
        if intra == 0 && coded == 0 {
            return;
        }
        self.read_quantizer(bits);
        self.begin_borders(place);
        let is_intra = |block: usize| intra >> block & 1 != 0;
        let predicted = (0..6).any(|block| is_intra(block) && self.has_predictor(place, block));
        let ac_prediction = predicted && bits.flag();
        let is_coded = |block: usize| coded >> (5 - block) & 1 != 0;
        let inter = (0..6).any(|block| is_coded(block) && !is_intra(block));
        let mut transforms = self.read_transforms(bits, u8::from(inter));
        for block in 0..6 {
            if is_intra(block) {
                self.intra_block(bits, place, block, is_coded(block), ac_prediction);
            } else if is_coded(block) {
                self.inter_block(bits, place, block, &mut transforms);
            }
        }
    }

    /// Table 30.
    pub fn progressive_b(&mut self, bits: &mut BitReader<'_>, place: Place) {
        let layer = self.picture.layer;
        let direct = layer.direct.flag(place.index, bits);
        let skipped = layer.skipped.flag(place.index, bits);
        let difference = if direct || skipped {
            Difference::default()
        } else {
            self.read_difference(bits)
        };
        if difference.intra {
            self.intra(bits, place, difference.more);
            return;
        }
        let directions = if direct {
            [true; 2]
        } else {
            self.read_directions(bits)
        };
        let mut vectors = self.direct_vectors(place);
        let mut more = difference.more;
        if !direct {
            let mut differences = [difference; 2];
            if directions == [true; 2] {
                differences[FORWARD] = Difference::default();
                if more {
                    differences[FORWARD] = self.read_difference(bits);
                    more = differences[FORWARD].more;
                }
            }
            for direction in [FORWARD, BACKWARD] {
                if directions[direction] {
                    let vector = self.predict_vector(bits, place, None, direction, false);
                    vectors[direction] = self.add(vector, differences[direction]);
                }
            }
        }
        for direction in [FORWARD, BACKWARD] {
            self.set_vector(place, direction, vectors[direction]);
        }
        self.predict_whole(place, directions);
        if !skipped && (direct || more) {
            self.residual(bits, place);
        }
    }

    /// `BMVTYPE` (table 57): whether prediction is forward and backward.
    pub fn read_directions(&self, bits: &mut BitReader<'_>) -> [bool; 2] {
        let late = self.picture.layer.fraction.at_least_half();
        match bits.ones(2) {
            0 => [!late, late],
            1 => [late, !late],
            _ => [true; 2],
        }
    }

    /// Figure 50.
    fn read_difference(&self, bits: &mut BitReader<'_>) -> Difference {
        const SIZES: [u32; 6] = [0, 2, 3, 4, 5, 8];
        const OFFSETS: [i32; 6] = [0, 1, 3, 7, 15, 31];
        let layer = self.picture.layer;
        let half = layer.motion.half;
        let index = CODES.progressive_motion[layer.motion_table].read(bits) + 1;
        let (more, index) = (index >= 37, index % 37);
        let scale = 1 + i32::from(half);
        let mut component = |index: usize| {
            let shorter = u32::from(half && index == 5);
            let value = bits.read(SIZES[index] - shorter) as i32;
            let size = (value >> 1) + OFFSETS[index];
            scale * if value & 1 != 0 { -size } else { size }
        };
        let (x, y) = match index {
            0 | 36 => (0, 0),
            35 => {
                let [x, y] = layer
                    .range
                    .map(|size| bits.read(size - u32::from(half)) as i32);
                (x * scale, y * scale)
            }
            _ => {
                let index = usize::from(index);
                let x = component(index % 6);
                (x, component(index / 6))
            }
        };
        Difference {
            x,
            y,
            intra: index == 36,
            more,
        }
    }

    const fn add(&self, predictor: (i32, i32), difference: Difference) -> Vector {
        let [x, y] = self.picture.layer.range;
        Vector::new(
            wrap(predictor.0 + difference.x, x),
            wrap(predictor.1 + difference.y, y),
        )
    }

    /// The vector of a block `left`, `right` or `up` of a macroblock, if it is in the slice.
    pub fn vector_at(
        &self,
        place: Place,
        (across, up): (isize, usize),
        block: usize,
        direction: usize,
    ) -> Option<Vector> {
        let grid = &self.picture.grid;
        let column = place.column.checked_add_signed(across)?;
        if column >= grid.columns || place.row - self.first_row < up {
            return None;
        }
        let index = (place.row - up) * grid.columns + column;
        Some(grid.vectors[direction][index][block])
    }

    /// The candidates A above, B beside it and C to the left (figures 51 to 53).
    pub fn candidates(
        &self,
        place: Place,
        block: Option<usize>,
        direction: usize,
        corner: usize,
    ) -> [Option<Vector>; 3] {
        let at = |across, up, block| self.vector_at(place, (across, up), block, direction);
        let first = place.column == 0;
        let last = place.column + 1 == self.picture.grid.columns;
        match block {
            None => [
                at(0, 1, 2),
                if last { at(-1, 1, corner) } else { at(1, 1, 2) },
                at(-1, 0, 1),
            ],
            Some(0) => [
                at(0, 1, 2),
                if first { at(0, 1, 3) } else { at(-1, 1, 3) },
                at(-1, 0, 1),
            ],
            Some(1) => [
                at(0, 1, 3),
                if last { at(0, 1, 2) } else { at(1, 1, 2) },
                at(0, 0, 0),
            ],
            Some(2) => [at(0, 0, 0), at(0, 0, 1), at(-1, 0, 3)],
            Some(_) => [at(0, 0, 1), at(0, 0, 0), at(0, 0, 2)],
        }
    }

    /// The predicted vector of a macroblock or of one of its luma blocks (8.3.5.3).
    fn predict_vector(
        &self,
        bits: &mut BitReader<'_>,
        place: Place,
        block: Option<usize>,
        direction: usize,
        hybrid: bool,
    ) -> (i32, i32) {
        let [a, b, c] = self
            .candidates(place, block, direction, 3)
            .map(|vector| vector.map(Vector::xy));
        let columns = self.picture.grid.columns;
        let (x, y) = match (a, b, c) {
            (Some(a), _, _) if columns == 1 => a,
            (Some(a), None, None) => a,
            (Some(a), b, c) => {
                let (b, c) = (b.unwrap_or_default(), c.unwrap_or_default());
                (median3(a.0, b.0, c.0), median3(a.1, b.1, c.1))
            }
            (None, _, c) => c.unwrap_or_default(),
        };
        let predictor = self.pull_back(place, block, (x, y));
        if hybrid && let (Some(a), Some(c)) = (a, c) {
            let far = |other: (i32, i32)| {
                (predictor.0 - other.0).abs() + (predictor.1 - other.1).abs() > 32
            };
            if far(a) || far(c) {
                return if bits.flag() { a } else { c };
            }
        }
        predictor
    }

    /// Keeps a predictor from pointing wholly outside of the picture (8.3.5.3.4).
    fn pull_back(&self, place: Place, block: Option<usize>, (x, y): (i32, i32)) -> (i32, i32) {
        let grid = &self.picture.grid;
        let least = if block.is_some() { -28 } else { -60 };
        let block = block.unwrap_or(0) as i32;
        let pull = |vector: i32, position: usize, half: i32, count: usize| {
            let position = position as i32 * 64 + half * 32;
            vector.clamp(least - position, count as i32 * 64 - 4 - position)
        };
        (
            pull(x, place.column, block % 2, grid.columns),
            pull(y, place.row, block / 2, grid.rows),
        )
    }

    /// The vector of the macroblock at the same place in the next reference (8.4.5.4).
    fn colocated(&self, place: Place) -> (i32, i32) {
        let Some(colocated) = self.picture.colocated else {
            return (0, 0);
        };
        let grid = colocated.grid;
        let (Some(macroblock), Some(vectors)) = (
            grid.macroblocks.get(place.index),
            grid.vectors[FORWARD].get(place.index),
        ) else {
            return (0, 0);
        };
        if macroblock.shape == Shape::One {
            return vectors[0].xy();
        }
        let mut inter = [(0, 0); 4];
        let mut count = 0;
        for (block, vector) in vectors.iter().enumerate() {
            if macroblock.intra >> block & 1 == 0 {
                inter[count] = vector.xy();
                count += 1;
            }
        }
        combine(&inter[..count]).unwrap_or_default()
    }

    /// Figure 69.
    fn direct_vectors(&self, place: Place) -> [Vector; 2] {
        let layer = self.picture.layer;
        let (x, y) = self.colocated(place);
        let scale = layer.fraction.scale();
        [scale, scale - 256].map(|scale| {
            let component = |value: i32| {
                if layer.motion.half {
                    2 * ((value * scale + 255) >> 9)
                } else {
                    (value * scale + 128) >> 8
                }
            };
            let (x, y) = self.pull_back(place, None, (component(x), component(y)));
            Vector::new(x, y)
        })
    }

    /// Predicts a macroblock with one vector in each direction.
    pub fn predict_whole(&mut self, place: Place, directions: [bool; 2]) {
        let vectors: [Option<(i32, i32)>; 2] = std::array::from_fn(|direction| {
            directions[direction].then(|| self.picture.grid.vectors[direction][place.index][0].xy())
        });
        let mut request = Compensation {
            plane: 0,
            x: place.column * 16,
            y: place.row * 16,
            size: (16, 16),
            target: self.picture.lines,
            vectors: vectors.map(|vector| vector.map(Displacement::whole)),
        };
        self.predict_block(&request);
        let chroma = vectors.map(|vector| vector.map(chroma_vector));
        if let Some((x, y)) = chroma[FORWARD] {
            self.picture.grid.macroblocks[place.index].chroma = Vector::new(x, y);
        }
        request.x /= 2;
        request.y /= 2;
        request.size = (8, 8);
        request.vectors = chroma.map(|vector| vector.map(|vector| self.chroma_position(vector)));
        for plane in 1..3 {
            request.plane = plane;
            self.predict_block(&request);
        }
    }

    /// A chroma vector, rounded if the stream wants it fast.
    const fn chroma_position(&self, (x, y): (i32, i32)) -> Displacement {
        Displacement::whole(if self.picture.fast_chroma {
            (round_fast(x), round_fast(y))
        } else {
            (x, y)
        })
    }

    /// Predicts the inter blocks of a macroblock with four vectors.
    fn predict_four(&mut self, place: Place, intra: u8) {
        let mut inter = [(0, 0); 4];
        let mut count = 0;
        for block in 0..4 {
            if intra >> block & 1 != 0 {
                continue;
            }
            let (x, y) = self.picture.grid.vectors[FORWARD][place.index][block].xy();
            inter[count] = (x, y);
            count += 1;
            self.predict_block(&Compensation {
                plane: 0,
                x: place.column * 16 + block % 2 * 8,
                y: place.row * 16 + block / 2 * 8,
                size: (8, 8),
                target: self.picture.lines,
                vectors: [Some(Displacement::whole((x, y))), None],
            });
        }
        let Some(vector) = combine(&inter[..count]) else {
            return;
        };
        let (x, y) = chroma_vector(vector);
        self.picture.grid.macroblocks[place.index].chroma = Vector::new(x, y);
        for plane in 1..3 {
            self.predict_block(&Compensation {
                plane,
                x: place.column * 8,
                y: place.row * 8,
                size: (8, 8),
                target: self.picture.lines,
                vectors: [Some(self.chroma_position((x, y))), None],
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn medians() {
        assert_eq!(median3(5, -2, 3), 3);
        assert_eq!(median3(1, 1, 9), 1);
        assert_eq!(median4([4, 1, 9, -3]), 2);
        assert_eq!(median4([-4, -1, -9, 3]), -2);
        assert_eq!(combine(&[(3, -3), (4, -4)]), Some((3, -3)));
        assert_eq!(combine(&[(3, -3)]), None);
    }

    #[test]
    fn sums_wrap_into_the_range() {
        assert_eq!(wrap(255, 9), 255);
        assert_eq!(wrap(256, 9), -256);
        assert_eq!(wrap(-257, 9), 255);
        assert_eq!(wrap(511 - 3, 9), -4);
    }

    #[test]
    fn chroma_prefers_half_samples() {
        assert_eq!(
            [0, 1, 2, 3, 4, 5, -1, -2, -3].map(halve),
            [0, 0, 1, 2, 2, 2, 0, -1, -2]
        );
        assert_eq!(
            [0, 1, 2, 3, -1, -2, -3].map(round_fast),
            [0, 0, 2, 2, 0, -2, -2]
        );
    }
}
