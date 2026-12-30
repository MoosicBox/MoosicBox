//! The inverse transforms (SMPTE ST 421, annex A).

/// A block of 8 by 8 values, row by row. Smaller blocks use the stride of 8 too.
pub type Block = [i16; 64];

/// One 8-point transform, of eight values and their rounding.
#[inline]
const fn eight(v: [i32; 8]) -> ([i32; 4], [i32; 4]) {
    let (sum, difference) = (12 * (v[0] + v[4]), 12 * (v[0] - v[4]));
    let (large, small) = (16 * v[2] + 6 * v[6], 6 * v[2] - 16 * v[6]);
    let even = [
        sum + large,
        difference + small,
        difference - small,
        sum - large,
    ];
    let odd = [
        16 * v[1] + 15 * v[3] + 9 * v[5] + 4 * v[7],
        15 * v[1] - 4 * v[3] - 16 * v[5] - 9 * v[7],
        9 * v[1] - 16 * v[3] + 4 * v[5] + 15 * v[7],
        4 * v[1] - 9 * v[3] + 15 * v[5] - 16 * v[7],
    ];
    (even, odd)
}

#[inline]
const fn four(v: [i32; 4]) -> [i32; 4] {
    let (sum, difference) = (17 * (v[0] + v[2]), 17 * (v[0] - v[2]));
    let (large, small) = (22 * v[1] + 10 * v[3], 10 * v[1] - 22 * v[3]);
    [
        sum + large,
        difference + small,
        difference - small,
        sum - large,
    ]
}

/// Transforms the block of `width` by `height`, each 4 or 8, that starts at `at`.
pub fn inverse(block: &mut Block, at: usize, width: usize, height: usize) {
    // All eight columns of eight rows, so that the second pass can run over them side by side.
    let mut between = [[0_i32; 8]; 8];
    for (row, between) in between.iter_mut().take(height).enumerate() {
        let source = &block[at + row * 8..][..width];
        if source.iter().all(|&value| value == 0) {
            continue;
        }
        let value = |index: usize| i32::from(source[index]);
        if width == 8 {
            let (even, odd) = eight(std::array::from_fn(value));
            for index in 0..4 {
                between[index] = (even[index] + odd[index] + 4) >> 3;
                between[7 - index] = (even[index] - odd[index] + 4) >> 3;
            }
        } else {
            for (target, value) in between.iter_mut().zip(four(std::array::from_fn(value))) {
                *target = (value + 4) >> 3;
            }
        }
    }
    let mut result = [[0_i32; 8]; 8];
    if height == 8 {
        for column in 0..8 {
            let (even, odd) = eight(std::array::from_fn(|row| between[row][column]));
            for index in 0..4 {
                result[index][column] = (even[index] + odd[index] + 64) >> 7;
                result[7 - index][column] = (even[index] - odd[index] + 65) >> 7;
            }
        }
    } else {
        for column in 0..8 {
            let values = four(std::array::from_fn(|row| between[row][column]));
            for (row, value) in result.iter_mut().zip(values) {
                row[column] = (value + 64) >> 7;
            }
        }
    }
    for (row, result) in result.iter().take(height).enumerate() {
        for (target, &value) in block[at + row * 8..][..width].iter_mut().zip(result) {
            *target = value as i16;
        }
    }
}

/// What [`inverse`] makes of a lone first coefficient: the same value everywhere.
pub const fn inverse_flat(value: i16, width: usize, height: usize) -> i16 {
    let (first, second) = (
        if width == 8 { 12 } else { 17 },
        if height == 8 { 12 } else { 17 },
    );
    let between = (first * value as i32 + 4) >> 3;
    ((second * between + 64) >> 7) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    const T8: [[i32; 8]; 8] = [
        [12, 12, 12, 12, 12, 12, 12, 12],
        [16, 15, 9, 4, -4, -9, -15, -16],
        [16, 6, -6, -16, -16, -6, 6, 16],
        [15, -4, -16, -9, 9, 16, 4, -15],
        [12, -12, -12, 12, 12, -12, -12, 12],
        [9, -16, 4, 15, -15, -4, 16, -9],
        [6, -16, 16, -6, -6, 16, -16, 6],
        [4, -9, 15, -16, 16, -15, 9, -4],
    ];
    const T4: [[i32; 4]; 4] = [
        [17, 17, 17, 17],
        [22, 10, -10, -22],
        [17, -17, -17, 17],
        [10, -22, 22, -10],
    ];

    fn factor(size: usize, frequency: usize, position: usize) -> i32 {
        if size == 8 {
            T8[frequency][position]
        } else {
            T4[frequency][position]
        }
    }

    /// The matrix products of the specification.
    fn slow(block: &Block, at: usize, width: usize, height: usize) -> Block {
        let mut result = *block;
        let mut between = [[0; 8]; 8];
        for (row, between) in between.iter_mut().take(height).enumerate() {
            for (column, between) in between.iter_mut().take(width).enumerate() {
                let sum: i32 = (0..width)
                    .map(|k| i32::from(block[at + row * 8 + k]) * factor(width, k, column))
                    .sum();
                *between = (sum + 4) >> 3;
            }
        }
        for row in 0..height {
            for column in 0..width {
                let sum: i32 = (0..height)
                    .map(|k| between[k][column] * factor(height, k, row))
                    .sum();
                let extra = i32::from(height == 8 && row >= 4);
                result[at + row * 8 + column] = ((sum + 64 + extra) >> 7) as i16;
            }
        }
        result
    }

    #[test]
    fn fast_and_slow_transforms_agree() {
        let mut seed = 1_u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            ((seed >> 16) as i16 % 400) - 200
        };
        for (at, width, height) in [
            (0, 8, 8),
            (0, 8, 4),
            (32, 8, 4),
            (0, 4, 8),
            (4, 4, 8),
            (0, 4, 4),
            (36, 4, 4),
        ] {
            for _ in 0..50 {
                let block: Block = std::array::from_fn(|_| next());
                let mut fast = block;
                inverse(&mut fast, at, width, height);
                assert_eq!(fast, slow(&block, at, width, height));
            }
        }
    }

    #[test]
    fn flat_blocks_are_short_cuts() {
        for value in [-2048, -100, -1, 1, 7, 500, 2047] {
            for (width, height) in [(8, 8), (8, 4), (4, 8), (4, 4)] {
                let mut block = [0; 64];
                block[0] = value;
                inverse(&mut block, 0, width, height);
                let flat = inverse_flat(value, width, height);
                for row in 0..height {
                    assert_eq!(block[row * 8..][..width], [flat; 8][..width]);
                }
            }
        }
    }
}
