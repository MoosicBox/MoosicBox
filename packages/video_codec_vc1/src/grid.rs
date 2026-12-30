//! What is remembered about the macroblocks of a picture, for prediction and filtering.

/// A motion vector in quarter samples (in field pictures of half samples, in those).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Vector {
    pub x: i16,
    pub y: i16,
    /// Field pictures: it points into a field of the other parity.
    pub opposite: bool,
}

impl Vector {
    pub const fn new(x: i32, y: i32) -> Self {
        Self {
            x: x as i16,
            y: y as i16,
            opposite: false,
        }
    }

    pub const fn xy(self) -> (i32, i32) {
        (self.x as i32, self.y as i32)
    }
}

/// How the vectors of a macroblock are to be read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Shape {
    /// One vector, or none in intra macroblocks.
    #[default]
    One,
    /// A vector for each luma block.
    Four,
    /// Interlaced frames: a vector for each field, the upper two the top field's.
    TwoFields,
    /// Interlaced frames: two vectors for each field, left and right.
    FourFields,
}

impl Shape {
    pub const fn by_field(self) -> bool {
        matches!(self, Self::TwoFields | Self::FourFields)
    }
}

/// One macroblock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Macroblock {
    /// A bit for each intra block, the first in bit 0: four luma, two chroma.
    pub intra: u8,
    /// Its intra blocks take part in overlap smoothing.
    pub smooth: bool,
    /// Its luma blocks hold lines of one field each.
    pub field_transform: bool,
    pub shape: Shape,
    /// The transform of each block, 8x8, 8x4, 4x8 or 4x4.
    pub transforms: [u8; 6],
    /// Which quarters of each block have coefficients, the first in bit 0.
    pub coded: [u8; 6],
    /// The vector of the chroma blocks, before rounding for speed.
    pub chroma: Vector,
}

pub const ALL_INTRA: u8 = 0b11_1111;

/// All macroblocks of a picture.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grid {
    pub columns: usize,
    pub rows: usize,
    /// Vectors count half instead of quarter samples (field pictures).
    pub half: bool,
    pub macroblocks: Vec<Macroblock>,
    /// Forward and backward vectors of each luma block, four to a macroblock.
    pub vectors: [Vec<[Vector; 4]>; 2],
}

impl Grid {
    pub fn new(columns: usize, rows: usize) -> Self {
        let count = columns * rows;
        Self {
            columns,
            rows,
            half: false,
            macroblocks: vec![Macroblock::default(); count],
            vectors: std::array::from_fn(|_| vec![[Vector::default(); 4]; count]),
        }
    }
}
