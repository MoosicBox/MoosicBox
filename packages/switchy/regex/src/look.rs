//! When a zero-width assertion holds.
//!
//! [`holds`] decides at a position of a haystack, with Unicode word characters decoded from the
//! bytes around it (what the NFA simulation uses). [`holds_between`] decides from the bytes on
//! either side alone, which is exact for every assertion except the Unicode word ones, where it
//! is exact as long as both sides are ASCII (the lazy DFA gives up on a search otherwise).

use crate::class::is_word_character;
use crate::hir::Look;
use crate::unit::Unit;

/// A set of assertions, one bit each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LookSet(u32);

impl LookSet {
    const fn bit(look: Look) -> u32 {
        1 << look as u32
    }

    pub const fn insert(&mut self, look: Look) {
        self.0 |= Self::bit(look);
    }

    pub const fn contains(self, look: Look) -> bool {
        self.0 & Self::bit(look) != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The assertions in the set.
    pub fn iter(self) -> impl Iterator<Item = Look> {
        let mut bits = self.0;
        std::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let i = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            Look::ALL.get(i).copied()
        })
    }
}

/// Whether code unit `u` is an ASCII word character.
pub const fn is_word_unit(u: u32) -> bool {
    matches!(u, 0x30..=0x39 | 0x41..=0x5A | 0x5F | 0x61..=0x7A)
}

/// ECMAScript line terminators.
pub const fn is_line_terminator(u: u32) -> bool {
    matches!(u, 0x0A | 0x0D | 0x2028 | 0x2029)
}

const fn is_high_surrogate(u: u32) -> bool {
    u >= 0xD800 && u <= 0xDBFF
}

const fn is_low_surrogate(u: u32) -> bool {
    u >= 0xDC00 && u <= 0xDFFF
}

/// The code unit ranges assertions tell apart (each range one kind), for unit classes.
pub const UNIT_SIDES: [(u32, u32); 11] = [
    (0x0A, 0x0A),
    (0x0D, 0x0D),
    (0x30, 0x39),
    (0x41, 0x5A),
    (0x5F, 0x5F),
    (0x61, 0x7A),
    (0x017F, 0x017F),
    (0x2028, 0x2029),
    (0x212A, 0x212A),
    (0xD800, 0xDBFF),
    (0xDC00, 0xDFFF),
];

/// Whether `look` holds at `at` in `haystack`.
pub fn holds<U: Unit>(look: Look, haystack: &[U], at: usize) -> bool {
    if look.is_unicode_word() {
        return U::holds_unicode_word(look, haystack, at);
    }
    let before = at.checked_sub(1).map(|i| u32::from(haystack[i].get()));
    let after = haystack.get(at).map(|u| u32::from(u.get()));
    holds_between(look, before, after)
}

/// Whether a Unicode word assertion holds at `at` in UTF-8 `haystack`.
pub fn holds_unicode_word(look: Look, haystack: &[u8], at: usize) -> bool {
    let word_before = || word_char_before(haystack, at);
    let word_after = || word_char_after(haystack, at);
    match look {
        Look::WordUnicode => word_before() != word_after(),
        Look::WordUnicodeNegate => {
            // Neither side may split a character: inside invalid UTF-8, \B does not hold.
            let before_ok = at == 0 || matches!(decode_last(&haystack[..at]), Some(Ok(_)));
            let after_ok = at == haystack.len() || matches!(decode(&haystack[at..]), Some(Ok(_)));
            before_ok && after_ok && word_before() == word_after()
        }
        Look::WordStartUnicode => !word_before() && word_after(),
        Look::WordEndUnicode => word_before() && !word_after(),
        Look::WordStartHalfUnicode => {
            (at == 0 || matches!(decode_last(&haystack[..at]), Some(Ok(_)))) && !word_before()
        }
        Look::WordEndHalfUnicode => {
            (at == haystack.len() || matches!(decode(&haystack[at..]), Some(Ok(_))))
                && !word_after()
        }
        _ => holds_between(
            look,
            at.checked_sub(1).map(|i| u32::from(haystack[i])),
            haystack.get(at).map(|&b| u32::from(b)),
        ),
    }
}

fn word_char_before(haystack: &[u8], at: usize) -> bool {
    matches!(decode_last(&haystack[..at]), Some(Ok(c)) if is_word_character(c))
}

fn word_char_after(haystack: &[u8], at: usize) -> bool {
    matches!(decode(&haystack[at..]), Some(Ok(c)) if is_word_character(c))
}

/// Whether `look` holds between code units `before` and `after` (`None` past either end), with
/// word characters taken to be ASCII.
pub fn holds_between(look: Look, before: Option<u32>, after: Option<u32>) -> bool {
    const LF: u32 = b'\n' as u32;
    const CR: u32 = b'\r' as u32;
    let word_before = before.is_some_and(is_word_unit);
    let word_after = after.is_some_and(is_word_unit);
    let fold_word =
        |u: Option<u32>| u.is_some_and(|u| is_word_unit(u) || u == 0x017F || u == 0x212A);
    match look {
        Look::Start => before.is_none(),
        Look::End => after.is_none(),
        Look::StartLf => before.is_none_or(|b| b == LF),
        Look::EndLf => after.is_none_or(|b| b == LF),
        Look::StartCrlf => match before {
            None | Some(LF) => true,
            Some(CR) => after != Some(LF),
            Some(_) => false,
        },
        Look::EndCrlf => match after {
            None | Some(CR) => true,
            Some(LF) => before != Some(CR),
            Some(_) => false,
        },
        Look::StartLineEs => before.is_none_or(is_line_terminator),
        Look::EndLineEs => after.is_none_or(is_line_terminator),
        Look::WordFoldEs => fold_word(before) != fold_word(after),
        Look::WordFoldEsNegate => fold_word(before) == fold_word(after),
        Look::NotAfterHighSurrogate => !before.is_some_and(is_high_surrogate),
        Look::NotBeforeLowSurrogate => !after.is_some_and(is_low_surrogate),
        Look::NotInsidePair => {
            !(before.is_some_and(is_high_surrogate) && after.is_some_and(is_low_surrogate))
        }
        Look::WordAscii | Look::WordUnicode => word_before != word_after,
        Look::WordAsciiNegate | Look::WordUnicodeNegate => word_before == word_after,
        Look::WordStartAscii | Look::WordStartUnicode => !word_before && word_after,
        Look::WordEndAscii | Look::WordEndUnicode => word_before && !word_after,
        Look::WordStartHalfAscii | Look::WordStartHalfUnicode => !word_before,
        Look::WordEndHalfAscii | Look::WordEndHalfUnicode => !word_after,
    }
}

/// The character `bytes` starts with: `None` when empty, `Err` when not valid UTF-8.
pub fn decode(bytes: &[u8]) -> Option<Result<char, u8>> {
    let first = *bytes.first()?;
    let len = match first {
        0x00..=0x7F => return Some(Ok(char::from(first))),
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => return Some(Err(first)),
    };
    if len > bytes.len() {
        return Some(Err(first));
    }
    std::str::from_utf8(&bytes[..len]).map_or(Some(Err(first)), |s| s.chars().next().map(Ok))
}

/// The character `bytes` ends with: `None` when empty, `Err` when not valid UTF-8.
pub fn decode_last(bytes: &[u8]) -> Option<Result<char, u8>> {
    let last = *bytes.last()?;
    let mut start = bytes.len() - 1;
    let limit = bytes.len().saturating_sub(4);
    while start > limit && bytes[start] & 0b1100_0000 == 0b1000_0000 {
        start -= 1;
    }
    match decode(&bytes[start..]) {
        None => None,
        Some(Ok(c)) => Some(Ok(c)),
        Some(Err(_)) => Some(Err(last)),
    }
}

/// Whether `at` is a character boundary of `bytes` (or its end).
pub fn is_char_boundary(bytes: &[u8], at: usize) -> bool {
    bytes
        .get(at)
        .map_or(at == bytes.len(), |&b| b <= 0x7F || b >= 0xC0)
}
