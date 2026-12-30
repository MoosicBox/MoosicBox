//! Fixed-point helpers.
//!
//! Lossless streams carry the difference to the decoded core, so the core has to come out bit
//! for bit as in the encoder: every rounding and clipping step here is part of the format.

/// Shifts right by `bits`, rounding to nearest with halves up.
pub const fn round_shift(value: i64, bits: u32) -> i64 {
    if bits == 0 {
        value
    } else {
        (value + (1 << (bits - 1))) >> bits
    }
}

/// Limits a value to 24 bits, the range of every core sample.
#[allow(clippy::cast_possible_truncation)]
pub const fn clip24(value: i64) -> i32 {
    if value > 0x7f_ffff {
        0x7f_ffff
    } else if value < -0x80_0000 {
        -0x80_0000
    } else {
        value as i32
    }
}

/// Multiplies by a factor with `bits` fractional bits, rounding to nearest.
#[allow(clippy::cast_possible_truncation)]
pub fn mul(a: i32, b: i32, bits: u32) -> i32 {
    round_shift(i64::from(a) * i64::from(b), bits) as i32
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn rounds_halves_up() {
        assert_eq!(round_shift(3, 1), 2);
        assert_eq!(round_shift(-3, 1), -1);
        assert_eq!(round_shift(-3, 0), -3);
        assert_eq!(mul(1 << 22, 3, 23), 2);
    }

    #[test]
    fn clips_to_24_bits() {
        assert_eq!(clip24(i64::MAX), 8_388_607);
        assert_eq!(clip24(i64::MIN), -8_388_608);
        assert_eq!(clip24(-5), -5);
    }
}
