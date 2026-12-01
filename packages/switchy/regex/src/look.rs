//! When a zero-width assertion holds.
//!
//! [`holds`] decides at a position of a haystack, with Unicode word characters decoded from the
//! bytes around it (what the NFA simulation uses). [`holds_between`] decides from the bytes on
//! either side alone, which is exact for every assertion except the Unicode word ones, where it
//! is exact as long as both sides are ASCII (the lazy DFA gives up on a search otherwise).

use crate::class::is_word_character;
use crate::hir::Look;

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
}

pub const fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Whether `look` holds at `at` in `haystack`.
pub fn holds(look: Look, haystack: &[u8], at: usize) -> bool {
    let before = at.checked_sub(1).map(|i| haystack[i]);
    let after = haystack.get(at).copied();
    if !look.is_unicode_word() {
        return holds_between(look, before, after);
    }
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
        _ => unreachable!("only Unicode word assertions reach here"),
    }
}

fn word_char_before(haystack: &[u8], at: usize) -> bool {
    matches!(decode_last(&haystack[..at]), Some(Ok(c)) if is_word_character(c))
}

fn word_char_after(haystack: &[u8], at: usize) -> bool {
    matches!(decode(&haystack[at..]), Some(Ok(c)) if is_word_character(c))
}

/// Whether `look` holds between `before` and `after` (`None` past either end), with word
/// characters taken to be ASCII.
pub fn holds_between(look: Look, before: Option<u8>, after: Option<u8>) -> bool {
    let word_before = before.is_some_and(is_word_byte);
    let word_after = after.is_some_and(is_word_byte);
    match look {
        Look::Start => before.is_none(),
        Look::End => after.is_none(),
        Look::StartLf => before.is_none_or(|b| b == b'\n'),
        Look::EndLf => after.is_none_or(|b| b == b'\n'),
        Look::StartCrlf => match before {
            None | Some(b'\n') => true,
            Some(b'\r') => after != Some(b'\n'),
            Some(_) => false,
        },
        Look::EndCrlf => match after {
            None | Some(b'\r') => true,
            Some(b'\n') => before != Some(b'\r'),
            Some(_) => false,
        },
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
