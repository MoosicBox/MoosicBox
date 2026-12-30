//! Sequence and entry-point headers (SMPTE ST 421, section 6).

use moosicbox_video_pipeline_models::{
    ColorInfo, ColorPrimaries, ColorRange, MatrixCoefficients, Rational, TransferCharacteristics,
};

use crate::{Vc1Error, bits::BitReader};

/// What holds for a whole sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct SequenceHeader {
    pub max_width: u32,
    pub max_height: u32,
    pub post_processing: bool,
    pub pulldown: bool,
    pub interlace: bool,
    pub frame_counter: bool,
    pub interpolation: bool,
    /// Both fields of each interlaced frame are of one moment.
    pub segmented: bool,
    pub sample_aspect: Option<Rational>,
    pub frame_rate: Option<Rational>,
    pub color: Option<ColorInfo>,
    /// `None` without a reference decoder in the headers.
    leaky_buckets: Option<u32>,
}

/// Table 7: sample aspect ratios 1 to 13.
const ASPECTS: [(u32, u32); 13] = [
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
];

/// Table 8: frame rate numerators 1 to 7, in thousands.
const RATES: [u32; 7] = [24, 25, 30, 50, 60, 48, 72];

impl SequenceHeader {
    pub fn read(bits: &mut BitReader<'_>) -> Result<Self, Vc1Error> {
        let profile = bits.read(2);
        if profile != 3 {
            return Err(Vc1Error::Unsupported(format!(
                "profile {profile}, only the Advanced profile (3) is decoded"
            )));
        }
        let level = bits.read(3);
        if level > 4 {
            return Err(Vc1Error::Unsupported(format!("level {level}")));
        }
        let chroma = bits.read(2);
        if chroma != 1 {
            return Err(Vc1Error::Unsupported(format!(
                "chroma format {chroma}, only 4:2:0 (1) exists"
            )));
        }
        // Hints for post-processing by frame rate and bit rate.
        bits.skip(8);
        let mut header = Self {
            post_processing: bits.flag(),
            max_width: bits.read(12) * 2 + 2,
            max_height: bits.read(12) * 2 + 2,
            pulldown: bits.flag(),
            interlace: bits.flag(),
            frame_counter: bits.flag(),
            interpolation: bits.flag(),
            segmented: {
                bits.skip(1);
                bits.flag()
            },
            sample_aspect: None,
            frame_rate: None,
            color: None,
            leaky_buckets: None,
        };
        if bits.flag() {
            header.read_display(bits);
        }
        if bits.flag() {
            let buckets = bits.read(5);
            // The exponents, and a rate and a size for each bucket.
            bits.skip(8 + 32 * buckets);
            header.leaky_buckets = Some(buckets);
        }
        if bits.overrun() {
            return Err(Vc1Error::Damaged("a cut sequence header".to_string()));
        }
        Ok(header)
    }

    fn read_display(&mut self, bits: &mut BitReader<'_>) {
        // The display size, which says nothing the sample aspect ratio does not say better.
        bits.skip(28);
        if bits.flag() {
            self.sample_aspect = match bits.read(4) {
                15 => {
                    let width = bits.read(8) + 1;
                    Rational::new(width, bits.read(8) + 1)
                }
                index => (index as usize)
                    .checked_sub(1)
                    .and_then(|index| ASPECTS.get(index))
                    .and_then(|&(width, height)| Rational::new(width, height)),
            };
        }
        if bits.flag() {
            self.frame_rate = if bits.flag() {
                Rational::new(bits.read(16) + 1, 32)
            } else {
                let numerator = (bits.read(8) as usize)
                    .checked_sub(1)
                    .and_then(|index| RATES.get(index));
                let denominator = match bits.read(4) {
                    1 => Some(1000),
                    2 => Some(1001),
                    _ => None,
                };
                numerator
                    .zip(denominator)
                    .and_then(|(&numerator, denominator)| {
                        Rational::new(numerator * 1000, denominator)
                    })
            };
        }
        if bits.flag() {
            let mut code = || bits.read(8) as u8;
            let (primaries, transfer, matrix) = (code(), code(), code());
            self.color = Some(ColorInfo {
                primaries: ColorPrimaries::from_h273(primaries),
                // Here 8 is ITU-R BT.1361, whose curve is that of BT.709.
                transfer: TransferCharacteristics::from_h273(if transfer == 8 {
                    1
                } else {
                    transfer
                }),
                matrix: MatrixCoefficients::from_h273(matrix),
                range: ColorRange::Limited,
            });
        }
    }
}

/// What holds from one entry point to the next.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct EntryPoint {
    pub width: u32,
    pub height: u32,
    /// The pictures before this point that following B pictures need are gone.
    pub broken_link: bool,
    /// No B picture after this point needs a picture before it.
    pub closed: bool,
    pub pan_scan: bool,
    pub reference_distance: bool,
    pub loop_filter: bool,
    /// Chroma motion vectors are rounded to half samples.
    pub fast_chroma: bool,
    pub extended_mv: bool,
    pub extended_differential: bool,
    /// How the quantizer may vary inside a picture: 0 not, 1 as each picture says, 2 at the
    /// edges.
    pub varying_quantizer: u32,
    pub variable_transform: bool,
    pub overlap: bool,
    /// How the kind of quantizer is chosen: 0 by its index, 1 by a flag, 2 non-uniform,
    /// 3 uniform.
    pub quantizer: u32,
    /// The factors, in eighths, by which decoded luma and chroma are stretched.
    pub range_map: [Option<u8>; 2],
}

impl EntryPoint {
    pub fn read(bits: &mut BitReader<'_>, sequence: &SequenceHeader) -> Result<Self, Vc1Error> {
        let mut entry = Self {
            width: sequence.max_width,
            height: sequence.max_height,
            broken_link: bits.flag(),
            closed: bits.flag(),
            pan_scan: bits.flag(),
            reference_distance: bits.flag(),
            loop_filter: bits.flag(),
            fast_chroma: bits.flag(),
            extended_mv: bits.flag(),
            extended_differential: false,
            varying_quantizer: bits.read(2),
            variable_transform: bits.flag(),
            overlap: bits.flag(),
            quantizer: bits.read(2),
            range_map: [None; 2],
        };
        if let Some(buckets) = sequence.leaky_buckets {
            bits.skip(8 * buckets);
        }
        if bits.flag() {
            entry.width = bits.read(12) * 2 + 2;
            entry.height = bits.read(12) * 2 + 2;
        }
        if entry.extended_mv {
            entry.extended_differential = bits.flag();
        }
        for map in &mut entry.range_map {
            if bits.flag() {
                *map = Some(bits.read(3) as u8 + 9);
            }
        }
        if bits.overrun() {
            return Err(Vc1Error::Damaged("a cut entry-point header".to_string()));
        }
        if entry.varying_quantizer == 3 {
            return Err(Vc1Error::Damaged("a reserved quantizer mode".to_string()));
        }
        Ok(entry)
    }
}
