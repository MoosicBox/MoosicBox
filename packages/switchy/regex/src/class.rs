//! Sets of characters or bytes as sorted, non-adjacent ranges, with the set operations classes
//! need and simple case folding.

use crate::unicode_tables::case_folding_simple::CASE_FOLDING_SIMPLE;

/// A value a class ranges over: a Unicode scalar value or a byte.
pub trait Bound: Copy + Ord + std::fmt::Debug {
    const MIN: Self;
    const MAX: Self;
    /// The next value, skipping values that do not exist (surrogates).
    fn increment(self) -> Self;
    /// The previous value, skipping values that do not exist (surrogates).
    fn decrement(self) -> Self;
}

impl Bound for char {
    const MIN: Self = '\0';
    const MAX: Self = Self::MAX;

    fn increment(self) -> Self {
        match self {
            '\u{D7FF}' => '\u{E000}',
            c => Self::from_u32(u32::from(c) + 1).unwrap_or(Self::MAX),
        }
    }

    fn decrement(self) -> Self {
        match self {
            '\u{E000}' => '\u{D7FF}',
            c => Self::from_u32(u32::from(c) - 1).unwrap_or('\0'),
        }
    }
}

impl Bound for u8 {
    const MIN: Self = 0;
    const MAX: Self = Self::MAX;

    fn increment(self) -> Self {
        self.saturating_add(1)
    }

    fn decrement(self) -> Self {
        self.saturating_sub(1)
    }
}

impl Bound for u16 {
    const MIN: Self = 0;
    const MAX: Self = Self::MAX;

    fn increment(self) -> Self {
        self.saturating_add(1)
    }

    fn decrement(self) -> Self {
        self.saturating_sub(1)
    }
}

/// A code point, surrogates included (ECMAScript patterns can name lone surrogates).
impl Bound for u32 {
    const MIN: Self = 0;
    const MAX: Self = 0x10_FFFF;

    fn increment(self) -> Self {
        if self == Self::MAX {
            Self::MAX
        } else {
            self + 1
        }
    }

    fn decrement(self) -> Self {
        self.saturating_sub(1)
    }
}

/// A set of values as canonical ranges: sorted, inclusive, neither overlapping nor adjacent.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Class<T> {
    ranges: Vec<(T, T)>,
}

pub type UnicodeClass = Class<char>;
pub type ByteClass = Class<u8>;
/// Code units of a UTF-16 (or, below 256, Latin-1) haystack.
pub type UnitClass = Class<u16>;
/// Code points, surrogates included.
pub type CodePointClass = Class<u32>;

impl<T: Bound> Class<T> {
    pub fn new(ranges: impl IntoIterator<Item = (T, T)>) -> Self {
        let mut class = Self {
            ranges: ranges
                .into_iter()
                .map(|(a, b)| if a <= b { (a, b) } else { (b, a) })
                .collect(),
        };
        class.canonicalize();
        class
    }

    pub const fn empty() -> Self {
        Self { ranges: Vec::new() }
    }

    pub fn ranges(&self) -> &[(T, T)] {
        &self.ranges
    }

    pub const fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Whether `value` is a member.
    pub fn contains(&self, value: T) -> bool {
        let i = self.ranges.partition_point(|&(_, end)| end < value);
        self.ranges.get(i).is_some_and(|&(start, _)| start <= value)
    }

    pub fn push(&mut self, start: T, end: T) {
        self.ranges.push((start.min(end), start.max(end)));
        self.canonicalize();
    }

    fn canonicalize(&mut self) {
        if self
            .ranges
            .windows(2)
            .all(|w| w[0].1 < w[1].0 && w[0].1.increment() < w[1].0)
        {
            return;
        }
        self.ranges.sort_unstable();
        let mut merged: Vec<(T, T)> = Vec::with_capacity(self.ranges.len());
        for &(start, end) in &self.ranges {
            if let Some(last) = merged.last_mut()
                && (start <= last.1 || start <= last.1.increment())
            {
                last.1 = last.1.max(end);
                continue;
            }
            merged.push((start, end));
        }
        self.ranges = merged;
    }

    pub fn union(&mut self, other: &Self) {
        if other.ranges.is_empty() || self.ranges == other.ranges {
            return;
        }
        self.ranges.extend_from_slice(&other.ranges);
        self.canonicalize();
    }

    pub fn intersect(&mut self, other: &Self) {
        let (mut a, mut b) = (0, 0);
        let mut out = Vec::new();
        while a < self.ranges.len() && b < other.ranges.len() {
            let (x, y) = (self.ranges[a], other.ranges[b]);
            let start = x.0.max(y.0);
            let end = x.1.min(y.1);
            if start <= end {
                out.push((start, end));
            }
            if x.1 < y.1 {
                a += 1;
            } else {
                b += 1;
            }
        }
        self.ranges = out;
    }

    pub fn difference(&mut self, other: &Self) {
        let mut other = other.clone();
        other.negate();
        self.intersect(&other);
    }

    pub fn symmetric_difference(&mut self, other: &Self) {
        let mut both = self.clone();
        both.intersect(other);
        self.union(other);
        self.difference(&both);
    }

    pub fn negate(&mut self) {
        let mut out = Vec::with_capacity(self.ranges.len() + 1);
        let mut next = Some(T::MIN);
        for &(start, end) in &self.ranges {
            if let Some(from) = next
                && from < start
            {
                out.push((from, start.decrement()));
            }
            next = (end < T::MAX).then(|| end.increment());
        }
        if let Some(from) = next {
            out.push((from, T::MAX));
        }
        self.ranges = out;
    }
}

impl UnicodeClass {
    /// Adds every character a member is equal to under simple case folding.
    pub fn case_fold(&mut self) {
        let mut added = Vec::new();
        for &(start, end) in &self.ranges {
            let first = CASE_FOLDING_SIMPLE.partition_point(|&(c, _)| c < start);
            for &(c, mapped) in CASE_FOLDING_SIMPLE[first..]
                .iter()
                .take_while(|(c, _)| *c <= end)
            {
                debug_assert!(c >= start);
                added.extend(mapped.iter().map(|&m| (m, m)));
            }
        }
        if !added.is_empty() {
            self.ranges.extend(added);
            self.canonicalize();
        }
    }

    /// Whether every member is ASCII.
    pub fn is_ascii(&self) -> bool {
        self.ranges.last().is_none_or(|&(_, end)| end <= '\x7F')
    }

    /// The single character this class is, if it is one.
    pub fn single(&self) -> Option<char> {
        match self.ranges.as_slice() {
            [(a, b)] if a == b => Some(*a),
            _ => None,
        }
    }
}

impl ByteClass {
    /// Adds the other case of every ASCII letter.
    pub fn case_fold(&mut self) {
        let mut added = Vec::new();
        for &(start, end) in &self.ranges {
            for (lo, hi, shift) in [(b'a', b'z', -32_i16), (b'A', b'Z', 32)] {
                let (s, e) = (start.max(lo), end.min(hi));
                if s <= e {
                    let moved = |b: u8| u8::try_from(i16::from(b) + shift).unwrap_or(b);
                    added.push((moved(s), moved(e)));
                }
            }
        }
        if !added.is_empty() {
            self.ranges.extend(added);
            self.canonicalize();
        }
    }

    /// Whether every member is ASCII.
    pub fn is_ascii(&self) -> bool {
        self.ranges.last().is_none_or(|&(_, end)| end <= 0x7F)
    }

    /// The single byte this class is, if it is one.
    pub fn single(&self) -> Option<u8> {
        match self.ranges.as_slice() {
            [(a, b)] if a == b => Some(*a),
            _ => None,
        }
    }

    /// The same set as characters (every member must be ASCII).
    pub fn to_unicode(&self) -> UnicodeClass {
        UnicodeClass::new(
            self.ranges
                .iter()
                .map(|&(a, b)| (char::from(a), char::from(b))),
        )
    }
}

/// Whether `c` is a Unicode word character (`\w`).
pub fn is_word_character(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || c == '_';
    }
    let table = crate::unicode_tables::perl::PERL_WORD;
    let i = table.partition_point(|&(_, end)| end < c);
    table.get(i).is_some_and(|&(start, _)| start <= c)
}
