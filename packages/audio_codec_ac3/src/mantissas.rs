//! Mantissas and what stands in for them (clause 6.3).

use moosicbox_audio_pipeline::Result;

use crate::{bits::BitReader, corrupt};

/// Bits of the asymmetrically quantized mantissas, by bit allocation pointer less 6
/// (table 6.18).
const BITS: [u8; 10] = [5, 6, 7, 8, 9, 10, 11, 12, 14, 16];

/// Reads one block's mantissas. Those of 3, 5, and 11 levels come in groups that go on from
/// one channel to the next.
#[derive(Debug, Default)]
pub struct Mantissas {
    three: Group,
    five: Group,
    eleven: Group,
}

/// The members of a group not used yet, the next one last.
#[derive(Debug, Default)]
struct Group {
    values: [f64; 3],
    left: usize,
}

impl Group {
    /// The next of `size` mantissas of `levels` levels in a group of `bits` bits.
    fn next(
        &mut self,
        bits: &mut BitReader<'_>,
        width: usize,
        levels: u32,
        size: usize,
    ) -> Result<f64> {
        if self.left == 0 {
            let mut code = bits.read(width)?;
            for value in &mut self.values[..size] {
                *value = symmetric(code % levels, levels);
                code /= levels;
            }
            if code > 0 {
                return Err(corrupt("a reserved group of mantissas"));
            }
            self.left = size;
        }
        self.left -= 1;
        Ok(self.values[self.left])
    }
}

/// The value of `code` when `levels` levels are spread evenly around zero (tables 6.19 to
/// 6.23).
fn symmetric(code: u32, levels: u32) -> f64 {
    (f64::from(code) - f64::from(levels / 2)) * 2.0 / f64::from(levels)
}

impl Mantissas {
    /// The next mantissa, with the precision `pointer` (1 to 15) stands for.
    pub fn next(&mut self, bits: &mut BitReader<'_>, pointer: u8) -> Result<f64> {
        let mut single = |width, levels| {
            let code = bits.read(width)?;
            if code >= levels {
                return Err(corrupt("a reserved mantissa"));
            }
            Ok(symmetric(code, levels))
        };
        match pointer {
            0 => Ok(0.0),
            1 => self.three.next(bits, 5, 3, 3),
            2 => self.five.next(bits, 7, 5, 3),
            3 => single(3, 7),
            4 => self.eleven.next(bits, 7, 11, 2),
            5 => single(4, 15),
            _ => {
                let width = BITS[usize::from(pointer - 6).min(BITS.len() - 1)];
                let code = bits.read(width.into())?;
                // Two's complement, as a fraction.
                let left_aligned = (code << (32 - u32::from(width))).cast_signed();
                Ok(f64::from(left_aligned) / f64::from(1_u32 << 31))
            }
        }
    }
}

/// The noise that stands in for mantissas without bits, where the encoder asks for it: the
/// same for the same stream.
#[derive(Debug, Clone, Copy)]
pub struct Dither(u32);

impl Dither {
    pub const fn new() -> Self {
        Self(1)
    }

    /// Uniform between -0.707 and 0.707.
    pub fn next(&mut self) -> f64 {
        self.uniform() * 0.707
    }

    /// Noise with a power of 1.
    pub fn unit(&mut self) -> f64 {
        self.uniform() * 3.0_f64.sqrt()
    }

    /// Uniform between -1 and 1.
    fn uniform(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(self.0.cast_signed() >> 8) / f64::from(1_u32 << 23)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::float_cmp)] // exact values

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn groups_go_on_where_they_were_left() {
        // A triplet of 3 levels (codes 2, 1, 0), a pair of 11 (10, 5), a 15 (14), and a
        // triplet of 5 (0, 2, 4).
        let codes: [(u32, u32); 4] = [(2 * 9 + 3, 5), (10 * 11 + 5, 7), (14, 4), (2 * 5 + 4, 7)];
        let word = codes
            .iter()
            .fold(0_u32, |word, (code, width)| word << width | code);
        let data = (word << 9).to_be_bytes();
        let mut bits = BitReader::new(&data);
        let mut mantissas = Mantissas::default();
        let mut next = |pointer| mantissas.next(&mut bits, pointer).unwrap();
        assert_eq!(next(1), 2.0 / 3.0);
        assert_eq!(next(4), 10.0 / 11.0);
        assert_eq!(next(1), 0.0);
        assert_eq!(next(5), 14.0 / 15.0);
        assert_eq!(next(2), -4.0 / 5.0);
        assert_eq!(next(1), -2.0 / 3.0);
        assert_eq!(next(4), 0.0);
        assert_eq!(next(2), 0.0);
        assert_eq!(next(2), 4.0 / 5.0);
        assert_eq!(next(0), 0.0);
    }

    #[test]
    fn other_mantissas_are_fractions() {
        for (pointer, width) in (6..=15).zip(BITS) {
            let data = (1_u32 << 31 | 1 << (32 - 2 * u32::from(width).min(16))).to_be_bytes();
            let mut bits = BitReader::new(&data);
            let mut mantissas = Mantissas::default();
            assert_eq!(mantissas.next(&mut bits, pointer).unwrap(), -1.0);
            let least = 2.0_f64.powi(1 - i32::from(width));
            assert_eq!(mantissas.next(&mut bits, pointer).unwrap(), least);
        }
    }

    #[test]
    fn codes_without_a_value_are_corrupt() {
        for (pointer, bits) in [
            (1, 27 << 3),
            (2, 125 << 1),
            (3, 7 << 5),
            (4, 121 << 1),
            (5, 0xf0),
        ] {
            let error = Mantissas::default().next(&mut BitReader::new(&[bits]), pointer);
            assert!(error.is_err(), "{pointer}");
        }
        assert!(
            Mantissas::default()
                .next(&mut BitReader::new(&[0]), 9)
                .is_ok()
        );
        assert!(
            Mantissas::default()
                .next(&mut BitReader::new(&[0]), 10)
                .is_err()
        );
    }

    #[test]
    fn dither_is_spread_around_zero() {
        let mut dither = Dither::new();
        let values: Vec<f64> = (0..10_000).map(|_| dither.next()).collect();
        let mean = values.iter().sum::<f64>() / 1e4;
        let power = values.iter().map(|x| x * x).sum::<f64>() / 1e4;
        assert!(mean.abs() < 0.02, "{mean}");
        assert!((power - 0.5 / 3.0).abs() < 0.01, "{power}");
        assert!(values.iter().all(|x| x.abs() <= 0.707));
    }
}
