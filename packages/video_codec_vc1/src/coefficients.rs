//! Transform coefficients in the bitstream (SMPTE ST 421, 8.1.3 and 8.3.6).

use std::sync::LazyLock;

use crate::{
    bits::{BitReader, Vlc},
    tables::{self, AC_SETS, AcSet},
    transform::Block,
};

/// The decoding tables of all variable-length codes.
pub struct Codes {
    pub intra_pattern: Vlc,
    pub inter_pattern: [Vlc; 4],
    pub interlaced_pattern: [Vlc; 8],
    pub progressive_motion: [Vlc; 4],
    pub one_reference_motion: [Vlc; 4],
    pub two_reference_motion: [Vlc; 8],
    pub two_vector_pattern: [Vlc; 4],
    pub four_vector_pattern: [Vlc; 4],
    pub field_mode_mixed: [Vlc; 8],
    pub field_mode: [Vlc; 8],
    pub frame_mode_four: [Vlc; 4],
    pub frame_mode: [Vlc; 4],
    pub macroblock_transform: [Vlc; 3],
    pub block_transform: [Vlc; 3],
    pub subblock_pattern: [Vlc; 3],
    dc: [Vlc; 4],
    ac: [Vlc; 8],
}

pub static CODES: LazyLock<Codes> = LazyLock::new(|| {
    fn all<const N: usize>(tables: &[&[tables::Code]; N]) -> [Vlc; N] {
        tables.map(Vlc::new)
    }
    let [intra_pattern] = all(&tables::INTRA_CBPCY);
    Codes {
        intra_pattern,
        inter_pattern: all(&tables::INTER_CBPCY),
        interlaced_pattern: all(&tables::INTERLACED_CBPCY),
        progressive_motion: all(&tables::PROGRESSIVE_MV),
        one_reference_motion: all(&tables::ONE_REFERENCE_MV),
        two_reference_motion: all(&tables::TWO_REFERENCE_MV),
        two_vector_pattern: all(&tables::TWO_MV_PATTERN),
        four_vector_pattern: all(&tables::FOUR_MV_PATTERN),
        field_mode_mixed: all(&tables::FIELD_MIXED_MB_MODE),
        field_mode: all(&tables::FIELD_ONE_MV_MB_MODE),
        frame_mode_four: all(&tables::FRAME_FOUR_MV_MB_MODE),
        frame_mode: all(&tables::FRAME_MB_MODE),
        macroblock_transform: all(&tables::MACROBLOCK_TRANSFORM),
        block_transform: all(&tables::BLOCK_TRANSFORM),
        subblock_pattern: all(&tables::SUBBLOCK_PATTERN),
        dc: all(&tables::DC_DIFFERENTIAL),
        ac: std::array::from_fn(|index| Vlc::new(AC_SETS[index].codes)),
    }
});

/// The quantizer of a macroblock, ready for use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quantizer {
    scale: u8,
    /// Twice the quantizer, with the half step.
    double: u8,
    pub dc_step: u8,
    uniform: bool,
}

impl Quantizer {
    pub const fn new(quantizer: u32, half_step: bool, uniform: bool) -> Self {
        let scale = quantizer as u8;
        Self {
            scale,
            double: scale * 2 + half_step as u8,
            dc_step: match scale {
                0..=2 => 2 * scale,
                3 | 4 => 8,
                _ => scale / 2 + 6,
            },
            uniform,
        }
    }

    /// The step by which predictors of AC coefficients are scaled.
    pub const fn ac_step(self) -> u8 {
        self.double - 1
    }

    /// The value of a quantized coefficient.
    #[inline]
    pub fn restore(self, level: i32) -> i16 {
        let mut value = level * i32::from(self.double);
        if !self.uniform {
            value += level.signum() * i32::from(self.scale);
        }
        value.clamp(-2048, 2047) as i16
    }
}

/// The sizes of fixed-length coefficients, once they were given in a slice.
#[derive(Debug, Clone, Copy)]
pub struct Escape {
    /// Bits of levels and of runs.
    sizes: Option<(u32, u32)>,
    /// Which of the two codes for the level size holds (table 59 instead of table 60).
    conservative: bool,
}

impl Escape {
    pub const fn new(conservative: bool) -> Self {
        Self {
            sizes: None,
            conservative,
        }
    }

    fn read_sizes(self, bits: &mut BitReader<'_>) -> (u32, u32) {
        let level = if self.conservative {
            match bits.read(3) {
                0 => 8 + bits.read(2),
                size => size,
            }
        } else {
            let mut size = 2;
            while size < 8 && !bits.flag() {
                size += 1;
            }
            size
        };
        (level, 3 + bits.read(2))
    }
}

/// Reads the runs and levels of a block (figure 41) and puts each level where `place` says
/// for its index in scan order. `first` is the first index, `count` the size of the block.
#[inline]
pub fn read_levels(
    bits: &mut BitReader<'_>,
    set: usize,
    escape: &mut Escape,
    first: usize,
    count: usize,
    mut place: impl FnMut(usize, i32),
) {
    let codes = &CODES.ac[set];
    let set = &AC_SETS[set];
    let mut index = first;
    loop {
        let (run, level, last) = read_level(bits, codes, set, escape);
        index += run;
        if index >= count {
            // Damaged; what follows will be too, and ends with the data.
            return;
        }
        place(index, level);
        if last {
            return;
        }
        index += 1;
    }
}

#[inline]
fn read_level(
    bits: &mut BitReader<'_>,
    codes: &Vlc,
    set: &AcSet,
    escape: &mut Escape,
) -> (usize, i32, bool) {
    let signed = |bits: &mut BitReader<'_>, level: i32| if bits.flag() { -level } else { level };
    let index = codes.read(bits);
    if let Some(&(run, level)) = set.coefficients.get(usize::from(index)) {
        let level = signed(bits, i32::from(level));
        return (usize::from(run), level, index >= set.first_last);
    }
    let more_level = bits.flag();
    if more_level || bits.flag() {
        let index = codes.read(bits);
        let last = index >= set.first_last;
        // A second escape is damage.
        let (run, level) = set
            .coefficients
            .get(usize::from(index))
            .copied()
            .unwrap_or_default();
        let extra = |table: &[u8], at: usize| table.get(at).copied().unwrap_or_default();
        let (mut run, mut level) = (usize::from(run), level);
        if more_level {
            level += extra(set.delta_level[usize::from(last)], run);
        } else {
            let at = usize::from(level.saturating_sub(1));
            run += usize::from(extra(set.delta_run[usize::from(last)], at)) + 1;
        }
        return (run, signed(bits, i32::from(level)), last);
    }
    let last = bits.flag();
    let (level_bits, run_bits) = match escape.sizes {
        Some(sizes) => sizes,
        None => *escape.sizes.insert(escape.read_sizes(bits)),
    };
    let run = bits.read(run_bits) as usize;
    let negative = bits.flag();
    let level = bits.read(level_bits) as i32;
    (run, if negative { -level } else { level }, last)
}

/// Reads the difference of a DC coefficient from its predictor (figure 37).
pub fn read_dc_difference(
    bits: &mut BitReader<'_>,
    high: bool,
    chroma: bool,
    quantizer: Quantizer,
) -> i32 {
    const ESCAPE: u16 = 119;
    let code = CODES.dc[usize::from(high) * 2 + usize::from(chroma)].read(bits);
    if code == 0 {
        return 0;
    }
    // How many bits more fine quantizers have.
    let fine = match quantizer.scale {
        1 => 2,
        2 => 1,
        _ => 0,
    };
    let size = if code == ESCAPE {
        bits.read(8 + fine) as i32
    } else {
        (i32::from(code) << fine) + bits.read(fine) as i32 - ((1 << fine) - 1)
    };
    if bits.flag() { -size } else { size }
}

/// The quantized coefficients of an intra block from which neighbours are predicted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Border {
    pub dc: i16,
    /// The coefficients after the first in the first row and in the first column.
    pub row: [i16; 7],
    pub column: [i16; 7],
}

/// The borders of the blocks of a macroblock, and with which steps they were quantized.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Borders {
    pub blocks: [Border; 6],
    pub dc_step: u8,
    pub ac_step: u8,
}

/// Rescales a predictor from step `from` to step `to`, by table 74.
#[inline]
pub fn rescale(value: i16, from: u8, to: u8) -> i32 {
    let value = i32::from(value);
    if from == to || to == 0 {
        return value;
    }
    let to = i32::from(to);
    let reciprocal = ((1 << 18) + to / 2) / to;
    let product = (value * i32::from(from)).clamp(-2048, 2047);
    (product * reciprocal + 0x2_0000) >> 18
}

/// Whether nothing but the first coefficient is set.
pub fn only_dc(block: &Block) -> bool {
    block[1..].iter().all(|&value| value == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_follow_the_quantizer() {
        let step = |quantizer| Quantizer::new(quantizer, false, true).dc_step;
        assert_eq!([1, 2, 3, 4, 5, 8, 31].map(step), [2, 4, 8, 8, 8, 10, 21]);
        let uniform = Quantizer::new(5, true, true);
        assert_eq!((uniform.restore(3), uniform.restore(-3)), (33, -33));
        assert_eq!(uniform.ac_step(), 10);
        let other = Quantizer::new(5, false, false);
        assert_eq!((other.restore(3), other.restore(-3)), (35, -35));
        assert_eq!((other.restore(0), other.restore(-2000)), (0, -2048));
    }

    #[test]
    fn reciprocals_are_those_of_the_table() {
        // DQScale[7] = 37449 and DQScale[62] = 4228.
        assert_eq!(rescale(100, 8, 7), (800 * 37_449 + 0x2_0000) >> 18);
        assert_eq!(rescale(-30, 61, 62), (-1830 * 4228 + 0x2_0000) >> 18);
        assert_eq!(rescale(-5, 4, 4), -5);
    }

    #[test]
    fn a_code_with_every_escape_reads_back() {
        // High motion intra: code 0 is run 0, level 1 with bits 01; the escape is index 185.
        let set = &AC_SETS[0];
        let escape = set
            .codes
            .iter()
            .find(|code| usize::from(code.0) == set.coefficients.len());
        let &(_, code, length) = escape.unwrap();
        let mut text = String::from("010");
        let mut push = |bits: &str| text.push_str(bits);
        let escape = format!("{code:0width$b}", width = usize::from(length));
        // Mode 1: level 1 plus the largest level of run 0, negative.
        push(&format!("{escape}1011"));
        // Mode 3: not last, level size 4 (conservative), run size 3 bits, run 2, level -9.
        push(&format!("{escape}0001000001011001"));
        // Mode 3 again, last, run 1, level 5.
        push(&format!("{escape}00100100101"));
        let bytes: Vec<u8> = text
            .as_bytes()
            .chunks(8)
            .map(|chunk| {
                let byte = format!("{:0<8}", String::from_utf8_lossy(chunk));
                u8::from_str_radix(&byte, 2).unwrap()
            })
            .collect();
        let mut levels = Vec::new();
        let mut state = Escape::new(true);
        let mut bits = BitReader::new(&bytes);
        read_levels(&mut bits, 0, &mut state, 1, 64, |index, level| {
            levels.push((index, level));
        });
        let large = -(1 + i32::from(set.delta_level[0][0]));
        assert_eq!(levels, [(1, 1), (2, large), (5, -9), (7, 5)]);
        assert!(!bits.overrun());
    }

    #[test]
    fn runs_past_the_block_end_it() {
        let mut state = Escape::new(false);
        let mut count = 0;
        read_levels(
            &mut BitReader::new(&[0; 4]),
            0,
            &mut state,
            0,
            16,
            |_, _| count += 1,
        );
        assert!(count <= 16);
    }
}
