//! Subband coding shared by the core and its channel extensions: the per-channel coding
//! parameters, the side information of a subframe, and the samples themselves.

use std::ops::Range;

use crate::{
    DtsError,
    bits::BitReader,
    fixed::{clip24, mul, round_shift},
    huffman::{BOOKS, Book},
    tables,
};

/// Subbands of the core filter bank.
pub const BANDS: usize = 32;
/// Subbands of the 96 kHz filter bank.
pub const WIDE_BANDS: usize = 64;
/// Samples per subband in a subsubframe.
pub const BLOCK: usize = 8;
/// The order of the adaptive prediction.
pub const HISTORY: usize = 4;
/// Most samples per subband in a frame.
pub const MAX_SAMPLES: usize = 128;

static ADPCM: &[u8; 4096 * 8] = include_bytes!("vq/adpcm.bin");
static HIGH_FREQUENCY: &[u8; 1024 * 32] = include_bytes!("vq/high_frequency.bin");

/// The four Q13 prediction coefficients of a 12-bit index.
fn prediction_coefficients(index: u16) -> [i32; HISTORY] {
    let entry = &ADPCM[usize::from(index) * 8..][..8];
    std::array::from_fn(|i| i32::from(i16::from_le_bytes([entry[2 * i], entry[2 * i + 1]])))
}

/// The samples of a 10-bit high frequency vector, in sixteenths.
pub fn high_frequency_vector(index: u32) -> impl Iterator<Item = i32> {
    HIGH_FREQUENCY[index as usize * 32..][..32]
        .iter()
        .map(|&byte| i32::from(byte.cast_signed()))
}

pub fn scale_vector_sample(element: i32, scale: i32) -> i32 {
    clip24(round_shift(i64::from(element) * i64::from(scale), 4))
}

/// The subband samples of one channel, each band preceded by the history its prediction needs.
#[derive(Debug, Clone)]
pub struct Samples {
    data: Vec<i32>,
}

impl Samples {
    const STRIDE: usize = HISTORY + MAX_SAMPLES;

    pub fn new(bands: usize) -> Self {
        Self {
            data: vec![0; bands * Self::STRIDE],
        }
    }

    /// The samples of a band in this frame.
    pub fn band(&self, band: usize) -> &[i32] {
        &self.data[band * Self::STRIDE + HISTORY..(band + 1) * Self::STRIDE]
    }

    pub fn band_mut(&mut self, band: usize) -> &mut [i32] {
        &mut self.data[band * Self::STRIDE + HISTORY..(band + 1) * Self::STRIDE]
    }

    /// Clears the samples of the bands in this frame, leaving the history.
    pub fn clear(&mut self, bands: Range<usize>) {
        for band in bands {
            self.band_mut(band).fill(0);
        }
    }

    pub fn clear_history(&mut self) {
        for band in self.data.as_chunks_mut::<{ Self::STRIDE }>().0 {
            band[..HISTORY].fill(0);
        }
    }

    /// Keeps the end of a frame of `count` samples as the history of the next one.
    pub fn save_history(&mut self, count: usize) {
        for band in self.data.as_chunks_mut::<{ Self::STRIDE }>().0 {
            band.copy_within(count..count + HISTORY, 0);
        }
    }

    /// Adds the prediction to a band's difference samples.
    pub fn predict(&mut self, band: usize, index: u16, samples: Range<usize>) {
        let coefficients = prediction_coefficients(index);
        let band = &mut self.data[band * Self::STRIDE..(band + 1) * Self::STRIDE];
        for n in samples {
            let sum = coefficients
                .iter()
                .enumerate()
                .map(|(i, &factor)| i64::from(factor) * i64::from(band[HISTORY + n - 1 - i]))
                .sum();
            let prediction = clip24(round_shift(sum, 13));
            band[HISTORY + n] = clip24(i64::from(band[HISTORY + n]) + i64::from(prediction));
        }
    }
}

/// How the indices of a subband's samples are packed.
#[derive(Debug, Clone, Copy)]
pub enum Packing {
    Huffman(&'static Book),
    /// Four samples of this many levels in one code of this many bits.
    Block {
        levels: u32,
        bits: u32,
    },
    Linear {
        bits: u32,
    },
}

const BLOCK_CODES: [(u32, u32); 7] = [
    (3, 7),
    (5, 10),
    (7, 12),
    (9, 13),
    (13, 15),
    (17, 17),
    (25, 19),
];

impl Packing {
    /// The packing without entropy coding, for allocations from 1.
    pub fn plain(allocation: u8) -> Self {
        BLOCK_CODES.get(usize::from(allocation) - 1).map_or_else(
            || Self::Linear {
                bits: u32::from(allocation) - 3,
            },
            |&(levels, bits)| Self::Block { levels, bits },
        )
    }

    /// The packing a codebook selector chooses (table 5-26), for allocations from 1.
    pub fn select(allocation: u8, select: u8) -> Self {
        BOOKS
            .samples
            .get(usize::from(allocation) - 1)
            .and_then(|books| books.get(usize::from(select)))
            .map_or_else(|| Self::plain(allocation), Self::Huffman)
    }

    pub const fn is_huffman(self) -> bool {
        matches!(self, Self::Huffman(_))
    }

    /// Reads the indices of one block of samples.
    #[allow(clippy::cast_possible_wrap)]
    pub fn read(self, bits: &mut BitReader<'_>) -> Result<[i32; BLOCK], DtsError> {
        let mut indices = [0; BLOCK];
        match self {
            Self::Huffman(book) => {
                for index in &mut indices {
                    *index = book.read(bits)?;
                }
            }
            Self::Linear { bits: width } => {
                for index in &mut indices {
                    *index = bits.read_signed(width)?;
                }
            }
            Self::Block {
                levels,
                bits: width,
            } => {
                for group in indices.as_chunks_mut::<4>().0 {
                    let mut code = bits.read(width)?;
                    for index in group {
                        *index = (code % levels) as i32 - ((levels - 1) / 2) as i32;
                        code /= levels;
                    }
                    if code != 0 {
                        return Err(DtsError::Invalid("block code"));
                    }
                }
            }
        }
        Ok(indices)
    }
}

/// A quantizer step combined with a scale factor, normalized to 23 significant bits
/// (table 6-16).
#[derive(Debug, Clone, Copy)]
pub struct Step {
    factor: i64,
    shift: u32,
}

impl Step {
    pub fn new(step: u32, scale: i32) -> Self {
        let factor = i64::from(step) * i64::from(scale);
        let excess = (64 - factor.leading_zeros()).saturating_sub(23).min(22);
        Self {
            factor: factor >> excess,
            shift: 22 - excess,
        }
    }

    pub fn scale(self, index: i32) -> i32 {
        clip24(round_shift(i64::from(index) * self.factor, self.shift))
    }
}

/// Reads one scale factor index. Huffman coded indices are differences to `previous`.
pub fn read_scale(bits: &mut BitReader<'_>, book: u8, previous: &mut i32) -> Result<i32, DtsError> {
    if let Some(book) = BOOKS.scale.get(usize::from(book)) {
        *previous += book.read(bits)?;
    } else {
        #[allow(clippy::cast_possible_wrap)]
        let index = bits.read(u32::from(book) + 1)? as i32;
        *previous = index;
    }
    let table: &[u32] = if book == 6 {
        &tables::SCALE_7BIT
    } else {
        &tables::SCALE_6BIT
    };
    lookup(table, *previous)
}

/// Looks up a table entry, all of which fit in 31 bits.
#[allow(clippy::cast_possible_wrap)]
pub fn lookup(table: &[u32], index: i32) -> Result<i32, DtsError> {
    usize::try_from(index)
        .ok()
        .and_then(|index| table.get(index))
        .map(|&value| value as i32)
        .ok_or(DtsError::Invalid("scale factor index"))
}

/// Reads the scale factor of a joint subband, in Q17.
pub fn read_joint_scale(bits: &mut BitReader<'_>, book: u8) -> Result<i32, DtsError> {
    let index = if let Some(book) = BOOKS.scale.get(usize::from(book)) {
        book.read(bits)?
    } else {
        #[allow(clippy::cast_possible_wrap)]
        let index = bits.read(u32::from(book) + 1)? as i32;
        index
    };
    lookup(&tables::JOINT_SCALE, index + 64)
}

pub fn scale_joint_sample(sample: i32, scale: i32) -> i32 {
    clip24(round_shift(i64::from(sample) * i64::from(scale), 17))
}

/// Reads a scale factor book selector.
pub fn read_scale_book(bits: &mut BitReader<'_>, valid: u8) -> Result<u8, DtsError> {
    #[allow(clippy::cast_possible_truncation)]
    let book = bits.read(3)? as u8;
    if book > valid {
        return Err(DtsError::Invalid("scale factor code book"));
    }
    Ok(book)
}

/// Checks the word that ends a subsubframe or subframe.
pub fn check_sync(bits: &mut BitReader<'_>) -> Result<(), DtsError> {
    if bits.read(16)? == 0xffff {
        Ok(())
    } else {
        Err(DtsError::Invalid("subframe sync word"))
    }
}

const ADJUSTMENTS: [i32; 4] = [4_194_304, 4_718_592, 5_242_880, 6_029_312];

/// How one channel is coded in this frame (tables 5-21, 6-18 and 6-23).
#[derive(Debug, Clone, Copy, Default)]
pub struct Coding {
    /// Coded subbands (`nSUBS`).
    pub bands: usize,
    /// The first subband coded as high frequency vectors (`nVQSUB`).
    pub vector_start: usize,
    /// The channel high subbands are copied from.
    joint_source: Option<usize>,
    transition_book: usize,
    pub scale_book: u8,
    allocation_book: usize,
    select: [u8; 10],
    /// Scale factor adjustments in Q22, for allocations with a Huffman book.
    adjust: [i32; 10],
}

/// Reads the coding parameters of the channels in `codings[range]`. Joint coding sources count
/// from the channel `joint_base`.
#[allow(clippy::cast_possible_truncation)]
pub fn read_codings(
    bits: &mut BitReader<'_>,
    codings: &mut [Coding],
    range: Range<usize>,
    joint_base: usize,
) -> Result<(), DtsError> {
    let end = range.end;
    let set = &mut codings[range];
    set.fill(Coding::default());
    for coding in &mut *set {
        coding.bands = bits.read_usize(5)? + 2;
        if coding.bands > BANDS {
            return Err(DtsError::Invalid("subband count"));
        }
    }
    for coding in &mut *set {
        coding.vector_start = bits.read_usize(5)? + 1;
    }
    for coding in &mut *set {
        let source = bits.read_usize(3)?.checked_sub(1);
        coding.joint_source = source.map(|source| joint_base + source);
        if coding.joint_source.is_some_and(|source| source >= end) {
            return Err(DtsError::Invalid("joint coding source"));
        }
    }
    for coding in &mut *set {
        coding.transition_book = bits.read_usize(2)?;
    }
    for coding in &mut *set {
        coding.scale_book = read_scale_book(bits, 6)?;
    }
    for coding in &mut *set {
        coding.allocation_book = bits.read_usize(3)?;
        if coding.allocation_book == 7 {
            return Err(DtsError::Invalid("bit allocation code book"));
        }
    }
    for n in 0..10 {
        for coding in &mut *set {
            coding.select[n] = bits.read(match n {
                0 => 1,
                1..5 => 2,
                _ => 3,
            })? as u8;
        }
    }
    for n in 0..10 {
        for coding in &mut *set {
            let packing = Packing::select(n as u8 + 1, coding.select[n]);
            coding.adjust[n] = if packing.is_huffman() {
                ADJUSTMENTS[bits.read_usize(2)?]
            } else {
                ADJUSTMENTS[0]
            };
        }
    }
    Ok(())
}

/// The side information of one channel in one subframe (table 5-28).
#[derive(Debug, Clone, Copy)]
pub struct Side {
    prediction: [Option<u16>; BANDS],
    allocation: [u8; BANDS],
    /// The subsubframe from which the second scale factor applies, or zero.
    pub transition: [u8; BANDS],
    scales: [[i32; 2]; BANDS],
    joint_scales: [i32; BANDS],
}

impl Default for Side {
    fn default() -> Self {
        Self {
            prediction: [None; BANDS],
            allocation: [0; BANDS],
            transition: [0; BANDS],
            scales: [[0; 2]; BANDS],
            joint_scales: [0; BANDS],
        }
    }
}

/// Reads the side information of the channels in `range` for a subframe of `blocks`
/// subsubframes.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn read_sides(
    bits: &mut BitReader<'_>,
    codings: &[Coding],
    sides: &mut [Side],
    range: Range<usize>,
    blocks: usize,
) -> Result<(), DtsError> {
    for channel in range.clone() {
        sides[channel] = Side::default();
        for prediction in &mut sides[channel].prediction[..codings[channel].bands] {
            *prediction = bits.flag()?.then_some(0);
        }
    }
    for channel in range.clone() {
        for index in sides[channel].prediction.iter_mut().flatten() {
            *index = bits.read(12)? as u16;
        }
    }
    for channel in range.clone() {
        let coding = &codings[channel];
        // The vector coded subbands can start above the coded ones.
        for allocation in &mut sides[channel].allocation[..coding.vector_start] {
            *allocation = match BOOKS.allocation.get(coding.allocation_book) {
                Some(book) => book.read(bits)? as u8,
                None => bits.read(coding.allocation_book as u32 - 1)? as u8,
            };
            if *allocation > 26 {
                return Err(DtsError::Invalid("bit allocation"));
            }
        }
    }
    if blocks > 1 {
        for channel in range.clone() {
            let side = &mut sides[channel];
            let book = &BOOKS.transition[codings[channel].transition_book];
            for band in 0..codings[channel].vector_start {
                if side.allocation[band] > 0 {
                    side.transition[band] = book.read(bits)? as u8;
                }
            }
        }
    }
    for channel in range.clone() {
        let (coding, side) = (&codings[channel], &mut sides[channel]);
        let mut index = 0;
        for band in 0..coding.vector_start {
            if side.allocation[band] > 0 {
                side.scales[band][0] = read_scale(bits, coding.scale_book, &mut index)?;
                if side.transition[band] > 0 {
                    side.scales[band][1] = read_scale(bits, coding.scale_book, &mut index)?;
                }
            }
        }
        for scales in side
            .scales
            .get_mut(coding.vector_start..coding.bands)
            .unwrap_or_default()
        {
            scales[0] = read_scale(bits, coding.scale_book, &mut index)?;
        }
    }
    let mut joint_books = [0; 8];
    for channel in range.clone() {
        if codings[channel].joint_source.is_some() {
            joint_books[channel] = read_scale_book(bits, 6)?;
        }
    }
    for channel in range {
        if let Some(source) = codings[channel].joint_source {
            let bands = codings[channel].bands..codings[source].bands;
            for scale in sides[channel]
                .joint_scales
                .get_mut(bands)
                .unwrap_or_default()
            {
                *scale = read_joint_scale(bits, joint_books[channel])?;
            }
        }
    }
    Ok(())
}

/// Where and how the samples of a subframe are stored.
#[derive(Debug, Clone, Copy)]
pub struct Subframe {
    /// The first sample of each subband.
    pub start: usize,
    /// Subsubframes of eight samples.
    pub blocks: usize,
    /// Whether every subsubframe ends with a sync word (`ASPF`).
    pub sync_blocks: bool,
    /// Quantizer step sizes by bit allocation.
    pub steps: &'static [u32; 32],
}

/// Reads the high frequency vectors at the start of a subframe's audio data.
pub fn read_vectors(
    bits: &mut BitReader<'_>,
    codings: &[Coding],
    sides: &[Side],
    samples: &mut [Samples],
    range: Range<usize>,
    subframe: Subframe,
) -> Result<(), DtsError> {
    for channel in range {
        let coding = &codings[channel];
        let scales = sides[channel].scales.iter().enumerate();
        for (band, &[scale, _]) in scales.take(coding.bands).skip(coding.vector_start) {
            let out = &mut samples[channel].band_mut(band)[subframe.start..];
            for (out, element) in out[..subframe.blocks * BLOCK]
                .iter_mut()
                .zip(high_frequency_vector(bits.read(10)?))
            {
                *out = scale_vector_sample(element, scale);
            }
        }
    }
    Ok(())
}

/// Reads the quantized samples of a subframe, and completes the subbands with prediction and
/// joint coding.
pub fn read_samples(
    bits: &mut BitReader<'_>,
    codings: &[Coding],
    sides: &[Side],
    samples: &mut [Samples],
    range: Range<usize>,
    subframe: Subframe,
) -> Result<(), DtsError> {
    let Subframe {
        start,
        blocks,
        sync_blocks,
        steps,
    } = subframe;
    for block in 0..blocks {
        for channel in range.clone() {
            let (coding, side) = (&codings[channel], &sides[channel]);
            for band in 0..coding.vector_start {
                let allocation = side.allocation[band];
                if allocation == 0 {
                    continue;
                }
                let quantizer = usize::from(allocation) - 1;
                let packing = Packing::select(
                    allocation,
                    coding.select.get(quantizer).copied().unwrap_or_default(),
                );
                let transition = usize::from(side.transition[band]);
                let mut scale =
                    side.scales[band][usize::from(transition != 0 && block >= transition)];
                if packing.is_huffman() {
                    let product = i64::from(coding.adjust[quantizer]) * i64::from(scale);
                    scale = clip24(product >> 22);
                }
                let step = Step::new(steps[usize::from(allocation)], scale);
                let indices = packing.read(bits)?;
                let out = &mut samples[channel].band_mut(band)[start + block * BLOCK..];
                for (out, index) in out.iter_mut().zip(indices) {
                    *out = step.scale(index);
                }
            }
        }
        if sync_blocks || block == blocks - 1 {
            check_sync(bits)?;
        }
    }

    let span = start..start + blocks * BLOCK;
    for channel in range.clone() {
        for (band, prediction) in sides[channel].prediction.iter().enumerate() {
            if let Some(index) = *prediction {
                samples[channel].predict(band, index, span.clone());
            }
        }
    }
    for channel in range {
        if let Some(source) = codings[channel].joint_source {
            let bands = codings[channel].bands..codings[source].bands;
            let scales = &sides[channel].joint_scales;
            copy_joint(samples, source, channel, bands, span.clone(), scales);
        }
    }
    Ok(())
}

/// Copies subbands from another channel, scaled.
pub fn copy_joint(
    samples: &mut [Samples],
    source: usize,
    channel: usize,
    bands: Range<usize>,
    span: Range<usize>,
    scales: &[i32],
) {
    for band in bands {
        for n in span.clone() {
            let value = scale_joint_sample(samples[source].band(band)[n], scales[band]);
            samples[channel].band_mut(band)[n] = value;
        }
    }
}

/// Subtracts a downmixed channel from the channel it was mixed into, with a Q`fraction` factor.
pub fn subtract_mixed(target: &mut [i32], source: &[i32], factor: i32, fraction: u32) {
    for (target, &source) in target.iter_mut().zip(source) {
        *target -= mul(source, factor, fraction);
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn block_codes_hold_four_samples_from_the_lowest_digit() {
        // The example of clause C.3.2: 64 is (0, -1, 0, +1) with three levels.
        let word = (64_u16 << 9 | 40 << 2).to_be_bytes();
        let indices = Packing::plain(1).read(&mut BitReader::new(&word)).unwrap();
        assert_eq!(indices, [0, -1, 0, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn a_block_code_past_the_last_combination_is_an_error() {
        let word = [0xff; 2];
        assert!(matches!(
            Packing::plain(1).read(&mut BitReader::new(&word)),
            Err(DtsError::Invalid(_))
        ));
    }

    #[test]
    fn steps_scale_and_clip() {
        // A step of 1.0 with a scale of 1000.
        assert_eq!(Step::new(1 << 22, 1000).scale(-3), -3000);
        // A step of 0.5 rounds halves up.
        assert_eq!(Step::new(1 << 21, 3).scale(1), 2);
        assert_eq!(
            Step::new(tables::STEP_LOSSY[1], 8_317_638).scale(1),
            8_388_607
        );
    }

    #[test]
    fn prediction_uses_the_last_four_samples() {
        let mut samples = Samples::new(1);
        samples.band_mut(0)[..4].copy_from_slice(&[1000, 2000, 3000, 4000]);
        samples.save_history(4);
        samples.clear(0..1);
        samples.predict(0, 0, 0..1);
        // Index 0 is 9928, -2618, -1093, -1263 in Q13, newest sample first.
        let sum = 9928 * 4000 - 2618 * 3000 - 1093 * 2000 - 1263 * 1000;
        assert_eq!(samples.band(0)[0], (sum + 4096) >> 13);
        samples.clear_history();
        samples.clear(0..1);
        samples.predict(0, 0, 0..1);
        assert_eq!(samples.band(0)[0], 0);
    }

    #[test]
    fn scale_indices_out_of_the_table_are_errors() {
        let mut index = 0;
        // Book A of the scale factors: find any negative difference from zero.
        let mut found = false;
        for word in 0..=u16::MAX {
            let word = word.to_be_bytes();
            let mut bits = BitReader::new(&word);
            index = 0;
            if read_scale(&mut bits, 0, &mut index).is_err() {
                found = true;
                break;
            }
        }
        assert!(found && index < 0);
    }
}
