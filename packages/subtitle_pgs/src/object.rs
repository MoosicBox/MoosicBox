//! Objects: the run-length coded bitmaps.

use crate::bytes::Bytes;

/// The largest object the format allows, either way.
pub const MAX_SIDE: u16 = 4_096;

/// The palette index that is always invisible.
pub const INVISIBLE: u8 = 0xff;

/// An object as it is sent, perhaps in several segments.
#[derive(Debug, Clone, Default)]
pub struct Object {
    pub width: u16,
    pub height: u16,
    /// Its coded lines, as many bytes as `size` once it is complete.
    pub data: Vec<u8>,
    pub size: usize,
}

/// Part of an object, in its pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Object {
    pub const fn is_complete(&self) -> bool {
        self.data.len() >= self.size
    }

    /// The palette indices within `rect`, which lies inside of the object. Pixels missing
    /// from the data are invisible.
    pub fn decode(&self, rect: Rect) -> Vec<u8> {
        let mut indices = vec![INVISIBLE; rect.width * rect.height];
        let mut data = Bytes(&self.data);
        let (mut line, mut column) = (0, 0);
        while line < rect.y + rect.height {
            let Some((color, run)) = read_run(&mut data) else {
                break;
            };
            if run == 0 {
                (line, column) = (line + 1, 0);
                continue;
            }
            // What runs past the end of a line is dropped.
            if let Some(row) = line.checked_sub(rect.y) {
                let within = |column: usize| column.clamp(rect.x, rect.x + rect.width) - rect.x;
                let row = &mut indices[row * rect.width..][..rect.width];
                row[within(column)..within(column + run)].fill(color);
            }
            column += run;
        }
        indices
    }
}

/// A colour and how many pixels have it; 0 ends the line.
fn read_run(data: &mut Bytes<'_>) -> Option<(u8, usize)> {
    let color = data.u8()?;
    if color != 0 {
        return Some((color, 1));
    }
    let flags = data.u8()?;
    let mut run = usize::from(flags & 0x3f);
    if flags & 0x40 != 0 {
        run = run << 8 | usize::from(data.u8()?);
    }
    let color = if flags & 0x80 != 0 { data.u8()? } else { 0 };
    // A run of no pixels that names a colour does not end the line, but no encoder writes it.
    Some((color, run))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Rect = Rect {
        x: 0,
        y: 0,
        width: 70,
        height: 3,
    };

    fn object(data: &[u8]) -> Object {
        Object {
            width: 70,
            height: 3,
            data: data.to_vec(),
            size: data.len(),
        }
    }

    #[test]
    fn every_kind_of_run() {
        // One pixel, two of colour 0, three of 9, 65 of 0 (one too many); 70 of 7 and nothing.
        let object = object(&[5, 0, 2, 0, 0x83, 9, 0, 0x40, 65, 0, 0, 0, 0xc0, 70, 7, 0, 0]);
        let indices = object.decode(ALL);
        assert_eq!(indices[..8], [5, 0, 0, 9, 9, 9, 0, 0]);
        assert!(indices[6..70].iter().all(|&index| index == 0));
        assert!(indices[70..140].iter().all(|&index| index == 7));
        assert!(indices[140..].iter().all(|&index| index == INVISIBLE));
    }

    #[test]
    fn a_part_is_cut_out() {
        let object = object(&[1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0, 0, 0x83, 9]);
        let rect = Rect {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        };
        assert_eq!(object.decode(rect), [6, 7, 9, 9]);
    }

    #[test]
    fn cut_data_leaves_the_rest_invisible() {
        assert_eq!(object(&[0, 0xc0]).decode(ALL), [INVISIBLE; 210]);
        assert_eq!(object(&[]).decode(ALL), [INVISIBLE; 210]);
    }
}
