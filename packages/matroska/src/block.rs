//! Blocks: their header, and the frames laced into them.

use bytes::Bytes;

use crate::{
    ebml::{signed_vint, vint},
    error::{Error, Result},
};

/// The keyframe flag of a `SimpleBlock`.
pub const FLAG_KEYFRAME: u8 = 0x80;
/// The flag of a block to decode but not show.
pub const FLAG_INVISIBLE: u8 = 0x08;
/// The flag of a `SimpleBlock` that may be dropped.
pub const FLAG_DISCARDABLE: u8 = 0x01;

const LACING_MASK: u8 = 0x06;
const LACING_XIPH: u8 = 0x02;
const LACING_FIXED: u8 = 0x04;
const LACING_EBML: u8 = 0x06;

/// Splits the data after a block's header, at byte `offset` of the file, into its frames.
pub fn split_frames(flags: u8, data: &Bytes, offset: u64) -> Result<Vec<Bytes>> {
    let lacing = flags & LACING_MASK;
    if lacing == 0 {
        return Ok(vec![data.clone()]);
    }
    let cut_off = || Error::invalid(offset, "a block's lacing is cut off");
    let count = usize::from(*data.first().ok_or_else(cut_off)?) + 1;
    let mut position = 1;
    let mut sizes = Vec::with_capacity(count);
    match lacing {
        LACING_XIPH => {
            for _ in 1..count {
                let mut size = 0;
                loop {
                    let byte = *data.get(position).ok_or_else(cut_off)?;
                    position += 1;
                    size += usize::from(byte);
                    if byte != u8::MAX {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
        LACING_EBML => {
            let mut size = 0;
            for index in 1..count {
                let rest = &data[position..];
                let (value, length) = if index == 1 {
                    vint(rest).and_then(|(x, length)| Some((i64::try_from(x).ok()?, length)))
                } else {
                    signed_vint(rest)
                }
                .ok_or_else(cut_off)?;
                position += length;
                // Sizes and differences have at most 56 bits, and there are at most 255.
                size += value;
                sizes
                    .push(usize::try_from(size).map_err(|_| {
                        Error::invalid(offset, "a laced frame has a negative size")
                    })?);
            }
        }
        LACING_FIXED => {
            let total = data.len() - position;
            if !total.is_multiple_of(count) {
                return Err(Error::invalid(offset, "laced frames are not of equal size"));
            }
            sizes.resize(count - 1, total / count);
        }
        _ => unreachable!("the mask leaves four values"),
    }
    let mut frames = Vec::with_capacity(count);
    for size in sizes {
        let end = position
            .checked_add(size)
            .filter(|x| *x <= data.len())
            .ok_or_else(|| Error::invalid(offset, "a laced frame is larger than its block"))?;
        frames.push(data.slice(position..end));
        position = end;
    }
    frames.push(data.slice(position..));
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn split(flags: u8, data: &[u8]) -> Result<Vec<Vec<u8>>> {
        let frames = split_frames(flags, &Bytes::copy_from_slice(data), 9)?;
        Ok(frames.iter().map(|x| x.to_vec()).collect())
    }

    #[test]
    fn a_block_without_lacing_is_one_frame() {
        assert_eq!(split(0x80, &[1, 2]).unwrap(), [vec![1, 2]]);
        assert_eq!(split(0, &[]).unwrap(), [vec![]]);
    }

    #[test]
    fn xiph_sizes_continue_after_255() {
        let mut data = vec![2, 255, 1, 1];
        data.extend([7; 256]);
        data.extend([8, 9, 9]);
        assert_eq!(
            split(0x02, &data).unwrap(),
            [vec![7; 256], vec![8], vec![9, 9]]
        );
    }

    #[test]
    fn ebml_sizes_are_differences() {
        // Four frames: 3, 3 - 1, 2 + 0, and the rest
        let data = [3, 0x83, 0xBE, 0xBF, 1, 1, 1, 2, 2, 3, 3, 4];
        assert_eq!(
            split(0x06, &data).unwrap(),
            [vec![1, 1, 1], vec![2, 2], vec![3, 3], vec![4]]
        );
    }

    #[test]
    fn fixed_frames_share_the_block_equally() {
        assert_eq!(
            split(0x04, &[1, 1, 2, 3, 4]).unwrap(),
            [vec![1, 2], vec![3, 4]]
        );
        assert!(split(0x04, &[1, 1, 2, 3]).is_err());
    }

    #[test]
    fn a_lace_of_one_frame_is_the_rest_of_the_block() {
        for flags in [0x02, 0x04, 0x06] {
            assert_eq!(split(flags, &[0, 5, 6]).unwrap(), [vec![5, 6]]);
        }
    }

    #[test]
    fn broken_lacing_is_refused() {
        // No count, sizes cut off, frames too large, a negative size
        for flags in [0x02, 0x04, 0x06] {
            assert!(split(flags, &[]).is_err());
        }
        assert!(split(0x02, &[1, 255]).is_err());
        assert!(split(0x06, &[2, 0x81]).is_err());
        assert!(split(0x02, &[1, 5, 0]).is_err());
        assert!(split(0x06, &[2, 0x81, 0x80, 0, 0]).is_err());
    }
}
