//! Thompson NFAs over code units (bytes, or 16-bit units for UTF-16 haystacks), compiled from
//! [`Hir`].
//!
//! Repetitions and alternations compile to the same shape regex 1.x compiles them to, with
//! alternatives in priority order, so a leftmost-first simulation explores paths in the order
//! regex does and reports the same match and the same captures. Classes compile to the UTF-8
//! (or single byte) sequences they match.
//!
//! A reverse NFA (no captures, concatenations and byte sequences reversed) finds where a match
//! starts once a forward search has found where it ends.

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use crate::dfa::FxHasher;

use crate::class::{ByteClass, UnicodeClass, UnitClass};
use crate::hir::{Class, Hir, Look};
use crate::look::LookSet;

pub type StateId = u32;

/// One code unit range (bytes: at most 255) and where it leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Transition {
    pub start: u16,
    pub end: u16,
    pub next: StateId,
}

impl Transition {
    pub const fn matches(self, byte: u16) -> bool {
        self.start <= byte && byte <= self.end
    }
}

/// The transition of a state's (sorted, disjoint) ranges that `byte` (a code unit) takes, if any.
pub fn step(transitions: &[Transition], byte: u16) -> Option<&Transition> {
    if transitions.len() <= 64 {
        return transitions.iter().find(|t| t.matches(byte));
    }
    let i = transitions.partition_point(|t| t.end < byte);
    transitions.get(i).filter(|t| t.start <= byte)
}

#[derive(Clone, Debug)]
pub enum State {
    /// Consumes one byte in one of the (disjoint, sorted) ranges.
    Bytes(Box<[Transition]>),
    Look {
        look: Look,
        next: StateId,
    },
    /// Epsilon transitions, highest priority first.
    Union(Box<[StateId]>),
    Capture {
        slot: u32,
        next: StateId,
    },
    /// Unsets capture slots `first..=last` (ECMAScript quantifier iterations).
    Clear {
        first: u32,
        last: u32,
        next: StateId,
    },
    Match,
    Fail,
}

#[allow(clippy::struct_excessive_bools)] // Independent facts about the compiled pattern.
pub struct Nfa {
    pub states: Vec<State>,
    pub start: StateId,
    /// Capture slots: two per group, group 0 included (0 when compiled without captures).
    pub slots: usize,
    pub looks: LookSet,
    /// Whether some assertion looks at Unicode word characters.
    pub unicode_word: bool,
    /// Whether the pattern can match the empty string.
    pub can_be_empty: bool,
    /// The byte equivalence classes: bytes in one class are never told apart (byte NFAs).
    pub byte_classes: ByteClasses,
    /// Whether the NFA reads 16-bit code units; then `unit_classes` partitions them.
    pub wide: bool,
    pub unit_classes: UnitClasses,
    /// Whether some state clears capture slots (one-pass DFAs do not handle that).
    pub clears: bool,
    /// The bytes the states and classes take, about.
    pub memory: usize,
}

/// A partition of the 65 536 code unit values into classes no transition or assertion
/// distinguishes, as rows of 256 low bytes picked by the high byte (most high bytes share a
/// row).
#[derive(Clone, Debug, Default)]
pub struct UnitClasses {
    /// The row of each high byte.
    pub high: Box<[u16]>,
    /// `rows[row * 256 + low]` is the class.
    pub rows: Box<[u16]>,
    pub len: usize,
}

impl UnitClasses {
    /// The bytes the rows take.
    pub fn memory(&self) -> usize {
        size_of_val(&*self.high) + size_of_val(&*self.rows)
    }

    /// The class of `unit`.
    #[inline]
    pub fn get(&self, unit: u16) -> usize {
        let row = usize::from(self.high[usize::from(unit >> 8)]);
        usize::from(self.rows[row * 256 + usize::from(unit & 0xFF)])
    }

    fn new(states: &[State], looks: LookSet) -> Self {
        // Units where a new class starts.
        let mut starts: Vec<u32> = vec![0];
        for state in states {
            if let State::Bytes(transitions) = state {
                for t in transitions {
                    starts.push(u32::from(t.start));
                    starts.push(u32::from(t.end) + 1);
                }
            }
        }
        if !looks.is_empty() {
            for (start, end) in crate::look::UNIT_SIDES {
                starts.push(start);
                starts.push(end + 1);
            }
        }
        starts.retain(|&u| u <= 0xFFFF);
        starts.sort_unstable();
        starts.dedup();
        let mut rows: Vec<u16> = Vec::new();
        let mut high = vec![0_u16; 256];
        // Rows whose 256 units are all in one class, by that class: shared, since every high
        // byte past the units a pattern names is one of these.
        let mut constant: Vec<(u16, u16)> = Vec::new();
        let mut class = 0_u16;
        let mut next_start = 1;
        for (h, slot) in (0..256_u32).zip(high.iter_mut()) {
            let base = h * 256;
            if starts.get(next_start) == Some(&base) {
                class += 1;
                next_start += 1;
            }
            let inside = starts.get(next_start).is_some_and(|&u| u < base + 256);
            if !inside {
                let found = constant.iter().find(|&&(c, _)| c == class).map(|&(_, r)| r);
                *slot = found.unwrap_or_else(|| {
                    let index = u16::try_from(rows.len() / 256).unwrap_or(u16::MAX);
                    rows.extend(std::iter::repeat_n(class, 256));
                    constant.push((class, index));
                    index
                });
                continue;
            }
            *slot = u16::try_from(rows.len() / 256).unwrap_or(u16::MAX);
            for l in 0..256_u32 {
                if l > 0 && starts.get(next_start) == Some(&(base + l)) {
                    class += 1;
                    next_start += 1;
                }
                rows.push(class);
            }
        }
        Self {
            high: high.into_boxed_slice(),
            rows: rows.into_boxed_slice(),
            len: usize::from(class) + 1,
        }
    }
}

/// A partition of the 256 byte values into classes no transition or assertion distinguishes.
#[derive(Clone, Debug)]
pub struct ByteClasses {
    pub map: [u8; 256],
    pub len: usize,
}

impl ByteClasses {
    fn new(states: &[State], looks: LookSet, unicode_word: bool) -> Self {
        // `boundary[b]` means a new class starts at `b + 1`.
        let mut boundary = [false; 256];
        let mut split = |start: u8, end: u8| {
            if let Some(before) = start.checked_sub(1) {
                boundary[usize::from(before)] = true;
            }
            boundary[usize::from(end)] = true;
        };
        for state in states {
            if let State::Bytes(transitions) = state {
                for t in transitions {
                    split(byte16(t.start), byte16(t.end));
                }
            }
        }
        if !looks.is_empty() {
            split(b'\n', b'\n');
            split(b'\r', b'\r');
            for (start, end) in [(b'0', b'9'), (b'A', b'Z'), (b'_', b'_'), (b'a', b'z')] {
                split(start, end);
            }
        }
        if unicode_word {
            split(0x80, 0xFF);
        }
        let mut map = [0_u8; 256];
        let mut class = 0_u8;
        for b in 0..256 {
            map[b] = class;
            if boundary[b] && b < 255 {
                class += 1;
            }
        }
        Self {
            map,
            len: usize::from(class) + 1,
        }
    }
}

/// Why compiling stopped.
pub struct TooBig;

/// What a compiled fragment starts at and ends at (its end still to be patched).
#[derive(Clone, Copy)]
struct Fragment {
    start: StateId,
    end: StateId,
}

/// States while compiling: `Empty` and the two unions are patched later and then resolved away.
#[derive(Clone, Debug)]
enum Building {
    Empty {
        next: Option<StateId>,
    },
    Bytes(Vec<Transition>),
    Look {
        look: Look,
        next: StateId,
    },
    Union(Vec<StateId>),
    /// A union whose alternatives were added lowest priority first.
    UnionReverse(Vec<StateId>),
    Capture {
        slot: u32,
        next: StateId,
    },
    Clear {
        first: u32,
        last: u32,
        next: StateId,
    },
    Match,
    Fail,
}

/// Approximate heap cost of a state and of each transition, for the size limit.
const STATE_COST: usize = 24;
const TRANSITION_COST: usize = 8;

struct Compiler {
    states: Vec<Building>,
    reverse: bool,
    captures: bool,
    memory: usize,
    limit: usize,
}

/// Compiles `hir`. `reverse` builds the NFA that matches reversed strings, without captures.
/// `wide`: the NFA reads 16-bit code units (else bytes).
pub fn compile(hir: &Hir, reverse: bool, limit: usize, wide: bool) -> Result<Nfa, TooBig> {
    let mut c = Compiler {
        states: Vec::new(),
        reverse,
        captures: !reverse,
        memory: 0,
        limit,
    };
    let body = if c.captures {
        c.capture(0, hir)?
    } else {
        c.compile(hir)?
    };
    let matched = c.add(Building::Match)?;
    c.patch(body.end, matched);
    let slots = if c.captures {
        2 * (max_capture_index(hir) as usize + 1)
    } else {
        0
    };
    let mut looks = LookSet::default();
    let mut unicode_word = false;
    hir.visit_looks(&mut |look| {
        looks.insert(look);
        unicode_word |= look.is_unicode_word();
    });
    let (states, start) = c.finish(body.start);
    let (byte_classes, unit_classes) = if wide {
        (
            ByteClasses {
                map: [0; 256],
                len: 1,
            },
            UnitClasses::new(&states, looks),
        )
    } else {
        (
            ByteClasses::new(&states, looks, unicode_word),
            UnitClasses::default(),
        )
    };
    let can_be_empty = reaches_match_without_input(&states, start);
    let clears = states.iter().any(|s| matches!(s, State::Clear { .. }));
    let memory = unit_classes.memory()
        + states.capacity() * size_of::<State>()
        + states
            .iter()
            .map(|state| match state {
                State::Bytes(transitions) => size_of_val(&**transitions),
                State::Union(alternates) => size_of_val(&**alternates),
                _ => 0,
            })
            .sum::<usize>();
    Ok(Nfa {
        states,
        start,
        slots,
        looks,
        unicode_word,
        can_be_empty,
        byte_classes,
        wide,
        unit_classes,
        clears,
        memory,
    })
}

/// Whether the match state is reachable from `start` through epsilon transitions alone (any
/// assertion taken to hold).
fn reaches_match_without_input(states: &[State], start: StateId) -> bool {
    let mut seen = vec![false; states.len()];
    let mut stack = vec![start];
    while let Some(id) = stack.pop() {
        if std::mem::replace(&mut seen[id as usize], true) {
            continue;
        }
        match &states[id as usize] {
            State::Match => return true,
            State::Look { next, .. } | State::Capture { next, .. } | State::Clear { next, .. } => {
                stack.push(*next);
            }
            State::Union(alternates) => stack.extend(alternates.iter()),
            State::Bytes(_) | State::Fail => {}
        }
    }
    false
}

impl Nfa {
    /// The bytes a match can start with (assertions taken to hold), unless it can be empty
    /// (or the NFA reads 16-bit units).
    pub fn first_bytes(&self) -> Option<[bool; 256]> {
        if self.can_be_empty || self.wide {
            return None;
        }
        let mut set = [false; 256];
        let mut seen = vec![false; self.states.len()];
        let mut stack = vec![self.start];
        while let Some(id) = stack.pop() {
            if std::mem::replace(&mut seen[id as usize], true) {
                continue;
            }
            match &self.states[id as usize] {
                State::Bytes(transitions) => {
                    for t in transitions {
                        for b in t.start..=t.end {
                            set[usize::from(b)] = true;
                        }
                    }
                }
                State::Look { next, .. }
                | State::Capture { next, .. }
                | State::Clear { next, .. } => stack.push(*next),
                State::Union(alternates) => stack.extend(alternates.iter()),
                State::Match | State::Fail => {}
            }
        }
        Some(set)
    }
}

fn max_capture_index(hir: &Hir) -> u32 {
    match hir {
        Hir::Capture { index, sub, .. } => (*index).max(max_capture_index(sub)),
        Hir::Repetition { sub, .. } => max_capture_index(sub),
        Hir::Concat(subs) | Hir::Alternation(subs) => {
            subs.iter().map(max_capture_index).max().unwrap_or(0)
        }
        Hir::Empty | Hir::Literal(_) | Hir::Class(_) | Hir::Look(_) | Hir::Clear { .. } => 0,
    }
}

impl Compiler {
    fn add(&mut self, state: Building) -> Result<StateId, TooBig> {
        self.memory += STATE_COST
            + match &state {
                Building::Bytes(t) => t.len() * TRANSITION_COST,
                _ => 0,
            };
        if self.memory > self.limit {
            return Err(TooBig);
        }
        self.states.push(state);
        StateId::try_from(self.states.len() - 1).map_err(|_| TooBig)
    }

    const fn charge(&mut self, bytes: usize) -> Result<(), TooBig> {
        self.memory += bytes;
        if self.memory > self.limit {
            return Err(TooBig);
        }
        Ok(())
    }

    fn empty(&mut self) -> Result<StateId, TooBig> {
        self.add(Building::Empty { next: None })
    }

    fn union(&mut self, greedy: bool) -> Result<StateId, TooBig> {
        self.add(if greedy {
            Building::Union(Vec::new())
        } else {
            Building::UnionReverse(Vec::new())
        })
    }

    /// Points `from`'s open end at `to`.
    fn patch(&mut self, from: StateId, to: StateId) {
        match &mut self.states[from as usize] {
            Building::Empty { next } => *next = Some(to),
            Building::Union(alts) | Building::UnionReverse(alts) => alts.push(to),
            Building::Look { next, .. }
            | Building::Capture { next, .. }
            | Building::Clear { next, .. } => *next = to,
            Building::Bytes(transitions) => {
                for t in transitions {
                    t.next = to;
                }
            }
            Building::Match | Building::Fail => {}
        }
    }

    fn compile(&mut self, hir: &Hir) -> Result<Fragment, TooBig> {
        match hir {
            Hir::Empty => self.single_empty(),
            Hir::Literal(bytes) => self.literal(bytes),
            Hir::Class(Class::Bytes(class)) => self.byte_class(class),
            Hir::Class(Class::Unicode(class)) => self.unicode_class(class),
            Hir::Class(Class::Units(class)) => self.unit_class(class),
            Hir::Clear { first, last } => {
                if !self.captures {
                    return self.single_empty();
                }
                let id = self.add(Building::Clear {
                    first: first * 2,
                    last: last * 2 + 1,
                    next: 0,
                })?;
                Ok(Fragment { start: id, end: id })
            }
            Hir::Look(look) => {
                let id = self.add(Building::Look {
                    look: *look,
                    next: 0,
                })?;
                Ok(Fragment { start: id, end: id })
            }
            Hir::Repetition {
                min,
                max,
                greedy,
                sub,
            } => self.repetition(sub, *min, *max, *greedy),
            Hir::Capture { index, sub, .. } => {
                if self.captures {
                    self.capture(*index, sub)
                } else {
                    self.compile(sub)
                }
            }
            Hir::Concat(subs) => {
                let mut fragments = Vec::with_capacity(subs.len());
                if self.reverse {
                    for sub in subs.iter().rev() {
                        fragments.push(self.compile(sub)?);
                    }
                } else {
                    for sub in subs {
                        fragments.push(self.compile(sub)?);
                    }
                }
                Ok(self.chain(&fragments))
            }
            Hir::Alternation(subs) => {
                let mut fragments = Vec::with_capacity(subs.len());
                for sub in subs {
                    fragments.push(self.compile(sub)?);
                }
                self.alternation(&fragments)
            }
        }
    }

    fn single_empty(&mut self) -> Result<Fragment, TooBig> {
        let id = self.empty()?;
        Ok(Fragment { start: id, end: id })
    }

    fn chain(&mut self, fragments: &[Fragment]) -> Fragment {
        let Some((first, rest)) = fragments.split_first() else {
            unreachable!("a concatenation has parts");
        };
        let mut end = first.end;
        for f in rest {
            self.patch(end, f.start);
            end = f.end;
        }
        Fragment {
            start: first.start,
            end,
        }
    }

    fn alternation(&mut self, fragments: &[Fragment]) -> Result<Fragment, TooBig> {
        match fragments {
            [] => {
                let id = self.add(Building::Fail)?;
                Ok(Fragment { start: id, end: id })
            }
            [one] => Ok(*one),
            _ => {
                let union = self.union(true)?;
                let end = self.empty()?;
                self.charge(fragments.len() * 4)?;
                for f in fragments {
                    self.patch(union, f.start);
                    self.patch(f.end, end);
                }
                Ok(Fragment { start: union, end })
            }
        }
    }

    fn capture(&mut self, index: u32, sub: &Hir) -> Result<Fragment, TooBig> {
        let start = self.add(Building::Capture {
            slot: index * 2,
            next: 0,
        })?;
        let inner = self.compile(sub)?;
        let end = self.add(Building::Capture {
            slot: index * 2 + 1,
            next: 0,
        })?;
        self.patch(start, inner.start);
        self.patch(inner.end, end);
        Ok(Fragment { start, end })
    }

    fn repetition(
        &mut self,
        sub: &Hir,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    ) -> Result<Fragment, TooBig> {
        match (min, max) {
            (0, Some(1)) => {
                let union = self.union(greedy)?;
                let inner = self.compile(sub)?;
                let empty = self.empty()?;
                self.patch(union, inner.start);
                self.patch(union, empty);
                self.patch(inner.end, empty);
                Ok(Fragment {
                    start: union,
                    end: empty,
                })
            }
            (0, None) if sub.minimum_len().is_some_and(|len| len > 0) => {
                let union = self.union(greedy)?;
                let inner = self.compile(sub)?;
                self.patch(union, inner.start);
                self.patch(inner.end, union);
                Ok(Fragment {
                    start: union,
                    end: union,
                })
            }
            // `x*` where `x` can match empty compiles as `(x+)?`, which keeps the preference
            // order right.
            (0, None) => {
                let inner = self.compile(sub)?;
                let plus = self.union(greedy)?;
                self.patch(inner.end, plus);
                self.patch(plus, inner.start);
                let question = self.union(greedy)?;
                let empty = self.empty()?;
                self.patch(question, inner.start);
                self.patch(question, empty);
                self.patch(plus, empty);
                Ok(Fragment {
                    start: question,
                    end: empty,
                })
            }
            (1, None) => {
                let inner = self.compile(sub)?;
                let union = self.union(greedy)?;
                self.patch(inner.end, union);
                self.patch(union, inner.start);
                Ok(Fragment {
                    start: inner.start,
                    end: union,
                })
            }
            (n, None) => {
                let prefix = self.exactly(sub, n - 1)?;
                let last = self.compile(sub)?;
                let union = self.union(greedy)?;
                self.patch(prefix.end, last.start);
                self.patch(last.end, union);
                self.patch(union, last.start);
                Ok(Fragment {
                    start: prefix.start,
                    end: union,
                })
            }
            (min, Some(max)) if min == max => self.exactly(sub, min),
            (min, Some(max)) => {
                let prefix = self.exactly(sub, min)?;
                let empty = self.empty()?;
                let mut prev_end = prefix.end;
                for _ in min..max {
                    let union = self.union(greedy)?;
                    let inner = self.compile(sub)?;
                    self.patch(prev_end, union);
                    self.patch(union, inner.start);
                    self.patch(union, empty);
                    prev_end = inner.end;
                }
                self.patch(prev_end, empty);
                Ok(Fragment {
                    start: prefix.start,
                    end: empty,
                })
            }
        }
    }

    fn exactly(&mut self, sub: &Hir, n: u32) -> Result<Fragment, TooBig> {
        if n == 0 {
            return self.single_empty();
        }
        let mut fragments = Vec::new();
        for _ in 0..n {
            fragments.push(self.compile(sub)?);
        }
        Ok(self.chain(&fragments))
    }

    fn literal(&mut self, bytes: &[u8]) -> Result<Fragment, TooBig> {
        let ordered: Vec<u8> = if self.reverse {
            bytes.iter().rev().copied().collect()
        } else {
            bytes.to_vec()
        };
        let mut fragments = Vec::with_capacity(ordered.len());
        for b in ordered {
            fragments.push(self.bytes(vec![(b, b)])?);
        }
        Ok(self.chain(&fragments))
    }

    /// One state consuming a byte in any of `ranges`.
    fn bytes(&mut self, ranges: Vec<(u8, u8)>) -> Result<Fragment, TooBig> {
        let transitions = ranges
            .into_iter()
            .map(|(start, end)| Transition {
                start: u16::from(start),
                end: u16::from(end),
                next: 0,
            })
            .collect();
        let id = self.add(Building::Bytes(transitions))?;
        Ok(Fragment { start: id, end: id })
    }

    fn byte_class(&mut self, class: &ByteClass) -> Result<Fragment, TooBig> {
        if class.is_empty() {
            let id = self.add(Building::Fail)?;
            return Ok(Fragment { start: id, end: id });
        }
        self.bytes(class.ranges().to_vec())
    }

    /// One state consuming a code unit in `class`.
    fn unit_class(&mut self, class: &UnitClass) -> Result<Fragment, TooBig> {
        if class.is_empty() {
            let id = self.add(Building::Fail)?;
            return Ok(Fragment { start: id, end: id });
        }
        let transitions = class
            .ranges()
            .iter()
            .map(|&(start, end)| Transition {
                start,
                end,
                next: 0,
            })
            .collect();
        let id = self.add(Building::Bytes(transitions))?;
        Ok(Fragment { start: id, end: id })
    }

    fn unicode_class(&mut self, class: &UnicodeClass) -> Result<Fragment, TooBig> {
        if class.is_empty() {
            let id = self.add(Building::Fail)?;
            return Ok(Fragment { start: id, end: id });
        }
        if class.is_ascii() {
            let ranges = class
                .ranges()
                .iter()
                .map(|&(a, b)| (ascii(a), ascii(b)))
                .collect();
            return self.bytes(ranges);
        }
        let mut sequences = Vec::new();
        for &(start, end) in class.ranges() {
            utf8_sequences(u32::from(start), u32::from(end), &mut sequences);
        }
        if self.reverse {
            for seq in &mut sequences {
                seq.ranges[..usize::from(seq.len)].reverse();
            }
        }
        // A trie of the sequences with equal subtries merged: shared prefixes and shared
        // suffixes (continuation bytes, mostly) compile once.
        let end = self.empty()?;
        sequences.sort_unstable_by_key(Sequence::key);
        sequences.dedup();
        let root = self.trie(&sequences, 0, end, &mut Built::default())?;
        Ok(Fragment { start: root, end })
    }

    /// States matching any of `sequences` from position `depth` on (all longer than `depth`,
    /// sorted by their ranges from `depth` on), each ending at `end`.
    fn trie(
        &mut self,
        sequences: &[Sequence],
        depth: usize,
        end: StateId,
        built: &mut Built,
    ) -> Result<StateId, TooBig> {
        // The sequences sharing a range at `depth` are adjacent; those ending there come first
        // (an ended sequence sorts before its extensions).
        let mut transitions = Vec::new();
        for group in sequences.chunk_by(|a, b| a.ranges[depth] == b.ranges[depth]) {
            let (start, stop) = group[0].ranges[depth];
            let ended = group.partition_point(|t| usize::from(t.len) == depth + 1);
            let next = if ended == group.len() {
                end
            } else if ended == 0 {
                self.trie(group, depth + 1, end, built)?
            } else {
                // One sequence ends where another goes on.
                let rest = self.trie(&group[ended..], depth + 1, end, built)?;
                self.add(Building::Union(vec![end, rest]))?
            };
            transitions.push(Transition {
                start: u16::from(start),
                end: u16::from(stop),
                next,
            });
        }
        transitions.sort_by_key(|t| t.start);
        if transitions.windows(2).all(|w| w[0].end < w[1].start) {
            if let Some(&id) = built.get(&transitions) {
                return Ok(id);
            }
            let id = self.add(Building::Bytes(transitions.clone()))?;
            built.insert(transitions, id);
            return Ok(id);
        }
        // Overlapping ranges cannot share one state: branch to one state per range.
        let mut alternatives = Vec::with_capacity(transitions.len());
        for t in transitions {
            alternatives.push(self.add(Building::Bytes(vec![t]))?);
        }
        self.charge(alternatives.len() * 4)?;
        self.add(Building::Union(alternatives))
    }

    /// Resolves empty states and reversed unions into the final states.
    fn finish(self, start: StateId) -> (Vec<State>, StateId) {
        let resolve = |mut id: StateId| -> StateId {
            // Follow chains of empty states (each has exactly one successor).
            let mut steps = 0;
            while let Building::Empty { next } = &self.states[id as usize] {
                match next {
                    Some(next) if steps < self.states.len() => {
                        id = *next;
                        steps += 1;
                    }
                    _ => break,
                }
            }
            id
        };
        let states = self
            .states
            .iter()
            .map(|state| match state {
                // Unreachable once every reference is resolved; kept to preserve ids.
                Building::Empty { next } => {
                    next.map_or(State::Fail, |next| State::Union(Box::new([resolve(next)])))
                }
                Building::Bytes(t) => State::Bytes(
                    t.iter()
                        .map(|t| Transition {
                            next: resolve(t.next),
                            ..*t
                        })
                        .collect(),
                ),
                Building::Look { look, next } => State::Look {
                    look: *look,
                    next: resolve(*next),
                },
                Building::Union(alts) => State::Union(alts.iter().map(|&a| resolve(a)).collect()),
                Building::UnionReverse(alts) => {
                    State::Union(alts.iter().rev().map(|&a| resolve(a)).collect())
                }
                Building::Capture { slot, next } => State::Capture {
                    slot: *slot,
                    next: resolve(*next),
                },
                Building::Clear { first, last, next } => State::Clear {
                    first: *first,
                    last: *last,
                    next: resolve(*next),
                },
                Building::Match => State::Match,
                Building::Fail => State::Fail,
            })
            .collect();
        compact(states, resolve(start))
    }
}

/// Keeps only the states reachable from `start` (dropping the empty states compiling leaves
/// behind), numbered in the order they are reached.
fn compact(states: Vec<State>, start: StateId) -> (Vec<State>, StateId) {
    let unseen = StateId::MAX;
    let mut renumbered = vec![unseen; states.len()];
    let mut order = Vec::new();
    let mut stack = vec![start];
    while let Some(id) = stack.pop() {
        if renumbered[id as usize] != unseen {
            continue;
        }
        renumbered[id as usize] = StateId::try_from(order.len()).unwrap_or(unseen);
        order.push(id);
        match &states[id as usize] {
            State::Bytes(transitions) => stack.extend(transitions.iter().map(|t| t.next)),
            State::Look { next, .. } | State::Capture { next, .. } | State::Clear { next, .. } => {
                stack.push(*next);
            }
            State::Union(alternates) => stack.extend(alternates.iter().copied()),
            State::Match | State::Fail => {}
        }
    }
    let map = |id: StateId| renumbered[id as usize];
    let mut slots: Vec<Option<State>> = states.into_iter().map(Some).collect();
    let compacted = order
        .iter()
        .map(|&id| match slots[id as usize].take() {
            Some(State::Bytes(transitions)) => State::Bytes(
                transitions
                    .iter()
                    .map(|t| Transition {
                        next: map(t.next),
                        ..*t
                    })
                    .collect(),
            ),
            Some(State::Look { look, next }) => State::Look {
                look,
                next: map(next),
            },
            Some(State::Capture { slot, next }) => State::Capture {
                slot,
                next: map(next),
            },
            Some(State::Clear { first, last, next }) => State::Clear {
                first,
                last,
                next: map(next),
            },
            Some(State::Union(alternates)) => {
                State::Union(alternates.iter().map(|&a| map(a)).collect())
            }
            Some(State::Match) => State::Match,
            Some(State::Fail) | None => State::Fail,
        })
        .collect();
    (compacted, map(start))
}

fn ascii(c: char) -> u8 {
    u8::try_from(c).unwrap_or(0x7F)
}

/// The byte ranges of one UTF-8 encoding length's sequences, in order (`len` of them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sequence {
    ranges: [(u8, u8); 4],
    len: u8,
}

impl Sequence {
    /// The order the trie builder groups by: ranges position by position, a sequence before
    /// its extensions.
    fn key(&self) -> [(u8, u8, u8); 4] {
        let mut key = [(0, 0, 0); 4];
        for (i, slot) in key.iter_mut().enumerate() {
            if let Some(&(a, b)) = self.ranges[..usize::from(self.len)].get(i) {
                *slot = (1, a, b);
            }
        }
        key
    }

    fn new(ranges: impl IntoIterator<Item = (u8, u8)>) -> Self {
        let mut seq = Self {
            ranges: [(0, 0); 4],
            len: 0,
        };
        for (slot, range) in seq.ranges.iter_mut().zip(ranges) {
            *slot = range;
            seq.len += 1;
        }
        seq
    }
}

/// Byte states already built for a UTF-8 trie, by their transitions.
type Built = HashMap<Vec<Transition>, StateId, BuildHasherDefault<FxHasher>>;

/// Appends the UTF-8 byte-range sequences matching exactly the scalar values `start..=end`.
fn utf8_sequences(start: u32, end: u32, out: &mut Vec<Sequence>) {
    let mut stack = vec![(start, end)];
    'next: while let Some((s, e)) = stack.pop() {
        if s > e {
            continue;
        }
        // Surrogates are not scalar values.
        if s <= 0xDFFF && e >= 0xD800 {
            if e > 0xDFFF {
                stack.push((0xE000, e));
            }
            if s < 0xD800 {
                stack.push((s, 0xD7FF));
            }
            continue;
        }
        // Split where the encoded length changes.
        for max in [0x7F, 0x7FF, 0xFFFF] {
            if s <= max && max < e {
                stack.push((max + 1, e));
                stack.push((s, max));
                continue 'next;
            }
        }
        if e <= 0x7F {
            out.push(Sequence::new([(byte(s), byte(e))]));
            continue;
        }
        // Split until every continuation byte position spans either one value or all of them.
        for i in 1..4 {
            let m: u32 = (1 << (6 * i)) - 1;
            if s & !m != e & !m {
                if s & m != 0 {
                    stack.push(((s | m) + 1, e));
                    stack.push((s, s | m));
                    continue 'next;
                }
                if e & m != m {
                    stack.push((e & !m, e));
                    stack.push((s, (e & !m) - 1));
                    continue 'next;
                }
            }
        }
        let (mut a, mut b) = ([0_u8; 4], [0_u8; 4]);
        let sa = char::from_u32(s).map_or(&[][..], |c| c.encode_utf8(&mut a).as_bytes());
        let sb = char::from_u32(e).map_or(&[][..], |c| c.encode_utf8(&mut b).as_bytes());
        debug_assert_eq!(sa.len(), sb.len());
        out.push(Sequence::new(sa.iter().zip(sb).map(|(&x, &y)| (x, y))));
    }
}

fn byte(v: u32) -> u8 {
    u8::try_from(v).unwrap_or(u8::MAX)
}

/// A byte NFA's transition bound as a byte.
fn byte16(v: u16) -> u8 {
    u8::try_from(v).unwrap_or(u8::MAX)
}
