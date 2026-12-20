//! The static dictionary and its word transforms (RFC 7932 section 8, Appendices A
//! and B).

use crate::tables::TRANSFORMS;

/// The dictionary words, by length (Appendix A), generated from the RFC text.
static DICTIONARY: &[u8; 122_784] = include_bytes!("dictionary.bin");

/// log2 of the number of words of each length.
const NDBITS: [u8; 25] = [
    0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5,
];

/// Where the words of each length start.
const DOFFSET: [u32; 25] = {
    let mut offsets = [0; 25];
    let mut length = 4;
    while length < 24 {
        #[allow(clippy::cast_possible_truncation)]
        let words = (length as u32) * (1 << NDBITS[length]);
        offsets[length + 1] = offsets[length] + words;
        length += 1;
    }
    offsets
};

pub const MIN_WORD: usize = 4;
pub const MAX_WORD: usize = 24;
/// The longest transformed word: a 24-byte word with the longest prefix and suffix.
pub const MAX_TRANSFORMED: usize = 38;

/// The word that `word_id` names among the words of `length` (4..=24), transformed, in
/// `out`: its length, or `None` for a transform number past the list.
pub fn word(length: usize, word_id: usize, out: &mut [u8; MAX_TRANSFORMED]) -> Option<usize> {
    let bits = NDBITS[length];
    let index = word_id & ((1 << bits) - 1);
    let (prefix, kind, suffix) = *TRANSFORMS.get(word_id >> bits)?;
    let start = DOFFSET[length] as usize + index * length;
    let base = &DICTIONARY[start..start + length];
    let mut n = prefix.len();
    out[..n].copy_from_slice(prefix);
    let word = match kind {
        0..=2 => base,
        3..=11 => &base[usize::from(kind - 2).min(length)..],
        _ => &base[..length - usize::from(kind - 11).min(length)],
    };
    out[n..n + word.len()].copy_from_slice(word);
    match kind {
        1 => {
            if !word.is_empty() {
                ferment(&mut out[n..n + word.len()], 0);
            }
        }
        2 => {
            let mut i = 0;
            while i < word.len() {
                i += ferment(&mut out[n..n + word.len()], i);
            }
        }
        _ => {}
    }
    n += word.len();
    out[n..n + suffix.len()].copy_from_slice(suffix);
    Some(n + suffix.len())
}

/// The RFC's `Ferment`: upper-case one UTF-8 character's worth of bytes, returning how
/// many bytes it spans.
const fn ferment(word: &mut [u8], pos: usize) -> usize {
    if word[pos] < 192 {
        if word[pos].is_ascii_lowercase() {
            word[pos] ^= 32;
        }
        1
    } else if word[pos] < 224 {
        if pos + 1 < word.len() {
            word[pos + 1] ^= 32;
        }
        2
    } else {
        if pos + 2 < word.len() {
            word[pos + 2] ^= 5;
        }
        3
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_cover_the_dictionary() {
        assert_eq!(
            DOFFSET[24] as usize + 24 * (1 << NDBITS[24]),
            DICTIONARY.len()
        );
    }

    #[test]
    fn transforms_apply() {
        let mut out = [0; MAX_TRANSFORMED];
        // The first 4-byte word is "time".
        let n = word(4, 0, &mut out).unwrap();
        assert_eq!(&out[..n], b"time");
        // Transform 9 is FermentFirst; 44 is FermentAll; 3 is OmitFirst1; 12 OmitLast1.
        let n = word(4, 9 << 10, &mut out).unwrap();
        assert_eq!(&out[..n], b"Time");
        let n = word(4, 44 << 10, &mut out).unwrap();
        assert_eq!(&out[..n], b"TIME");
        let n = word(4, 3 << 10, &mut out).unwrap();
        assert_eq!(&out[..n], b"ime");
        let n = word(4, 12 << 10, &mut out).unwrap();
        assert_eq!(&out[..n], b"tim");
        // Transform 73: " the " + word + " of the ".
        let n = word(4, 73 << 10, &mut out).unwrap();
        assert_eq!(&out[..n], b" the time of the ");
        assert_eq!(word(4, 121 << 10, &mut out), None);
    }

    #[test]
    fn every_word_and_transform_fits() {
        let mut out = [0; MAX_TRANSFORMED];
        for (length, &bits) in NDBITS.iter().enumerate().skip(MIN_WORD) {
            for id in 0..(121 << bits) {
                assert!(word(length, id, &mut out).is_some());
            }
        }
    }
}
