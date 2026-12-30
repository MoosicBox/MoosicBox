//! Downmix factors, transmitted as indices into the table of clause D.11.

use crate::{
    DtsError,
    bits::BitReader,
    fixed::mul,
    tables::{DMIX, DMIX_INVERSE},
};

/// The first index of a scale factor: scaling is limited to -40 dB.
const FIRST_SCALE: usize = 40;

const INVALID: DtsError = DtsError::Invalid("downmix factor");

/// Reads the scaling of an `XXCH` downmix as the Q16 factor that undoes it.
pub fn read_inverse_scale(bits: &mut BitReader<'_>) -> Result<i32, DtsError> {
    // Six bits index every fourth entry; zero stands for silence.
    let index = (bits.read_usize(6)? * 4)
        .checked_sub(4 + FIRST_SCALE)
        .ok_or(INVALID)?;
    let inverse = DMIX_INVERSE.get(index).ok_or(INVALID)?;
    Ok(inverse.cast_signed())
}

/// Reads an `XXCH` downmix factor in Q15.
pub fn read_factor(bits: &mut BitReader<'_>) -> Result<i32, DtsError> {
    let positive = bits.flag()?;
    let code = bits.read_usize(6)?;
    let magnitude = if code == 0 {
        0
    } else {
        i32::from(*DMIX.get(code * 4 - 4).ok_or(INVALID)?)
    };
    Ok(if positive { magnitude } else { -magnitude })
}

/// The scaling a lossless channel set applied to a channel it is mixed into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scale {
    /// The factor in Q15.
    pub factor: i32,
    /// The factor that undoes it, in Q16.
    pub inverse: i32,
}

/// Reads a downmix scale of a lossless channel set (clause C.9).
pub fn read_lossless_scale(bits: &mut BitReader<'_>) -> Result<Scale, DtsError> {
    let positive = bits.flag()?;
    let index = bits.read_usize(8)?.checked_sub(1).ok_or(INVALID)?;
    let factor = i32::from(*DMIX.get(index).ok_or(INVALID)?);
    let inverse = index
        .checked_sub(FIRST_SCALE)
        .and_then(|index| DMIX_INVERSE.get(index))
        .ok_or(INVALID)?
        .cast_signed();
    Ok(if positive {
        Scale { factor, inverse }
    } else {
        Scale {
            factor: -factor,
            inverse: -inverse,
        }
    })
}

/// Reads a downmix factor of a lossless channel set, combined with the inverse of the scale of
/// the channel it applies to, in Q15.
pub fn read_lossless_factor(bits: &mut BitReader<'_>, scale: Scale) -> Result<i32, DtsError> {
    let positive = bits.flag()?;
    let Some(index) = bits.read_usize(8)?.checked_sub(1) else {
        return Ok(0);
    };
    let magnitude = i32::from(*DMIX.get(index).ok_or(INVALID)?);
    // The sign of the scale doesn't count.
    let factor = mul(magnitude, scale.inverse.abs(), 16);
    Ok(if positive { factor } else { -factor })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn unity_is_the_last_entry() {
        // 1.0 with a positive sign: index 240, code 241.
        let word = (0b1_1111_0001_u16 << 7).to_be_bytes();
        let scale = read_lossless_scale(&mut BitReader::new(&word)).unwrap();
        assert_eq!(scale.factor, 32_768);
        assert_eq!(scale.inverse, 65_536);
        let factor = read_lossless_factor(&mut BitReader::new(&word), scale).unwrap();
        assert_eq!(factor, 32_768);
        let word = [61 << 2];
        assert_eq!(
            read_inverse_scale(&mut BitReader::new(&word)).unwrap(),
            65_536
        );
    }

    #[test]
    fn scales_below_the_limit_are_errors() {
        let word = (0b1_0000_0010_u16 << 7).to_be_bytes();
        assert!(read_lossless_scale(&mut BitReader::new(&word)).is_err());
        assert!(read_inverse_scale(&mut BitReader::new(&[10 << 2])).is_err());
    }
}
