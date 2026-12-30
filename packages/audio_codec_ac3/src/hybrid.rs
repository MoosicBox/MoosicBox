//! The adaptive hybrid transform (clause E.2.4): where a channel changes little, a second
//! transform across the six blocks of a syncframe, with quantizers of its own.

use std::f64::consts::{FRAC_1_SQRT_2, PI, SQRT_2};

use moosicbox_audio_pipeline::Result;

use crate::{bits::BitReader, corrupt, tables::BINS, vectors};

pub use crate::enhanced::BLOCKS;

/// The mantissas of one channel in every block of a syncframe.
pub type Mantissas = [[f64; BINS]; BLOCKS];

/// The first pointer of quantizers for single mantissas; the ones below are for vectors.
const SCALAR: u8 = 8;

/// Bits of a mantissa, by pointer less [`SCALAR`] (table E.2.2).
pub const BITS: [u8; 12] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 14, 16];

/// How codes without a gain become mantissas: `x + ax` (table E.2.6), as 16-bit fractions.
const PLAIN: [i16; 12] = [
    0x1249, 0x0889, 0x0421, 0x0208, 0x0102, 0x0081, 0x0040, 0x0020, 0x0010, 0x0008, 0x0002, 0,
];

/// The same for the codes of large mantissas with gains of 2 and 4: `x + ax + b`, with `b`
/// for positive and for negative `x`.
const LARGE: [[(i16, i16, i16); 9]; 2] = [
    [
        (-0x2aab, 0x4000, -0x1555),
        (-0x36db, 0x4000, -0x2db7),
        (-0x3bbc, 0x4000, -0x3777),
        (-0x3def, 0x4000, -0x3bdf),
        (-0x3efc, 0x4000, -0x3df8),
        (-0x3f7f, 0x4000, -0x3efe),
        (-0x3fc0, 0x4000, -0x3f7f),
        (-0x3fe0, 0x4000, -0x3fc0),
        (-0x3ff0, 0x4000, -0x3fe0),
    ],
    [
        (-0x1249, 0x2000, -0x0492),
        (-0x199a, 0x2000, -0x1333),
        (-0x1ce7, 0x2000, -0x19ce),
        (-0x1e7a, 0x2000, -0x1cf4),
        (-0x1f3e, 0x2000, -0x1e7d),
        (-0x1fa0, 0x2000, -0x1f3f),
        (-0x1fd0, 0x2000, -0x1fa0),
        (-0x1fe8, 0x2000, -0x1fd0),
        (-0x1ff4, 0x2000, -0x1fe8),
    ],
];

fn fraction(value: i16) -> f64 {
    f64::from(value) / 32_768.0
}

/// Reads a channel's mantissas in `start..end` and undoes the second transform. Bins without
/// bits stay 0.
pub fn read(
    bits: &mut BitReader<'_>,
    pointers: &[u8; BINS],
    start: usize,
    end: usize,
) -> Result<Box<Mantissas>> {
    let mut mantissas = Box::new([[0.0; BINS]; BLOCKS]);
    let mode = bits.read(2)?;
    let gains = read_gains(bits, &pointers[start..end], mode)?;
    let mut gains = gains.into_iter();
    let cosines = cosines();
    for bin in start..end {
        let pointer = pointers[bin];
        let spectrum = match pointer {
            0 => continue,
            1..SCALAR => read_vector(bits, pointer)?.map(fraction),
            _ => {
                let gain = if has_gain(pointer, mode) {
                    gains.next().unwrap_or(0)
                } else {
                    0
                };
                let mut spectrum = [0.0; BLOCKS];
                for value in &mut spectrum {
                    *value = read_scalar(bits, usize::from(pointer - SCALAR), gain)?;
                }
                spectrum
            }
        };
        for (block, cosines) in mantissas.iter_mut().zip(&cosines) {
            block[bin] = spectrum.iter().zip(cosines).map(|(x, cos)| x * cos).sum();
        }
    }
    Ok(mantissas)
}

/// What every coefficient adds to every block (clause E.2.4.5).
#[allow(clippy::cast_precision_loss)] // small numbers
pub fn cosines() -> [[f64; BLOCKS]; BLOCKS] {
    std::array::from_fn(|block| {
        std::array::from_fn(|index| {
            let scale = if index == 0 { FRAC_1_SQRT_2 } else { 1.0 };
            SQRT_2 * scale * ((index * (2 * block + 1)) as f64 * PI / 12.0).cos()
        })
    })
}

/// Whether mantissas with `pointer` have a gain in `mode` (table E.2.3).
pub const fn has_gain(pointer: u8, mode: u32) -> bool {
    let end = match mode {
        0 => return false,
        1 => 12,
        _ => 17,
    };
    pointer >= SCALAR && pointer < end
}

/// The gains of all bins that have one, as powers of two.
fn read_gains(bits: &mut BitReader<'_>, pointers: &[u8], mode: u32) -> Result<Vec<u8>> {
    let with_gain = |pointer: &&u8| has_gain(**pointer, mode);
    let count = pointers.iter().filter(with_gain).count();
    let mut gains = Vec::with_capacity(count + 2);
    while gains.len() < count {
        if mode < 3 {
            // A gain of 2 or of 4.
            gains.push(if bits.flag()? {
                [1, 2][mode as usize - 1]
            } else {
                0
            });
        } else {
            let group = bits.read_u8(5)?;
            if group >= 27 {
                return Err(corrupt("a reserved group of gains"));
            }
            gains.extend([group / 9, group / 3 % 3, group % 3]);
        }
    }
    Ok(gains)
}

fn read_vector(bits: &mut BitReader<'_>, pointer: u8) -> Result<[i16; BLOCKS]> {
    Ok(match pointer {
        1 => vectors::TWO_BITS[bits.index(2)?],
        2 => vectors::THREE_BITS[bits.index(3)?],
        3 => vectors::FOUR_BITS[bits.index(4)?],
        4 => vectors::FIVE_BITS[bits.index(5)?],
        5 => vectors::SEVEN_BITS[bits.index(7)?],
        6 => vectors::EIGHT_BITS[bits.index(8)?],
        _ => vectors::NINE_BITS[bits.index(9)?],
    })
}

/// A code of `width` bits as a two's complement fraction.
fn read_fraction(bits: &mut BitReader<'_>, width: u8) -> Result<f64> {
    let code = bits.read(width.into())? << (32 - u32::from(width));
    Ok(f64::from(code.cast_signed()) / f64::from(1_u32 << 31))
}

/// The next mantissa of the quantizer `index`, with a gain of `2^gain` (table E.2.5).
fn read_scalar(bits: &mut BitReader<'_>, index: usize, gain: u8) -> Result<f64> {
    let width = BITS[index];
    let x = read_fraction(bits, width - gain)?;
    if gain == 0 {
        return Ok(fraction(PLAIN[index]).mul_add(x, x));
    }
    if x > -1.0 {
        return Ok(x / f64::from(1 << gain));
    }
    // The lowest code stands for a large mantissa that follows.
    let x = read_fraction(bits, width - 2 + gain)?;
    let (a, positive, negative) = LARGE[usize::from(gain) - 1][index];
    let b = if x >= 0.0 { positive } else { negative };
    Ok(fraction(a).mul_add(x, x) + fraction(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the mantissa that `code`, of `width` bits, stands for.
    fn scalar(pointer: u8, gain: u8, code: u32, width: u32) -> f64 {
        let data = (code << (32 - width)).to_be_bytes();
        let mut bits = BitReader::new(&data);
        let value = read_scalar(&mut bits, usize::from(pointer - SCALAR), gain).unwrap();
        // All of it was read.
        assert!(bits.skip(32 - width as usize).is_ok() && bits.skip(1).is_err());
        value
    }

    #[test]
    fn codes_without_gain_are_spread_evenly_around_zero() {
        for (pointer, width) in (SCALAR..).zip(BITS).take(8) {
            let levels = f64::from((1_u32 << width) - 1);
            let half = 1_i32 << (width - 1);
            for code in 1 - half..half {
                let bits = code.cast_unsigned() & ((1 << width) - 1);
                let value = scalar(pointer, 0, bits, width.into());
                let expected = 2.0 * f64::from(code) / levels;
                // The constants are rounded to 16 bits, by up to 1.53e-5.
                assert!(
                    (value - expected).abs() < 1.6e-5,
                    "{pointer}: {code}: {value}"
                );
            }
        }
    }

    /// Every code with a gain, against the points that table E.2.5 of TS 102 366 gives.
    #[test]
    fn codes_with_a_gain_have_the_points_of_the_standard() {
        for (pointer, width) in (SCALAR..17).zip(BITS) {
            for gain in 1..=2 {
                let small = u32::from(width - gain);
                let large = u32::from(width - 2 + gain);
                // 2^(m - gain) - 1 points with a step of 1 / 2^(m - 1), exactly. The largest is
                // 1/4 for 3 bits and a gain of 2, and 0 for a gain of 4, which leaves 1 bit.
                let half = 1_i32 << (small - 1);
                let step = 1.0 / f64::from(1_u32 << (width - 1));
                for code in 1 - half..half {
                    let bits = code.cast_unsigned() & ((1 << small) - 1);
                    let value = scalar(pointer, gain, bits, small);
                    let expected = f64::from(code) * step;
                    assert!(
                        (value - expected).abs() < 1e-12,
                        "{pointer}, {gain}: {code}: {value}, not {expected}"
                    );
                }
                // The lowest code is the tag of 2^(m - 2 + gain) large points, half of them on
                // each side. They start at 1/2 or 1/4, which is `b` for x = 0 in table E.2.6.
                let tag = 1 << (small - 1) << large;
                let first = 1.0 / f64::from(1_u32 << gain);
                let step = if gain == 1 {
                    1.0 / f64::from((1_u32 << (width - 1)) - 1)
                } else {
                    3.0 / f64::from((1_u32 << (width + 1)) - 2)
                };
                for code in 0..1_u32 << (large - 1) {
                    let expected = f64::from(code).mul_add(step, first);
                    let up = scalar(pointer, gain, tag | code, small + large);
                    let down = !code & ((1 << large) - 1);
                    let down = scalar(pointer, gain, tag | down, small + large);
                    // `a` and `b` are rounded to 16 bits, by up to 1.53e-5 each.
                    for (value, expected) in [(up, expected), (down, -expected)] {
                        assert!(
                            (value - expected).abs() < 3.1e-5,
                            "{pointer}, {gain}: {code}: {value}, not {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_constant_channel_has_only_the_first_coefficient() {
        for cosines in cosines() {
            assert!((cosines[0] - 1.0).abs() < 1e-12);
        }
        for a in 0..BLOCKS {
            for b in 0..BLOCKS {
                let product: f64 = cosines().iter().map(|block| block[a] * block[b]).sum();
                let expected = if a == b { 6.0 } else { 0.0 };
                assert!((product - expected).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn reserved_groups_of_gains_are_corrupt() {
        let mut pointers = [0; BINS];
        pointers[0] = 8;
        for group in 0..32_u8 {
            let data = [3 << 6 | group << 1, 0, 0, 0, 0, 0];
            let read = read(&mut BitReader::new(&data), &pointers, 0, 1);
            assert_eq!(read.is_ok(), group < 27);
        }
    }
}
