//! The normalization engine: segment-wise decomposition, canonical ordering and
//! composition, generic over UTF-8 and UTF-16 text.
//!
//! Text is cut into segments, each starting at a *boundary*: a character with canonical
//! combining class 0 whose quick-check value for the mode is `Yes`. Nothing composes or
//! reorders across a boundary (the generator checks the properties this relies on), so each
//! segment normalizes on its own. A segment whose characters are all quick-check `Yes` and
//! in canonical order is already normalized and is copied (or, for borrowed output, left
//! alone); only the others are decomposed, reordered and recomposed.

use std::ops::Range;

use crate::props::{
    CWKCF, NFD_QC_NO, NFKC_CF_EMPTY, NFKD_QC_NO, QC_MAYBE, QC_NO, QC_YES, ccc, compose,
    decomposition, fold, hangul_decomposition, is_hangul_syllable, nfc_qc, nfkc_casefold_exception,
    nfkc_qc, props,
};

/// What a normalization run produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
    /// `toNFKC_Casefold`.
    NfkcCasefold,
    /// `toNFKC_Simple_Casefold`.
    NfkcSimpleCasefold,
}

impl Mode {
    const fn compat(self) -> bool {
        !matches!(self, Self::Nfc | Self::Nfd)
    }

    pub const fn composes(self) -> bool {
        !matches!(self, Self::Nfd | Self::Nfkd)
    }

    /// Every code point below this is a boundary with quick-check `Yes`.
    pub const fn fast_below(self) -> u32 {
        match self {
            Self::Nfc => 0x300,
            Self::Nfd => 0xC0,
            Self::Nfkc | Self::Nfkd => 0xA0,
            Self::NfkcCasefold | Self::NfkcSimpleCasefold => 0x41,
        }
    }

    /// The ASCII characters (as a bit set) that are boundaries with quick-check `Yes`.
    pub const fn ascii_boundaries(self) -> u128 {
        match self {
            Self::NfkcCasefold | Self::NfkcSimpleCasefold => !(((1 << 26) - 1) << 0x41),
            _ => u128::MAX,
        }
    }

    /// The quick-check value (`QC_YES`, `QC_MAYBE` or `QC_NO`) in a properties value. For
    /// the casefold modes, characters that change under `NFKC_Casefold` are `No`.
    #[inline]
    pub const fn quick_check(self, p: u16) -> u16 {
        match self {
            Self::Nfc => nfc_qc(p),
            Self::Nfkc => nfkc_qc(p),
            Self::Nfd => {
                if p & NFD_QC_NO == 0 {
                    QC_YES
                } else {
                    QC_NO
                }
            }
            Self::Nfkd => {
                if p & NFKD_QC_NO == 0 {
                    QC_YES
                } else {
                    QC_NO
                }
            }
            Self::NfkcCasefold | Self::NfkcSimpleCasefold => {
                if p & CWKCF == 0 {
                    nfc_qc(p)
                } else {
                    QC_NO
                }
            }
        }
    }

    /// Whether `cp` starts a segment.
    #[inline]
    pub fn is_boundary(self, cp: u32) -> bool {
        if cp < self.fast_below() {
            return true;
        }
        let p = props(cp);
        ccc(p) == 0 && self.quick_check(p) == QC_YES
    }
}

// A buffered character: code point in bits 0..21, combining class in 21..29, and bit 29
// set when it may compose with a preceding starter (`NFC_QC=Maybe`).
const CP_MASK: u32 = 0x1F_FFFF;
const MAYBE: u32 = 1 << 29;

#[inline]
fn entry(cp: u32, p: u16) -> u32 {
    let maybe = if nfc_qc(p) == QC_MAYBE { MAYBE } else { 0 };
    cp | (u32::from(ccc(p)) << 21) | maybe
}

#[inline]
pub const fn entry_cp(e: u32) -> u32 {
    e & CP_MASK
}

#[inline]
const fn entry_ccc(e: u32) -> u32 {
    (e >> 21) & 0xFF
}

/// Appends the full decomposition of `cp` (properties `p`).
#[inline]
fn push_decomposed(cp: u32, p: u16, compat: bool, buf: &mut Vec<u32>) {
    let flag = if compat { NFKD_QC_NO } else { NFD_QC_NO };
    if p & flag == 0 {
        buf.push(entry(cp, p));
    } else if is_hangul_syllable(cp) {
        let (l, v, t) = hangul_decomposition(cp);
        buf.push(l);
        buf.push(v | MAYBE);
        if t != 0 {
            buf.push(t | MAYBE);
        }
    } else if let Some(mapping) = decomposition(cp, compat) {
        for c in mapping.chars() {
            let c = c as u32;
            buf.push(entry(c, props(c)));
        }
    } else {
        buf.push(entry(cp, p));
    }
}

/// Appends `NFKC_Casefold(cp)` (or the simple variant), canonically decomposed.
fn push_casefolded(cp: u32, p: u16, simple: bool, buf: &mut Vec<u32>) {
    if p & CWKCF == 0 {
        push_decomposed(cp, p, false, buf);
        return;
    }
    if let Some(mapping) = nfkc_casefold_exception(cp, simple) {
        for c in mapping.chars() {
            let c = c as u32;
            buf.push(entry(c, props(c)));
        }
        return;
    }
    // NFKD, drop characters that map to nothing, case fold, NFKD the folding.
    let fold_one = |d: u32, pd: u16, buf: &mut Vec<u32>| {
        if pd & NFKC_CF_EMPTY != 0 {
            return;
        }
        match fold(d) {
            None => buf.push(entry(d, pd)),
            Some((s, full)) => match full {
                Some(full) if !simple => {
                    for f in full.chars() {
                        let f = f as u32;
                        push_decomposed(f, props(f), true, buf);
                    }
                }
                _ => push_decomposed(s, props(s), true, buf),
            },
        }
    };
    // Hangul syllables never change, so `decomposition` (which leaves them out) suffices.
    if p & NFKD_QC_NO != 0
        && let Some(mapping) = decomposition(cp, true)
    {
        for d in mapping.chars() {
            let d = d as u32;
            fold_one(d, props(d), buf);
        }
    } else {
        fold_one(cp, p, buf);
    }
}

/// Appends the decomposed (and, in the casefold modes, mapped) form of `cp`.
#[inline]
pub fn push_mode(cp: u32, mode: Mode, buf: &mut Vec<u32>) {
    let p = props(cp);
    match mode {
        Mode::NfkcCasefold => push_casefolded(cp, p, false, buf),
        Mode::NfkcSimpleCasefold => push_casefolded(cp, p, true, buf),
        _ => push_decomposed(cp, p, mode.compat(), buf),
    }
}

/// Stable-sorts each run of non-starters by combining class.
fn canonical_order(buf: &mut [u32]) {
    let mut i = 0;
    while i < buf.len() {
        if entry_ccc(buf[i]) == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < buf.len() && entry_ccc(buf[i]) != 0 {
            i += 1;
        }
        if i - start > 1 {
            buf[start..i].sort_by_key(|&e| entry_ccc(e));
        }
    }
}

/// The canonical composition algorithm (UAX #15 section 3.11 / D117) over a decomposed,
/// canonically ordered buffer.
fn compose_in_place(buf: &mut Vec<u32>) {
    if buf.len() < 2 {
        return;
    }
    let mut starter = 0;
    // 256: nothing may compose with a leading non-starter.
    let mut last_class = if entry_ccc(buf[0]) == 0 { 0 } else { 256 };
    let mut len = 1;
    for i in 1..buf.len() {
        let e = buf[i];
        let class = entry_ccc(e);
        if e & MAYBE != 0
            && (last_class < class || last_class == 0)
            && let Some(c) = compose(entry_cp(buf[starter]), entry_cp(e))
        {
            buf[starter] = entry(c, props(c));
            continue;
        }
        if class == 0 {
            starter = len;
        }
        last_class = class;
        buf[len] = e;
        len += 1;
    }
    buf.truncate(len);
}

/// Normalizes the decomposed buffer: canonical ordering, then composition if the mode
/// composes.
#[inline]
pub fn finish(buf: &mut Vec<u32>, mode: Mode) {
    canonical_order(buf);
    if mode.composes() {
        compose_in_place(buf);
    }
}

/// Text in some encoding.
pub trait Encoding {
    type Slice: ?Sized;
    type Buf;
    type Iter<'a>: Iterator<Item = (usize, u32)>
    where
        Self: 'a;

    /// Code points with their starting positions. Lone surrogates (UTF-16) are code points.
    fn iter(s: &Self::Slice) -> Self::Iter<'_>;
    fn len(s: &Self::Slice) -> usize;
    fn sub(s: &Self::Slice, range: Range<usize>) -> &Self::Slice;
    fn with_capacity(n: usize) -> Self::Buf;
    fn push_slice(buf: &mut Self::Buf, s: &Self::Slice);
    fn push_cp(buf: &mut Self::Buf, cp: u32);
    /// The number of code units `cp` takes.
    fn cp_len(cp: u32) -> usize;
    /// The first position at or after `pos` whose code unit is not a trivial boundary: an
    /// ASCII character whose bit is set in `ascii`, or (UTF-16) any unit below `below`
    /// (which is at most 0x300, and at most 0x80 when `ascii` is not full).
    fn skip_trivial(s: &Self::Slice, pos: usize, below: u32, ascii: u128) -> usize;
    /// The code point starting at `pos` (a code point boundary before the end) and the
    /// position after it.
    fn decode(s: &Self::Slice, pos: usize) -> (u32, usize);
}

pub struct Utf8;

pub struct Utf8Iter<'a>(std::str::CharIndices<'a>);

impl Iterator for Utf8Iter<'_> {
    type Item = (usize, u32);

    #[inline]
    fn next(&mut self) -> Option<(usize, u32)> {
        self.0.next().map(|(i, c)| (i, c as u32))
    }
}

impl Encoding for Utf8 {
    type Slice = str;
    type Buf = String;
    type Iter<'a> = Utf8Iter<'a>;

    #[inline]
    fn iter(s: &str) -> Utf8Iter<'_> {
        Utf8Iter(s.char_indices())
    }

    #[inline]
    fn len(s: &str) -> usize {
        s.len()
    }

    #[inline]
    fn sub(s: &str, range: Range<usize>) -> &str {
        &s[range]
    }

    fn with_capacity(n: usize) -> String {
        String::with_capacity(n)
    }

    #[inline]
    fn push_slice(buf: &mut String, s: &str) {
        buf.push_str(s);
    }

    #[inline]
    fn push_cp(buf: &mut String, cp: u32) {
        // Every code point here is a scalar value: UTF-8 input has no surrogates and the
        // tables map scalar values to scalar values.
        buf.push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
    }

    #[inline]
    fn cp_len(cp: u32) -> usize {
        char::from_u32(cp).map_or(3, char::len_utf8)
    }

    #[inline]
    fn skip_trivial(s: &str, pos: usize, _below: u32, ascii: u128) -> usize {
        let bytes = &s.as_bytes()[pos..];
        let n = if ascii == u128::MAX {
            bytes.iter().position(|&b| b >= 0x80)
        } else {
            bytes
                .iter()
                .position(|&b| b >= 0x80 || (ascii >> b) & 1 == 0)
        };
        pos + n.unwrap_or(bytes.len())
    }

    #[inline]
    fn decode(s: &str, pos: usize) -> (u32, usize) {
        let b = s.as_bytes();
        let b0 = u32::from(b[pos]);
        let cont = |i: usize| u32::from(b[pos + i]) & 0x3F;
        if b0 < 0x80 {
            (b0, pos + 1)
        } else if b0 < 0xE0 {
            (((b0 & 0x1F) << 6) | cont(1), pos + 2)
        } else if b0 < 0xF0 {
            (((b0 & 0x0F) << 12) | (cont(1) << 6) | cont(2), pos + 3)
        } else {
            (
                ((b0 & 0x07) << 18) | (cont(1) << 12) | (cont(2) << 6) | cont(3),
                pos + 4,
            )
        }
    }
}

pub struct Utf16;

/// UTF-16 code points with positions; a lone surrogate is yielded as itself.
pub struct Utf16Iter<'a> {
    units: &'a [u16],
    pos: usize,
}

impl Iterator for Utf16Iter<'_> {
    type Item = (usize, u32);

    #[inline]
    fn next(&mut self) -> Option<(usize, u32)> {
        let start = self.pos;
        let unit = u32::from(*self.units.get(start)?);
        self.pos += 1;
        if (0xD800..0xDC00).contains(&unit)
            && let Some(&low) = self.units.get(self.pos)
            && (0xDC00..0xE000).contains(&low)
        {
            self.pos += 1;
            return Some((
                start,
                0x1_0000 + ((unit - 0xD800) << 10) + (u32::from(low) - 0xDC00),
            ));
        }
        Some((start, unit))
    }
}

impl Encoding for Utf16 {
    type Slice = [u16];
    type Buf = Vec<u16>;
    type Iter<'a> = Utf16Iter<'a>;

    #[inline]
    fn iter(s: &[u16]) -> Utf16Iter<'_> {
        Utf16Iter { units: s, pos: 0 }
    }

    #[inline]
    fn len(s: &[u16]) -> usize {
        s.len()
    }

    #[inline]
    fn sub(s: &[u16], range: Range<usize>) -> &[u16] {
        &s[range]
    }

    fn with_capacity(n: usize) -> Vec<u16> {
        Vec::with_capacity(n)
    }

    #[inline]
    fn push_slice(buf: &mut Vec<u16>, s: &[u16]) {
        buf.extend_from_slice(s);
    }

    #[inline]
    #[allow(clippy::cast_possible_truncation)]
    fn push_cp(buf: &mut Vec<u16>, cp: u32) {
        if cp < 0x1_0000 {
            buf.push(cp as u16);
        } else {
            let v = cp - 0x1_0000;
            buf.push(0xD800 | (v >> 10) as u16);
            buf.push(0xDC00 | (v & 0x3FF) as u16);
        }
    }

    #[inline]
    fn cp_len(cp: u32) -> usize {
        if cp < 0x1_0000 { 1 } else { 2 }
    }

    #[inline]
    fn skip_trivial(s: &[u16], pos: usize, below: u32, ascii: u128) -> usize {
        let units = &s[pos..];
        let n = if ascii == u128::MAX {
            units.iter().position(|&u| u32::from(u) >= below)
        } else {
            units.iter().position(|&u| {
                if u < 0x80 {
                    (ascii >> u) & 1 == 0
                } else {
                    u32::from(u) >= below
                }
            })
        };
        pos + n.unwrap_or(units.len())
    }

    #[inline]
    fn decode(s: &[u16], pos: usize) -> (u32, usize) {
        let mut iter = Utf16Iter { units: s, pos };
        let (_, cp) = iter.next().unwrap_or((pos, 0));
        (cp, iter.pos)
    }
}

/// Calls `on_dirty` with the range of each segment that may not be normalized, stopping
/// early when it returns `false`. Returns `false` if it was stopped.
#[inline]
fn scan<E: Encoding>(
    s: &E::Slice,
    mode: Mode,
    mut on_dirty: impl FnMut(Range<usize>) -> bool,
) -> bool {
    let fast = mode.fast_below();
    let ascii = mode.ascii_boundaries();
    let mut seg_start = 0;
    let mut dirty = false;
    let mut last_class = 0;
    let len = E::len(s);
    let mut pos = 0;
    while pos < len {
        // A run of single-unit characters below the threshold (mostly ASCII) is all
        // boundaries; the last of them starts the segment that follows.
        let skipped = E::skip_trivial(s, pos, fast, ascii);
        let run_start = pos;
        let start = if skipped > pos {
            pos = skipped;
            skipped - 1
        } else {
            let (cp, next) = E::decode(s, pos);
            let start = pos;
            pos = next;
            if cp >= fast {
                let p = props(cp);
                let class = ccc(p);
                let qc = mode.quick_check(p);
                if class != 0 || qc != QC_YES {
                    if qc != QC_YES || (class != 0 && last_class > class) {
                        dirty = true;
                    }
                    last_class = class;
                    continue;
                }
            }
            start
        };
        if dirty {
            // The dirty segment ends at the first boundary of this run.
            if !on_dirty(seg_start..run_start) {
                return false;
            }
            dirty = false;
        }
        seg_start = start;
        last_class = 0;
    }
    !dirty || on_dirty(seg_start..len)
}

/// Normalizes `segment` into `buf` and reports whether the result differs from it.
fn normalize_segment<E: Encoding>(segment: &E::Slice, mode: Mode, buf: &mut Vec<u32>) -> bool {
    buf.clear();
    for (_, cp) in E::iter(segment) {
        push_mode(cp, mode, buf);
    }
    finish(buf, mode);
    !E::iter(segment)
        .map(|(_, cp)| cp)
        .eq(buf.iter().map(|&e| entry_cp(e)))
}

/// Normalizes `s`, returning `None` when it is already normalized.
pub fn normalize<E: Encoding>(s: &E::Slice, mode: Mode) -> Option<E::Buf> {
    let mut out: Option<E::Buf> = None;
    let mut copied = 0;
    let mut buf = Vec::new();
    scan::<E>(s, mode, |range| {
        let segment = E::sub(s, range.clone());
        if normalize_segment::<E>(segment, mode, &mut buf) {
            let len = E::len(s);
            let o = out.get_or_insert_with(|| E::with_capacity(len + len / 4 + 8));
            E::push_slice(o, E::sub(s, copied..range.start));
            for &e in &buf {
                E::push_cp(o, entry_cp(e));
            }
            copied = range.end;
        }
        true
    });
    out.map(|mut o| {
        E::push_slice(&mut o, E::sub(s, copied..E::len(s)));
        o
    })
}

/// Normalizes `s`, appending the result to `out`.
pub fn normalize_to<E: Encoding>(s: &E::Slice, mode: Mode, out: &mut E::Buf) {
    let mut copied = 0;
    let mut buf = Vec::new();
    scan::<E>(s, mode, |range| {
        let segment = E::sub(s, range.clone());
        if normalize_segment::<E>(segment, mode, &mut buf) {
            E::push_slice(out, E::sub(s, copied..range.start));
            for &e in &buf {
                E::push_cp(out, entry_cp(e));
            }
            copied = range.end;
        }
        true
    });
    E::push_slice(out, E::sub(s, copied..E::len(s)));
}

/// Whether `s` is normalized (exact, without allocating output).
pub fn is_normalized<E: Encoding>(s: &E::Slice, mode: Mode) -> bool {
    let mut buf = Vec::new();
    scan::<E>(s, mode, |range| {
        !normalize_segment::<E>(E::sub(s, range), mode, &mut buf)
    })
}

/// The UAX #15 section 9 quick check: `QC_YES`, `QC_NO` or `QC_MAYBE`.
pub fn quick_check<E: Encoding>(s: &E::Slice, mode: Mode) -> u16 {
    let fast = mode.fast_below();
    let ascii = mode.ascii_boundaries();
    let mut last_class = 0;
    let mut result = QC_YES;
    let len = E::len(s);
    let mut pos = 0;
    while pos < len {
        let skipped = E::skip_trivial(s, pos, fast, ascii);
        if skipped > pos {
            pos = skipped;
            last_class = 0;
            continue;
        }
        let (cp, next) = E::decode(s, pos);
        pos = next;
        if cp < fast {
            last_class = 0;
            continue;
        }
        let p = props(cp);
        let class = ccc(p);
        if last_class > class && class != 0 {
            return QC_NO;
        }
        match mode.quick_check(p) {
            QC_NO => return QC_NO,
            QC_MAYBE => result = QC_MAYBE,
            _ => {}
        }
        last_class = class;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_below_is_sound() {
        for mode in [
            Mode::Nfc,
            Mode::Nfd,
            Mode::Nfkc,
            Mode::Nfkd,
            Mode::NfkcCasefold,
            Mode::NfkcSimpleCasefold,
        ] {
            for cp in 0..mode.fast_below() {
                let p = props(cp);
                assert_eq!(ccc(p), 0, "{mode:?} {cp:04X}");
                assert_eq!(mode.quick_check(p), QC_YES, "{mode:?} {cp:04X}");
            }
            for cp in 0..0x80u32 {
                let trivial = (mode.ascii_boundaries() >> cp) & 1 != 0;
                assert_eq!(trivial, mode.is_boundary(cp), "{mode:?} {cp:04X}");
            }
        }
    }

    #[test]
    fn utf16_iter_handles_lone_surrogates() {
        let units = [0x61, 0xD800, 0x62, 0xD83D, 0xDE00, 0xDC00];
        let v: Vec<(usize, u32)> = Utf16::iter(&units).collect();
        assert_eq!(
            v,
            [(0, 0x61), (1, 0xD800), (2, 0x62), (3, 0x1F600), (5, 0xDC00)]
        );
    }
}
