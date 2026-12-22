//! ECMAScript regular expressions (ECMA-262 §22.2) over UTF-16 or Latin-1 code units.
//!
//! [`Regex`] parses a pattern as a `RegExp` with the flags `i m s u v` does (Annex B syntax in
//! non-Unicode mode, `v`-mode set operations and `\q{}` strings, named groups including
//! duplicates in different alternatives) and matches with the specification's semantics:
//! backtracking priority, `Canonicalize` case folding, groups cleared at each quantifier
//! iteration and empty iterations rejected.
//!
//! Patterns without back references or lookaround run on this crate's automata (lazy DFA,
//! one-pass DFA, bounded backtracker, Pike VM), in time linear in the haystack: no pattern of
//! that kind can backtrack catastrophically. The rest run on a backtracking matcher that follows
//! the specification's continuation semantics step by step, with a step budget.
//!
//! Unicode data (property escapes, case mappings, identifier characters) comes from the caller
//! through [`UnicodeData`], so an engine can match the Unicode version the rest of it uses;
//! [`Builtin`] serves this crate's own tables.
//!
//! ```
//! use switchy_regex::ecma::{Builtin, Flags, Regex};
//!
//! let units: Vec<u16> = r"(\d+)-(\d+)".encode_utf16().collect();
//! let re = Regex::new(&units, Flags::default(), &Builtin).unwrap();
//! let text: Vec<u16> = "pages 10-12".encode_utf16().collect();
//! let caps = re.exec_utf16(&text, 0, false).unwrap().unwrap();
//! assert_eq!(caps, vec![Some((6, 11)), Some((6, 8)), Some((9, 11))]);
//! ```

mod backtrack;
mod builtin;
mod lower;
mod parse;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub use builtin::Builtin;

use crate::pikevm::NONE;
use crate::program::{DEFAULT_SIZE_LIMIT, Program};
use crate::unit::Unit;
use lower::Encoding;
use parse::{Node, Pattern};

/// The flags that change what a pattern means (`g`, `y` and `d` only change how a caller uses
/// matches).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // One field per flag letter.
pub struct Flags {
    /// `i`
    pub ignore_case: bool,
    /// `m`
    pub multiline: bool,
    /// `s`
    pub dot_all: bool,
    /// `u`
    pub unicode: bool,
    /// `v`
    pub unicode_sets: bool,
}

impl Flags {
    /// Whether the pattern matches code points (`u` or `v`).
    #[must_use]
    pub const fn unicode_mode(self) -> bool {
        self.unicode || self.unicode_sets
    }

    const fn parse(self) -> parse::Flags {
        parse::Flags {
            unicode: self.unicode,
            sets: self.unicode_sets,
            ignore_case: self.ignore_case,
        }
    }

    const fn matching(self) -> backtrack::MatchFlags {
        backtrack::MatchFlags {
            unicode: self.unicode_mode(),
            ignore_case: self.ignore_case,
            multiline: self.multiline,
            dot_all: self.dot_all,
        }
    }
}

/// A property of strings: its single code points (as ranges) and its longer sequences.
pub type StringProperty = (Vec<(u32, u32)>, Vec<Vec<u32>>);

impl parse::Modifiers {
    /// `flags` with these modifiers applied.
    const fn flags(self, flags: Flags) -> Flags {
        Flags {
            ignore_case: self.apply(Self::I, flags.ignore_case),
            multiline: self.apply(Self::M, flags.multiline),
            dot_all: self.apply(Self::S, flags.dot_all),
            ..flags
        }
    }
}

/// Unicode data a pattern needs, from the embedding engine.
pub trait UnicodeData: Send + Sync {
    /// Whether `c` may start a group name (`ID_Start`).
    fn is_id_start(&self, c: u32) -> bool;

    /// Whether `c` may continue a group name (`ID_Continue`).
    fn is_id_continue(&self, c: u32) -> bool;

    /// The code point ranges of a `\p{...}` property expression (`Name` or `Name=Value`, as
    /// written), or `None` if ECMAScript does not name such a property.
    fn property(&self, text: &str) -> Option<Vec<(u32, u32)>>;

    /// A property of strings (`v` mode `\p{...}`): its single code points and its longer
    /// sequences, or `None` if there is no such property.
    fn string_property(&self, name: &str) -> Option<StringProperty>;

    /// The specification's `Canonicalize(rer, ch)`: simple case folding when `unicode`, else
    /// the single-character uppercase mapping (unless it maps a non-ASCII character to ASCII).
    fn canonicalize(&self, c: u32, unicode: bool) -> u32;

    /// Every code point other than `k` whose canonical form is `k`.
    fn canonical_inverse(&self, k: u32, unicode: bool) -> &[u32];

    /// Every code point whose canonical form differs from it or that is the canonical form of
    /// another (sorted): the code points case-insensitive matching can widen.
    fn case_varying(&self, unicode: bool) -> &[u32];
}

/// Capture positions in code units: index 0 is the whole match.
pub type Captures = Vec<Option<(usize, usize)>>;

/// Why a match could not be decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchError {
    /// The backtracking matcher ran out of steps (only patterns with back references or
    /// lookaround use it).
    TooComplex,
}

/// A compiled ECMAScript regular expression.
pub struct Regex {
    pattern: Pattern,
    flags: Flags,
    data: &'static dyn UnicodeData,
    /// Whether the automata can run the pattern (no back references or lookaround).
    regular: bool,
    /// The automata, built on first use for the encoding searched (boxed: a page compiles
    /// hundreds of patterns and runs most of them on the specification matcher alone, so an
    /// unbuilt program costs one word, not its whole inline size).
    utf16: OnceLock<Option<Box<Program>>>,
    latin1: OnceLock<Option<Box<Program>>>,
    /// The code units a match can start with, for the backtracking matcher's scan.
    first: OnceLock<Option<Box<FirstUnits>>>,
    /// Steps the specification matcher has taken for this pattern, while the automata are not
    /// built (see [`TIER_UP_STEPS`]).
    spent: AtomicU64,
}

/// Steps of the specification matcher a pattern the automata can run may take in all before
/// it moves to them: building the automata costs about as much as this many steps, and pages
/// compile many patterns they run a few times on short strings. A pattern also moves on a
/// subject longer than [`TIER_UP_LEN`], or when one match exceeds its step budget.
const TIER_UP_STEPS: u64 = 200_000;
/// The longest subject (from the start index) the specification matcher takes first.
const TIER_UP_LEN: usize = 1024;

/// Steps the specification matcher may take on a subject of `len` units before the automata
/// take over: linear in the subject, so tiering keeps every search linear.
const fn tier_budget(len: usize) -> u64 {
    64 * (len as u64 + 1) + 4096
}

impl std::fmt::Debug for Regex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Regex")
            .field("groups", &self.pattern.groups)
            .field("flags", &self.flags)
            .field("regular", &self.regular)
            .finish_non_exhaustive()
    }
}

impl Regex {
    /// Compiles `pattern` (UTF-16 code units, as a `RegExp` source is).
    ///
    /// # Errors
    ///
    /// * The pattern is not valid ECMAScript pattern syntax for `flags` (the message says why).
    pub fn new(
        pattern: &[u16],
        flags: Flags,
        data: &'static dyn UnicodeData,
    ) -> Result<Self, String> {
        let pattern = parse::parse_pattern(pattern, flags.parse(), data)?;
        let regular = lower::is_regular(&pattern.node);

        Ok(Self {
            pattern,
            flags,
            data,
            regular,
            utf16: OnceLock::new(),
            latin1: OnceLock::new(),
            first: OnceLock::new(),
            spent: AtomicU64::new(0),
        })
    }

    /// Checks `pattern` against the grammar (early errors of a regular expression literal).
    ///
    /// # Errors
    ///
    /// * The pattern is not valid ECMAScript pattern syntax for `flags`.
    pub fn validate(pattern: &[u16], flags: Flags, data: &dyn UnicodeData) -> Result<(), String> {
        parse::check_pattern(pattern, flags.parse(), data)
    }

    /// How many capture groups the pattern has (group 0 not counted).
    #[must_use]
    pub const fn group_count(&self) -> usize {
        self.pattern.groups
    }

    /// Each group's name, group 1 first (`None` for unnamed groups).
    #[must_use]
    pub fn group_names(&self) -> &[Option<String>] {
        &self.pattern.names
    }

    /// The flags the pattern was compiled with.
    #[must_use]
    pub const fn flags(&self) -> Flags {
        self.flags
    }

    /// Whether matching runs on the linear-time automata (no back references or lookaround).
    #[must_use]
    pub const fn is_linear(&self) -> bool {
        self.regular
    }

    /// The match in UTF-16 `haystack` at or after `start` (exactly at `start` when `sticky`),
    /// with every group, as `RegExpBuiltinExec` finds it. In Unicode mode a `start` inside a
    /// surrogate pair starts at the pair, and the search moves by code points.
    ///
    /// # Errors
    ///
    /// * [`MatchError::TooComplex`]: the backtracking matcher ran out of steps.
    pub fn exec_utf16(
        &self,
        haystack: &[u16],
        start: usize,
        sticky: bool,
    ) -> Result<Option<Captures>, MatchError> {
        self.exec(haystack, start, sticky)
    }

    /// [`Regex::exec_utf16`] over a Latin-1 haystack (every code unit below 256, one byte each).
    ///
    /// # Errors
    ///
    /// * [`MatchError::TooComplex`]: the backtracking matcher ran out of steps.
    pub fn exec_latin1(
        &self,
        haystack: &[u8],
        start: usize,
        sticky: bool,
    ) -> Result<Option<Captures>, MatchError> {
        self.exec(haystack, start, sticky)
    }

    fn program<U: Unit>(&self) -> Option<&Program> {
        if !self.regular {
            return None;
        }
        let (cell, encoding) = if U::WIDE {
            (&self.utf16, Encoding::Utf16)
        } else {
            (&self.latin1, Encoding::Latin1)
        };
        cell.get_or_init(|| {
            let hir = lower::lower(&self.pattern, self.flags, self.data, encoding)?;
            Program::from_hir("", &hir, U::WIDE, false, DEFAULT_SIZE_LIMIT)
                .ok()
                .map(Box::new)
        })
        .as_deref()
    }

    fn exec<U: Unit>(
        &self,
        haystack: &[U],
        start: usize,
        sticky: bool,
    ) -> Result<Option<Captures>, MatchError> {
        let unicode = self.flags.unicode_mode();
        let unit = |i: usize| haystack.get(i).map_or(0, |u| u.get());
        let mut start = start;
        if start > haystack.len() {
            return Ok(None);
        }
        if U::WIDE && unicode && start > 0 && is_low(unit(start)) && is_high(unit(start - 1)) {
            start -= 1;
        }
        if self.regular && !self.built::<U>() {
            let spent = self.spent.load(Ordering::Relaxed);
            if spent < TIER_UP_STEPS && haystack.len() - start <= TIER_UP_LEN {
                let limit = tier_budget(haystack.len() - start);
                let mut budget = limit;
                let found = self.backtrack(haystack, start, sticky, &mut budget);
                self.spent
                    .store(spent + (limit - budget), Ordering::Relaxed);
                if let Ok(found) = found {
                    return Ok(found);
                }
            }
        }
        if let Some(program) = self.program::<U>() {
            let Some(slots) = program.captures_at(haystack, start, sticky) else {
                return Ok(None);
            };
            let mut caps: Captures = slots
                .chunks(2)
                .map(|pair| (pair[0] != NONE && pair[1] != NONE).then(|| (pair[0], pair[1])))
                .collect();
            caps.resize(self.pattern.groups + 1, None);
            return Ok(Some(caps));
        }
        let mut budget = u64::MAX;
        self.backtrack(haystack, start, sticky, &mut budget)
    }

    /// Whether the automata for `U` haystacks are built.
    fn built<U: Unit>(&self) -> bool {
        if U::WIDE {
            self.utf16.get().is_some()
        } else {
            self.latin1.get().is_some()
        }
    }

    /// The specification matcher, tried at each start as `RegExpBuiltinExec` does, within
    /// `budget` steps.
    fn backtrack<U: Unit>(
        &self,
        haystack: &[U],
        start: usize,
        sticky: bool,
        budget: &mut u64,
    ) -> Result<Option<Captures>, MatchError> {
        let unicode = self.flags.unicode_mode();
        let unit = |i: usize| haystack.get(i).map_or(0, |u| u.get());
        let flags = self.flags.matching();
        let mut at = start;
        loop {
            if !sticky
                && let Some(first) = self
                    .first
                    .get_or_init(|| FirstUnits::of(&self.pattern.node, self.flags).map(Box::new))
                    .as_deref()
            {
                at = match first.find(haystack, at, U::WIDE && unicode) {
                    Some(found) => found,
                    None => return Ok(None),
                };
            }
            if let Some(caps) =
                backtrack::match_at_budget(&self.pattern, self.data, haystack, at, flags, budget)?
            {
                return Ok(Some(caps));
            }
            if sticky || at >= haystack.len() {
                return Ok(None);
            }
            at += if U::WIDE
                && unicode
                && is_high(unit(at))
                && at + 1 < haystack.len()
                && is_low(unit(at + 1))
            {
                2
            } else {
                1
            };
        }
    }
}

const fn is_high(u: u16) -> bool {
    u >= 0xD800 && u <= 0xDBFF
}

const fn is_low(u: u16) -> bool {
    u >= 0xDC00 && u <= 0xDFFF
}

/// The code units a match can start with, when a match cannot be empty.
struct FirstUnits {
    /// Members below 256.
    low: [bool; 256],
    /// Members from 256 on.
    high: crate::class::UnitClass,
}

impl FirstUnits {
    fn of(node: &Node, flags: Flags) -> Option<Self> {
        let mut set = crate::class::CodePointClass::empty();
        if first_chars(node, flags, &mut set)? {
            // Can match empty: any position may start a match.
            return None;
        }
        let mut units = Vec::new();
        for &(a, b) in set.ranges() {
            if a <= 0xFFFF {
                units.push((unit16(a), unit16(b.min(0xFFFF))));
            }
            if b >= 0x1_0000 {
                // A supplementary character starts with its high surrogate.
                let lo = a.max(0x1_0000);
                units.push((
                    unit16(0xD800 + ((lo - 0x1_0000) >> 10)),
                    unit16(0xD800 + ((b - 0x1_0000) >> 10)),
                ));
            }
        }
        let class = crate::class::UnitClass::new(units);
        let mut low = [false; 256];
        for (u, slot) in (0..256_u16).zip(low.iter_mut()) {
            *slot = class.contains(u);
        }
        Some(Self { low, high: class })
    }

    /// The first position at or after `at` holding a member (in Unicode mode, never between the
    /// units of a surrogate pair).
    fn find<U: Unit>(&self, haystack: &[U], at: usize, pairs: bool) -> Option<usize> {
        let mut i = at;
        while i < haystack.len() {
            let u = haystack[i].get();
            let hit = if u < 256 {
                self.low[usize::from(u)]
            } else {
                self.high.contains(u)
            };
            if hit && !(pairs && i > 0 && is_low(u) && is_high(haystack[i - 1].get())) {
                return Some(i);
            }
            i += 1;
        }
        None
    }
}

fn unit16(c: u32) -> u16 {
    u16::try_from(c).unwrap_or(u16::MAX)
}

/// Adds the characters a match of `node` can start with to `set`; whether `node` can match
/// empty (then what follows can start a match too). `None`: unknowable (a back reference).
fn first_chars(node: &Node, flags: Flags, set: &mut crate::class::CodePointClass) -> Option<bool> {
    use crate::class::CodePointClass;
    // Case-insensitive characters could start with any of their case variants; working those
    // out costs the whole case table, for a scan that would stop at most letters anyway.
    let consumes = matches!(node, Node::Char(_) | Node::Class { .. });
    if consumes && flags.ignore_case {
        return None;
    }
    let class = |s: &parse::CharSet, negate: bool| {
        let ranges: Vec<(u32, u32)> = s.ranges.clone();
        if negate {
            // Conservative: a negated class may start with anything.
            CodePointClass::new([(0, 0x10_FFFF)])
        } else {
            CodePointClass::new(ranges)
        }
    };
    Some(match node {
        Node::Empty
        | Node::Start
        | Node::End
        | Node::InputStart
        | Node::InputEnd
        | Node::WordBoundary(_)
        | Node::Look(..) => true,
        Node::BackRef(_) => return None,
        Node::Char(c) => {
            set.union(&class(
                &parse::CharSet {
                    ranges: vec![(*c, *c)],
                },
                false,
            ));
            false
        }
        Node::Any => {
            set.union(&CodePointClass::new([(0, 0x10_FFFF)]));
            false
        }
        Node::Class {
            set: s,
            negate,
            strings,
        } => {
            set.union(&class(s, *negate));
            for string in strings {
                if let Some(&c) = string.first() {
                    set.union(&class(
                        &parse::CharSet {
                            ranges: vec![(c, c)],
                        },
                        false,
                    ));
                }
            }
            // A `v`-mode class may hold the empty string.
            strings.iter().any(Vec::is_empty)
        }
        Node::Seq(items) => {
            for item in items {
                if !first_chars(item, flags, set)? {
                    return Some(false);
                }
            }
            true
        }
        Node::Alt(items) => {
            let mut empty = false;
            for item in items {
                empty |= first_chars(item, flags, set)?;
            }
            empty
        }
        Node::Group(body, _) | Node::NonCapture(body) => first_chars(body, flags, set)?,
        Node::Modified(body, mods) => first_chars(body, mods.flags(flags), set)?,
        Node::Repeat(body, min, ..) => first_chars(body, flags, set)? || *min == 0,
    })
}

#[cfg(test)]
mod tests;
