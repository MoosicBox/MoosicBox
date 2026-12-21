//! The code units a haystack is made of: bytes (UTF-8 text, raw bytes, Latin-1 text) or 16-bit
//! units (UTF-16 text). Every engine is written once over [`Unit`].

use crate::hir::Look;

/// A haystack's code unit.
pub trait Unit: Copy + Eq + Ord + std::fmt::Debug + Send + Sync + 'static {
    /// Whether this is the 16-bit unit (an NFA compiled for it reads 16-bit transitions).
    const WIDE: bool;

    /// The unit as a transition bound.
    fn get(self) -> u16;

    /// The haystack's bytes in memory order (two per unit for 16-bit units, native endian).
    fn bytes(haystack: &[Self]) -> &[u8];

    /// Whether a Unicode word assertion holds at `at` (only byte haystacks, decoded as UTF-8,
    /// have them; elsewhere words are ASCII).
    fn holds_unicode_word(look: Look, haystack: &[Self], at: usize) -> bool;
}

impl Unit for u8 {
    const WIDE: bool = false;

    #[inline]
    fn get(self) -> u16 {
        u16::from(self)
    }

    #[inline]
    fn bytes(haystack: &[Self]) -> &[u8] {
        haystack
    }

    fn holds_unicode_word(look: Look, haystack: &[Self], at: usize) -> bool {
        crate::look::holds_unicode_word(look, haystack, at)
    }
}

impl Unit for u16 {
    const WIDE: bool = true;

    #[inline]
    fn get(self) -> u16 {
        self
    }

    #[inline]
    fn bytes(haystack: &[Self]) -> &[u8] {
        crate::simd::units_as_bytes(haystack)
    }

    fn holds_unicode_word(look: Look, haystack: &[Self], at: usize) -> bool {
        let unit = |i: usize| haystack.get(i).map(|&u| u32::from(u));
        crate::look::holds_between(look, at.checked_sub(1).and_then(unit), unit(at))
    }
}
