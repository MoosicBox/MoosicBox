//! Picture, field and slice headers (SMPTE ST 421, sections 7.1.1 and 9.1.1).

use crate::{
    Vc1Error,
    bitplane::Bitplane,
    bits::BitReader,
    headers::{EntryPoint, SequenceHeader},
};

/// How a picture is predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    I,
    P,
    B,
    /// An I picture that no other picture refers to.
    Bi,
    /// A repetition of the reference before it.
    Skipped,
}

impl Kind {
    pub const fn is_intra(self) -> bool {
        matches!(self, Self::I | Self::Bi)
    }

    /// Whether following pictures may refer to it.
    pub const fn is_anchor(self) -> bool {
        !matches!(self, Self::B | Self::Bi)
    }
}

/// How the lines of a picture are coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coding {
    Progressive,
    /// Both fields in one picture, which each macroblock may take apart.
    InterlacedFrame,
    /// Each field as a picture of its own.
    Fields,
}

/// Where a B picture stands between its references.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fraction {
    pub numerator: u8,
    pub denominator: u8,
}

impl Fraction {
    pub const HALF: Self = Self {
        numerator: 1,
        denominator: 2,
    };

    /// Table 40.
    fn read(bits: &mut BitReader<'_>) -> Result<Self, Vc1Error> {
        const SHORT: [(u8, u8); 7] = [(1, 2), (1, 3), (2, 3), (1, 4), (3, 4), (1, 5), (2, 5)];
        const LONG: [(u8, u8); 14] = [
            (3, 5),
            (4, 5),
            (1, 6),
            (5, 6),
            (1, 7),
            (2, 7),
            (3, 7),
            (4, 7),
            (5, 7),
            (6, 7),
            (1, 8),
            (3, 8),
            (5, 8),
            (7, 8),
        ];
        let short = bits.read(3) as usize;
        let (numerator, denominator) = SHORT
            .get(short)
            .or_else(|| LONG.get(bits.read(4) as usize))
            .copied()
            .ok_or_else(|| Vc1Error::Damaged("a reserved B picture fraction".to_string()))?;
        Ok(Self {
            numerator,
            denominator,
        })
    }

    /// The fraction in 256ths, by which motion vectors are scaled in direct mode.
    pub const fn scale(self) -> i32 {
        const INVERSE: [i32; 8] = [256, 128, 85, 64, 51, 43, 37, 32];
        self.numerator as i32 * INVERSE[self.denominator as usize - 1]
    }

    pub const fn at_least_half(self) -> bool {
        self.numerator * 2 >= self.denominator
    }
}

/// The start of a picture header, which both fields of a frame share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameHeader {
    pub coding: Coding,
    /// The kinds of both fields; other pictures use the first alone.
    pub kinds: [Kind; 2],
    pub top_first: bool,
    pub repeat_first_field: bool,
    /// How often the frame is shown again.
    pub repeat_frame: u32,
    /// `RND`, the rounding of predictions.
    pub rounding: i32,
    pub reference_distance: u32,
    /// Only in B field pictures; other B pictures have it in their [`Layer`].
    fraction: Fraction,
}

impl FrameHeader {
    pub fn read(
        bits: &mut BitReader<'_>,
        sequence: &SequenceHeader,
        entry: &EntryPoint,
    ) -> Result<Self, Vc1Error> {
        let coding = if !sequence.interlace || !bits.flag() {
            Coding::Progressive
        } else if bits.flag() {
            Coding::Fields
        } else {
            Coding::InterlacedFrame
        };
        let kinds = if coding == Coding::Fields {
            // Table 105.
            let kinds = bits.read(3);
            let (intra, inter) = if kinds < 4 {
                (Kind::I, Kind::P)
            } else {
                (Kind::B, Kind::Bi)
            };
            [2, 1].map(|bit| if kinds & bit == 0 { intra } else { inter })
        } else {
            // Table 35.
            [[Kind::P, Kind::B, Kind::I, Kind::Bi, Kind::Skipped][bits.ones(4) as usize]; 2]
        };
        if sequence.frame_counter {
            bits.skip(8);
        }
        let mut header = Self {
            coding,
            kinds,
            top_first: true,
            repeat_first_field: false,
            repeat_frame: 0,
            rounding: 0,
            reference_distance: 0,
            fraction: Fraction::HALF,
        };
        let by_field = sequence.interlace && !sequence.segmented;
        if sequence.pulldown {
            if by_field {
                header.top_first = bits.flag();
                header.repeat_first_field = bits.flag();
            } else {
                header.repeat_frame = bits.read(2);
            }
        }
        if entry.pan_scan && bits.flag() {
            // Figure 93: a window for every field or frame shown.
            let windows = if by_field {
                2 + u32::from(header.repeat_first_field)
            } else {
                1 + header.repeat_frame
            };
            bits.skip(windows * 64);
        }
        if kinds[0] != Kind::Skipped {
            header.rounding = i32::from(bits.flag());
            if sequence.interlace {
                // Whether chroma was subsampled by frame, which is of use to a display only.
                bits.skip(1);
            }
            match coding {
                Coding::Fields if kinds[0].is_anchor() => {
                    if entry.reference_distance {
                        // Table 106.
                        header.reference_distance = match bits.read(2) {
                            3 => 3 + bits.ones(14),
                            short => short,
                        };
                    }
                }
                Coding::Fields => header.fraction = Fraction::read(bits)?,
                Coding::Progressive if sequence.interpolation => bits.skip(1),
                Coding::Progressive | Coding::InterlacedFrame => {}
            }
        }
        if bits.overrun() {
            return Err(Vc1Error::Damaged("a cut picture header".to_string()));
        }
        Ok(header)
    }
}

/// Which macroblocks have a quantizer other than the picture's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Varying {
    No,
    /// Those at the left (1), top (2), right (4) and bottom (8) edges, all with the same.
    Edges(u8),
    /// Each says which of two quantizers it has.
    TwoLevels,
    /// Each may have any quantizer.
    Any,
}

/// Which macroblocks of an intra picture are smoothed at their block edges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Overlap {
    None,
    All,
    Flagged(Bitplane),
}

/// How motion vectors are given and applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionMode {
    /// Vectors have half instead of quarter samples.
    pub half: bool,
    pub bilinear: bool,
    /// Macroblocks may have four vectors.
    pub mixed: bool,
}

impl MotionMode {
    const QUARTER: Self = Self {
        half: false,
        bilinear: false,
        mixed: false,
    };
    const MIXED: Self = Self {
        mixed: true,
        ..Self::QUARTER
    };
    const HALF: Self = Self {
        half: true,
        ..Self::QUARTER
    };
    const HALF_BILINEAR: Self = Self {
        half: true,
        bilinear: true,
        mixed: false,
    };

    /// The modes in the order of their codes (tables 46, 47, 49, 50, 107 and 108).
    const fn by_code(quantizer: u32) -> [Self; 4] {
        if quantizer > 12 {
            [Self::HALF_BILINEAR, Self::QUARTER, Self::HALF, Self::MIXED]
        } else {
            [Self::QUARTER, Self::MIXED, Self::HALF, Self::HALF_BILINEAR]
        }
    }
}

/// A change of brightness: scale and shift as coded.
pub type Intensity = (u8, u8);

/// The part of a picture header that each field has of its own, up to the macroblocks.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Layer {
    pub kind: Kind,
    pub coding: Coding,
    pub fraction: Fraction,
    pub quantizer: u32,
    /// The quantizer is half a step larger where a macroblock does not change it.
    pub half_step: bool,
    pub uniform: bool,
    pub varying: Varying,
    pub other_quantizer: u32,
    pub field_transform: Bitplane,
    pub ac_prediction: Bitplane,
    pub overlap: Overlap,
    /// Index of the coding set for luma in intra macroblocks.
    pub luma_set: usize,
    /// Index of the coding set for everything else.
    pub other_set: usize,
    /// The DC tables for high motion.
    pub high_dc: bool,
    /// How many bits the horizontal and vertical ranges of motion vectors have.
    pub range: [u32; 2],
    /// Whether horizontal and vertical differences of motion vectors have a larger range.
    pub extended_differential: [bool; 2],
    pub motion: MotionMode,
    /// For the top and the bottom field, or in frames only the first.
    pub intensity: [Option<Intensity>; 2],
    pub four_vectors: Bitplane,
    pub skipped: Bitplane,
    pub direct: Bitplane,
    pub forward: Bitplane,
    /// Interlaced frames: macroblocks may have four vectors.
    pub four_switch: bool,
    pub two_references: bool,
    /// With one reference, it is the farther one.
    pub farther_reference: bool,
    pub mode_table: usize,
    pub motion_table: usize,
    pub pattern_table: usize,
    pub two_vector_table: usize,
    pub four_vector_table: usize,
    /// The transform of all blocks (as in [`crate::tables::BLOCK_TRANSFORM`]); without it the
    /// macroblocks say.
    pub transform: Option<u8>,
}

impl Layer {
    /// Reads the layer of a picture of `size` macroblocks, columns and rows.
    pub fn read(
        bits: &mut BitReader<'_>,
        sequence: &SequenceHeader,
        entry: &EntryPoint,
        frame: &FrameHeader,
        kind: Kind,
        (columns, rows): (usize, usize),
    ) -> Result<Self, Vc1Error> {
        let mut layer = Self {
            kind,
            coding: frame.coding,
            fraction: frame.fraction,
            quantizer: 0,
            half_step: false,
            uniform: false,
            varying: Varying::No,
            other_quantizer: 0,
            field_transform: Bitplane::Raw,
            ac_prediction: Bitplane::Raw,
            overlap: Overlap::None,
            luma_set: 0,
            other_set: 0,
            high_dc: false,
            range: [9, 8],
            extended_differential: [false; 2],
            motion: MotionMode::QUARTER,
            intensity: [None; 2],
            four_vectors: Bitplane::Raw,
            skipped: Bitplane::Raw,
            direct: Bitplane::Raw,
            forward: Bitplane::Raw,
            four_switch: false,
            two_references: kind == Kind::B,
            farther_reference: false,
            mode_table: 0,
            motion_table: 0,
            pattern_table: 0,
            two_vector_table: 0,
            four_vector_table: 0,
            transform: Some(0),
        };
        if kind == Kind::B && frame.coding == Coding::Progressive {
            layer.fraction = Fraction::read(bits)?;
        }
        let index = layer.read_quantizer(bits, entry)?;
        if sequence.post_processing {
            bits.skip(2);
        }
        let mut plane = |bits: &mut BitReader<'_>| Bitplane::read(bits, columns, rows);
        if kind.is_intra() {
            if frame.coding == Coding::InterlacedFrame {
                layer.field_transform = plane(bits);
            }
            layer.ac_prediction = plane(bits);
            if entry.overlap {
                layer.overlap = if layer.quantizer > 8 {
                    Overlap::All
                } else {
                    match bits.ones(2) {
                        0 => Overlap::None,
                        1 => Overlap::All,
                        _ => Overlap::Flagged(plane(bits)),
                    }
                };
            }
        } else {
            layer.read_motion(bits, entry, &mut plane)?;
        }
        if kind.is_intra() {
            let [other, luma] = [bits.ones(2), bits.ones(2)];
            layer.other_set = ac_set(index, other) + 1;
            layer.luma_set = ac_set(index, luma);
            layer.high_dc = bits.flag();
            layer.read_varying(bits, entry)?;
        } else {
            layer.read_varying(bits, entry)?;
            if entry.variable_transform {
                layer.transform = bits.flag().then(|| bits.read(2) as u8);
            }
            layer.luma_set = ac_set(index, bits.ones(2));
            layer.other_set = layer.luma_set + 1;
            layer.high_dc = bits.flag();
        }
        if bits.overrun() {
            return Err(Vc1Error::Damaged("a cut picture header".to_string()));
        }
        Ok(layer)
    }

    /// Reads the quantizer of the picture and returns its index.
    fn read_quantizer(
        &mut self,
        bits: &mut BitReader<'_>,
        entry: &EntryPoint,
    ) -> Result<u32, Vc1Error> {
        /// Table 36, from index 9 on.
        const NON_UNIFORM: [u8; 23] = [
            6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 27, 29, 31,
        ];
        let index = bits.read(5);
        if index == 0 {
            return Err(Vc1Error::Damaged("a reserved quantizer index".to_string()));
        }
        self.quantizer = match index.checked_sub(9) {
            Some(from_nine) if entry.quantizer == 0 => u32::from(NON_UNIFORM[from_nine as usize]),
            _ => index,
        };
        self.half_step = index <= 8 && bits.flag();
        self.uniform = match entry.quantizer {
            0 => index <= 8,
            1 => bits.flag(),
            2 => false,
            _ => true,
        };
        Ok(index)
    }

    /// `VOPDQUANT` (table 24).
    fn read_varying(
        &mut self,
        bits: &mut BitReader<'_>,
        entry: &EntryPoint,
    ) -> Result<(), Vc1Error> {
        self.varying = match entry.varying_quantizer {
            2 => Varying::Edges(0b1111),
            1 if bits.flag() => match bits.read(2) {
                0 => Varying::Edges(0b1111),
                1 => Varying::Edges([0b0011, 0b0110, 0b1100, 0b1001][bits.read(2) as usize]),
                2 => Varying::Edges(1 << bits.read(2)),
                _ if bits.flag() => Varying::TwoLevels,
                _ => Varying::Any,
            },
            _ => Varying::No,
        };
        if matches!(self.varying, Varying::Edges(_) | Varying::TwoLevels) {
            self.other_quantizer = match bits.read(3) {
                7 => bits.read(5),
                more => self.quantizer + more + 1,
            };
            if !(1..=31).contains(&self.other_quantizer) {
                return Err(Vc1Error::Damaged("a quantizer out of range".to_string()));
            }
        }
        Ok(())
    }

    /// What P and B pictures have between the quantizer and `VOPDQUANT`.
    fn read_motion(
        &mut self,
        bits: &mut BitReader<'_>,
        entry: &EntryPoint,
        plane: &mut impl FnMut(&mut BitReader<'_>) -> Bitplane,
    ) -> Result<(), Vc1Error> {
        let field = self.coding == Coding::Fields;
        let is_b = self.kind == Kind::B;
        if is_b && self.coding == Coding::InterlacedFrame {
            self.fraction = Fraction::read(bits)?;
        }
        if field && !is_b {
            self.two_references = bits.flag();
            self.farther_reference = !self.two_references && bits.flag();
        }
        if entry.extended_mv {
            // Table 37, in quarter samples.
            self.range = [[9, 8], [10, 9], [12, 10], [13, 11]][bits.ones(3) as usize];
        }
        if self.coding != Coding::Progressive && entry.extended_differential {
            // Table 97.
            self.extended_differential =
                [[false, false], [true, false], [false, true], [true, true]][bits.ones(3) as usize];
        }
        match self.coding {
            Coding::Progressive => {
                if is_b {
                    if !bits.flag() {
                        self.motion = MotionMode::HALF_BILINEAR;
                    }
                    self.direct = plane(bits);
                } else {
                    if self.read_mode(bits) {
                        self.intensity[0] = Some(read_intensity(bits));
                    }
                    if self.motion.mixed {
                        self.four_vectors = plane(bits);
                    }
                }
                self.skipped = plane(bits);
                self.motion_table = bits.read(2) as usize;
                self.pattern_table = bits.read(2) as usize;
            }
            Coding::InterlacedFrame => {
                self.four_switch = !is_b && bits.flag();
                if bits.flag() {
                    if is_b {
                        return Err(Vc1Error::Damaged(
                            "intensity compensation in a B picture".to_string(),
                        ));
                    }
                    self.intensity[0] = Some(read_intensity(bits));
                }
                if is_b {
                    self.direct = plane(bits);
                }
                self.skipped = plane(bits);
                self.mode_table = bits.read(2) as usize;
                self.motion_table = bits.read(2) as usize;
                self.pattern_table = bits.read(3) as usize;
                self.two_vector_table = bits.read(2) as usize;
                if is_b || self.four_switch {
                    self.four_vector_table = bits.read(2) as usize;
                }
            }
            Coding::Fields => {
                if is_b {
                    let code = zeros(bits, 3);
                    self.motion = MotionMode::by_code(self.quantizer)[code];
                    self.forward = plane(bits);
                } else if self.read_mode(bits) {
                    // Table 109.
                    let both = bits.flag();
                    let fields = if both {
                        [true, true]
                    } else {
                        let bottom = bits.flag();
                        [!bottom, bottom]
                    };
                    self.intensity = fields.map(|on| on.then(|| read_intensity(bits)));
                }
                self.mode_table = bits.read(3) as usize;
                self.motion_table = bits.read(2 + u32::from(self.two_references)) as usize;
                self.pattern_table = bits.read(3) as usize;
                if self.motion.mixed {
                    self.four_vector_table = bits.read(2) as usize;
                }
            }
        }
        Ok(())
    }

    /// Reads the motion mode of a P picture, and whether its references change in brightness.
    fn read_mode(&mut self, bits: &mut BitReader<'_>) -> bool {
        let modes = MotionMode::by_code(self.quantizer);
        let code = zeros(bits, 3);
        let mut intensity = false;
        self.motion = if code == 3 && bits.flag() {
            intensity = true;
            modes[zeros(bits, 3)]
        } else {
            modes[code]
        };
        intensity
    }

    /// The table for transform types and sub-block patterns, by the quantizer.
    pub const fn transform_table(&self) -> usize {
        match self.quantizer {
            0..=4 => 0,
            5..=12 => 1,
            _ => 2,
        }
    }

    /// The quantizer of the macroblock at `column` and `row` in a picture of `size`
    /// macroblocks, unless the macroblock says its own.
    pub const fn quantizer_at(
        &self,
        column: usize,
        row: usize,
        (columns, rows): (usize, usize),
    ) -> u32 {
        if let Varying::Edges(edges) = self.varying
            && (edges & 1 != 0 && column == 0
                || edges & 2 != 0 && row == 0
                || edges & 4 != 0 && column + 1 == columns
                || edges & 8 != 0 && row + 1 == rows)
        {
            return self.other_quantizer;
        }
        self.quantizer
    }

    /// Reads the quantizer of a macroblock where macroblocks have one; `otherwise` where not.
    pub fn read_macroblock_quantizer(&self, bits: &mut BitReader<'_>, otherwise: u32) -> u32 {
        match self.varying {
            Varying::No | Varying::Edges(_) => otherwise,
            Varying::TwoLevels => {
                if bits.flag() {
                    self.other_quantizer
                } else {
                    self.quantizer
                }
            }
            Varying::Any => match bits.read(3) {
                7 => bits.read(5).max(1),
                more => (self.quantizer + more).min(31),
            },
        }
    }
}

fn read_intensity(bits: &mut BitReader<'_>) -> Intensity {
    (bits.read(6) as u8, bits.read(6) as u8)
}

/// Counts zeros before a one, at most `most`; the one is taken.
fn zeros(bits: &mut BitReader<'_>, most: usize) -> usize {
    let mut count = 0;
    while count < most && !bits.flag() {
        count += 1;
    }
    count
}

/// The place in [`crate::tables::AC_SETS`] of the intra set that a picture chose (tables 71
/// and 72); the inter set follows it.
const fn ac_set(quantizer_index: u32, choice: u32) -> usize {
    match choice {
        0 if quantizer_index <= 8 => 6,
        0 => 2,
        1 => 0,
        _ => 4,
    }
}

/// The start of a slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliceHeader {
    /// The first row of macroblocks; in a second field, the rows of the first field count.
    pub row: usize,
    pub has_picture_header: bool,
}

impl SliceHeader {
    pub fn read(bits: &mut BitReader<'_>) -> Self {
        Self {
            row: bits.read(9) as usize,
            has_picture_header: bits.flag(),
        }
    }
}
