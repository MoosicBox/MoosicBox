//! Bitplanes: one flag per macroblock, coded in the picture header (SMPTE ST 421, 8.7).

use crate::bits::BitReader;

/// One flag for each macroblock of a picture.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Bitplane {
    /// The flags stand with the macroblocks.
    #[default]
    Raw,
    /// The flags, row by row.
    Coded(Vec<bool>),
}

impl Bitplane {
    /// The flag of macroblock `index`, from `bits` if it stands there.
    #[inline]
    pub fn flag(&self, index: usize, bits: &mut BitReader<'_>) -> bool {
        match self {
            Self::Raw => bits.flag(),
            Self::Coded(flags) => flags[index],
        }
    }

    pub fn read(bits: &mut BitReader<'_>, columns: usize, rows: usize) -> Self {
        let invert = bits.flag();
        let mut plane = Decoding {
            flags: vec![false; columns * rows],
            columns,
            rows,
        };
        let mut differential = false;
        // Table 69.
        match bits.read(2) {
            0b10 => plane.pairs(bits),
            0b11 => plane.tiles(bits),
            0b01 => {
                if bits.flag() {
                    plane.sparse_columns(bits, 0..columns);
                } else {
                    plane.sparse_rows(bits, 0..rows, 0);
                }
            }
            _ => {
                differential = true;
                let pairs = bits.flag();
                if pairs {
                    plane.pairs(bits);
                } else if bits.flag() {
                    plane.tiles(bits);
                } else {
                    return Self::Raw;
                }
            }
        }
        if differential {
            plane.undo_differences(invert);
        } else if invert {
            for flag in &mut plane.flags {
                *flag = !*flag;
            }
        }
        Self::Coded(plane.flags)
    }
}

/// A plane being decoded.
struct Decoding {
    flags: Vec<bool>,
    columns: usize,
    rows: usize,
}

impl Decoding {
    /// Normal-2: two flags to a code.
    fn pairs(&mut self, bits: &mut BitReader<'_>) {
        let odd = self.flags.len() % 2;
        if odd == 1 {
            self.flags[0] = bits.flag();
        }
        for pair in self.flags[odd..].as_chunks_mut::<2>().0 {
            // Table 80.
            *pair = match bits.ones(2) {
                0 => [false, false],
                1 if bits.flag() => [false, true],
                1 => [true, false],
                _ => [true, true],
            };
        }
    }

    /// Normal-6: six flags to a code, and what the tiles leave over row- or column-skipped.
    fn tiles(&mut self, bits: &mut BitReader<'_>) {
        let vertical = self.rows.is_multiple_of(3) && !self.columns.is_multiple_of(3);
        let (width, height) = if vertical { (2, 3) } else { (3, 2) };
        let (left, top) = (self.columns % width, self.rows % height);
        for row in (top..self.rows).step_by(height) {
            for column in (left..self.columns).step_by(width) {
                let tile = read_tile(bits);
                for bit in 0..6 {
                    let at = (row + bit / width) * self.columns + column + bit % width;
                    self.flags[at] = tile >> bit & 1 != 0;
                }
            }
        }
        self.sparse_columns(bits, 0..left);
        self.sparse_rows(bits, 0..top, left);
    }

    /// Each row, from `left` on: whether any flag is set, and then the flags.
    fn sparse_rows(&mut self, bits: &mut BitReader<'_>, rows: std::ops::Range<usize>, left: usize) {
        for row in rows {
            if bits.flag() {
                for column in left..self.columns {
                    self.flags[row * self.columns + column] = bits.flag();
                }
            }
        }
    }

    /// Each column: whether any flag is set, and then the flags.
    fn sparse_columns(&mut self, bits: &mut BitReader<'_>, columns: std::ops::Range<usize>) {
        for column in columns {
            if bits.flag() {
                for row in 0..self.rows {
                    self.flags[row * self.columns + column] = bits.flag();
                }
            }
        }
    }

    /// Diff-1: every flag was coded as its difference from a neighbour.
    fn undo_differences(&mut self, corner: bool) {
        for row in 0..self.rows {
            for column in 0..self.columns {
                let at = row * self.columns + column;
                let left = (column > 0).then(|| self.flags[at - 1]);
                let above = (row > 0).then(|| self.flags[at - self.columns]);
                let predictor = match (left, above) {
                    (None, None) => corner,
                    (Some(flag), None) | (None, Some(flag)) => flag,
                    (Some(left), Some(above)) if left != above => corner,
                    (Some(_), Some(above)) => above,
                };
                self.flags[at] ^= predictor;
            }
        }
    }
}

/// The six flags of a tile, the first in the lowest bit (table 81).
fn read_tile(bits: &mut BitReader<'_>) -> u8 {
    /// The tiles with two flags, in the order of their codes, after the one-flag tiles.
    const TWO: [u8; 15] = [3, 5, 6, 9, 10, 12, 17, 18, 20, 24, 33, 34, 36, 40, 48];
    let sparse = |bits: &mut BitReader<'_>| -> Option<u8> {
        if bits.flag() {
            return Some(0);
        }
        Some(match bits.read(3) {
            0b010 => 1,
            0b011 => 2,
            0b100 => 4,
            0b101 => 8,
            0b110 => 16,
            0b111 => 32,
            0b000 => TWO[bits.read(4).min(14) as usize],
            _ => return None,
        })
    };
    if let Some(tile) = sparse(bits) {
        return tile;
    }
    if bits.flag() {
        // More than three flags: the code of the complement.
        sparse(bits).map_or(63, |tile| 63 - tile)
    } else {
        // Three flags: the last of them is implied by how many the others are.
        let tile = bits.read(5) as u8;
        if tile.count_ones() == 3 {
            tile
        } else {
            tile | 32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(binary: &str, columns: usize, rows: usize) -> Bitplane {
        let mut bytes = Vec::new();
        let digits: Vec<char> = binary.chars().filter(|c| !c.is_whitespace()).collect();
        for chunk in digits.chunks(8) {
            let text: String = chunk.iter().collect();
            bytes.push(u8::from_str_radix(&format!("{text:0<8}"), 2).unwrap());
        }
        Bitplane::read(&mut BitReader::new(&bytes), columns, rows)
    }

    fn coded(flags: &str) -> Bitplane {
        let flags = flags.chars().filter(|c| !c.is_whitespace());
        Bitplane::Coded(flags.map(|c| c == '1').collect())
    }

    #[test]
    fn a_raw_plane_leaves_the_flags_to_the_macroblocks() {
        let plane = read("0 0000", 4, 4);
        assert_eq!(plane, Bitplane::Raw);
        let mut bits = BitReader::new(&[0b0100_0000]);
        assert!(!plane.flag(9, &mut bits));
        assert!(plane.flag(9, &mut bits));
    }

    #[test]
    fn pairs() {
        assert_eq!(read("0 10  1 100 101 0 11", 3, 3), coded("110 010 011"));
        assert_eq!(read("1 10  0 100", 2, 2), coded("11 01"));
    }

    #[test]
    fn rows_and_columns_are_skipped() {
        assert_eq!(read("0 010  0 1 101", 3, 2), coded("000 101"));
        assert_eq!(read("0 011  1 01 0 1 11", 3, 2), coded("001 101"));
    }

    #[test]
    fn tiles_and_what_they_leave_over() {
        // Horizontal tiles: 4 columns and 5 rows leave the first column and the first row.
        // The first tile's flags 0 and 5 are set (value 33, the eleventh pair).
        assert_eq!(
            read("0 11  0000 1010 1  1 01000  1 110", 4, 5),
            coded("0110 1100 0001 0000 0000")
        );
        // Vertical tiles: three rows, two columns.
        assert_eq!(read("0 11  0010", 2, 3), coded("10 00 00"));
        // Three flags are coded plainly, more by their complement.
        assert_eq!(read("0 11  00010 00111", 3, 2), coded("111 000"));
        assert_eq!(read("0 11  00011 1", 3, 2), coded("111 111"));
        assert_eq!(read("0 11  00011 0111", 3, 2), coded("111 110"));
    }

    #[test]
    fn differences_are_undone() {
        assert_eq!(read("0 001  100 0 0", 3, 2), coded("111 111"));
        assert_eq!(read("1 001  0 0 0", 3, 2), coded("111 111"));
    }

    /// Table 81, checked against its own statement that the codes are of 1, 4, 8 or 10 bits.
    #[test]
    fn every_tile_has_a_code() {
        let mut seen = [0_u32; 64];
        for code in 0..=0x3fff_u32 {
            let data = (code << 18).to_be_bytes();
            seen[usize::from(read_tile(&mut BitReader::new(&data)))] += 1;
        }
        assert!(seen.iter().all(|&count| count > 0));
        assert_eq!(seen[0], 1 << 13);
        assert_eq!(seen[1], 1 << 10);
        assert_eq!(seen[3], 1 << 6);
        assert_eq!(seen[7], 1 << 4);
        assert_eq!(seen[56], 1 << 4);
    }
}
