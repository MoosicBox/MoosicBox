//! A lazy DFA: states of the NFA simulation built on demand and cached, so a search costs one
//! table lookup per byte once the states it visits exist.
//!
//! A DFA state is what the NFA simulation knows between two bytes: the NFA states its threads
//! were stepped into (in priority order, before their epsilon closure), what kind of byte came
//! before (for assertions), whether the simulation still starts new threads (an unanchored
//! search that has not matched yet), and whether a match ended just before. The closure is taken
//! when the next byte is known, so assertions about what follows are decided exactly.
//!
//! Assertions on Unicode word characters are decided as if both sides were ASCII; a search that
//! meets a non-ASCII byte where it would matter gives up, and the caller runs the NFA simulation.
//! A search that keeps overflowing the cache also gives up, so every search stays linear.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::hir::Look;
use crate::literal::Prefilter;
use crate::look::{self, is_word_byte};
use crate::nfa::{Nfa, State, StateId};

/// A search the DFA could not finish; the caller falls back to the NFA simulation.
#[derive(Debug)]
pub struct GaveUp;

/// What kind of byte is on the known side of a position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
enum Side {
    /// Past the end of the haystack.
    Edge,
    Lf,
    Cr,
    Word,
    Other,
    /// A byte of a non-ASCII character, told apart only next to Unicode word assertions.
    NonAscii,
}

impl Side {
    const COUNT: usize = 6;

    const fn of(byte: Option<u8>) -> Self {
        match byte {
            None => Self::Edge,
            Some(b'\n') => Self::Lf,
            Some(b'\r') => Self::Cr,
            Some(b) if is_word_byte(b) => Self::Word,
            Some(0x80..=0xFF) => Self::NonAscii,
            Some(_) => Self::Other,
        }
    }

    /// A byte of this kind, which every assertion treats like any other of the kind.
    const fn representative(self) -> Option<u8> {
        match self {
            Self::Edge => None,
            Self::Lf => Some(b'\n'),
            Self::Cr => Some(b'\r'),
            Self::Word => Some(b'a'),
            Self::Other => Some(b' '),
            Self::NonAscii => Some(0x80),
        }
    }
}

/// Which way a DFA reads and which matches it keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Forward, leftmost-first: lower-priority threads die at a match.
    Forward,
    /// Backward from a match's end, keeping every thread (finds the leftmost start).
    Reverse,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    side: Side,
    seeding: bool,
    matched: bool,
    seeds: Box<[StateId]>,
}

// A state id is its index times the stride, with tags in the top bits so the search loop can
// leave its fast path with one test.
/// A match ended just before the byte that led here.
const MATCH: u32 = 1 << 31;
/// No match can follow.
const DEAD: u32 = 1 << 30;
/// Nothing is in progress (a forward search may skip to the next prefix candidate).
const START: u32 = 1 << 29;
const TAGS: u32 = MATCH | DEAD | START;
/// Transitions not built yet, and transitions on bytes the DFA gives up on.
const UNKNOWN: u32 = u32::MAX;
const QUIT: u32 = u32::MAX - 1;

/// How much a cache may hold before it is cleared.
const CAPACITY: usize = 2 * (1 << 20);
/// Prefilter calls a search makes before judging it, and the bytes each must skip on average
/// for it to stay.
const PREFILTER_TRIAL: usize = 8;
const PREFILTER_MIN_SKIP: usize = 32;
/// The most NFA states for which DFA rows are indexed by byte rather than by byte class.
const BY_BYTE_STATES: usize = 64;
/// How many times a search may clear the cache before it gives up when it makes little progress.
const MAX_CLEARS: usize = 3;
/// Bytes per state below which a search that keeps clearing the cache gives up.
const MIN_BYTES_PER_STATE: usize = 10;

/// A fast hasher for small keys (states, transition lists): one multiply per word.
#[derive(Default)]
pub struct FxHasher(u64);

impl Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u8(&mut self, i: u8) {
        self.write_u64(u64::from(i));
    }

    fn write_u32(&mut self, i: u32) {
        self.write_u64(u64::from(i));
    }

    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }

    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

/// The states built so far for one NFA and one [`Kind`].
pub struct Cache {
    kind: Kind,
    /// Whether idle start states are tagged (a search has prefixes to skip to).
    tag_start: bool,
    keys: Vec<Key>,
    map: HashMap<Key, u32, BuildHasherDefault<FxHasher>>,
    /// `transitions[state * stride + class]`; the last column is the end of input.
    transitions: Vec<u32>,
    stride: usize,
    /// The column of each byte: the NFA's byte classes, or for a small NFA the byte itself
    /// (wider rows, but the search loop skips the class lookup).
    classes: [u8; 256],
    by_byte: bool,
    /// Start states by the side before the start, unanchored then anchored.
    starts: [u32; 2 * Side::COUNT],
    memory: usize,
    clears: usize,
    // Scratch for building states.
    visited: Vec<u32>,
    visit_mark: u32,
    stack: Vec<StateId>,
    leaves: Vec<StateId>,
}

impl Cache {
    pub fn new(nfa: &Nfa, kind: Kind, tag_start: bool) -> Self {
        let by_byte = nfa.states.len() <= BY_BYTE_STATES;
        let (classes, columns) = if by_byte {
            (
                std::array::from_fn(|b| u8::try_from(b).unwrap_or(u8::MAX)),
                256,
            )
        } else {
            (nfa.byte_classes.map, nfa.byte_classes.len)
        };
        Self {
            classes,
            by_byte,
            kind,
            tag_start,
            keys: Vec::new(),
            map: HashMap::default(),
            transitions: Vec::new(),
            stride: columns + 1,
            starts: [UNKNOWN; 2 * Side::COUNT],
            memory: 0,
            clears: 0,
            visited: vec![0; nfa.states.len()],
            visit_mark: 0,
            stack: Vec::new(),
            leaves: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.keys.clear();
        self.map.clear();
        self.transitions.clear();
        self.starts = [UNKNOWN; 2 * Side::COUNT];
        self.memory = 0;
        self.clears += 1;
    }

    /// The id (premultiplied by the stride, tagged) of the state `key`, building it if new.
    fn intern(&mut self, key: Key) -> u32 {
        let idle = key.seeds.is_empty() && !key.matched;
        let tags = if key.matched { MATCH } else { 0 }
            | if idle && !key.seeding { DEAD } else { 0 }
            | if idle && key.seeding && self.tag_start {
                START
            } else {
                0
            };
        if let Some(&id) = self.map.get(&key) {
            return id;
        }
        let index = self.keys.len();
        let id = u32::try_from(index * self.stride).unwrap_or(!TAGS) | tags;
        self.memory += self.stride * 4 + key.seeds.len() * 4 * 2 + 64;
        self.transitions
            .extend(std::iter::repeat_n(UNKNOWN, self.stride));
        self.keys.push(key.clone());
        self.map.insert(key, id);
        id
    }

    const fn index(&self, id: u32) -> usize {
        (id & !TAGS) as usize / self.stride
    }
}

/// The side a byte falls on as seen by an NFA with no assertions: always the same, so states
/// differ only by what matters.
const fn side_for(nfa: &Nfa, byte: Option<u8>) -> Side {
    match Side::of(byte) {
        _ if nfa.looks.is_empty() => Side::Other,
        Side::NonAscii if !nfa.unicode_word => Side::Other,
        side => side,
    }
}

/// Whether deciding `look` between `before` and `after` needs characters the DFA does not see
/// (a Unicode word assertion next to a non-ASCII byte).
fn needs_characters(look: Look, before: Option<u8>, after: Option<u8>) -> bool {
    look.is_unicode_word()
        && (before.is_some_and(|b| b >= 0x80) || after.is_some_and(|b| b >= 0x80))
}

#[inline]
fn start_state(nfa: &Nfa, cache: &mut Cache, before: Option<u8>, anchored: bool) -> u32 {
    let side = side_for(nfa, before);
    let slot = side as usize + if anchored { Side::COUNT } else { 0 };
    match cache.starts[slot] {
        UNKNOWN => build_start(nfa, cache, side, slot, anchored),
        id => id,
    }
}

#[cold]
#[inline(never)]
fn build_start(nfa: &Nfa, cache: &mut Cache, side: Side, slot: usize, anchored: bool) -> u32 {
    let key = Key {
        side,
        seeding: !anchored,
        matched: false,
        seeds: if anchored {
            Box::new([nfa.start])
        } else {
            Box::new([])
        },
    };
    let id = cache.intern(key);
    cache.starts[slot] = id;
    id
}

/// Builds the state after `id` reads `input` (`None`: the end of input).
fn compute(nfa: &Nfa, cache: &mut Cache, id: u32, input: Option<u8>) -> u32 {
    let current = if cache.memory > CAPACITY {
        let key = cache.keys[cache.index(id)].clone();
        cache.clear();
        cache.intern(key)
    } else {
        id
    };
    let key = cache.keys[cache.index(current)].clone();
    let known = key.side.representative();
    let (before, after) = match cache.kind {
        Kind::Forward => (known, input),
        Kind::Reverse => (input, known),
    };

    // The epsilon closure of the seeds (then the start, while seeding), in priority order.
    cache.visit_mark = cache.visit_mark.wrapping_add(1);
    if cache.visit_mark == 0 {
        cache.visited.fill(0);
        cache.visit_mark = 1;
    }
    let mark = cache.visit_mark;
    cache.leaves.clear();
    let roots = key
        .seeds
        .iter()
        .copied()
        .chain(key.seeding.then_some(nfa.start));
    for root in roots {
        cache.stack.push(root);
        while let Some(mut sid) = cache.stack.pop() {
            loop {
                let seen = &mut cache.visited[sid as usize];
                if *seen == mark {
                    break;
                }
                *seen = mark;
                match &nfa.states[sid as usize] {
                    State::Bytes(_) | State::Match => {
                        cache.leaves.push(sid);
                        break;
                    }
                    State::Fail => break,
                    State::Look { look, next } => {
                        if needs_characters(*look, before, after) {
                            cache.stack.clear();
                            let index = cache.index(current) * cache.stride + column(cache, input);
                            cache.transitions[index] = QUIT;
                            return QUIT;
                        }
                        if !look::holds_between(*look, before, after) {
                            break;
                        }
                        sid = *next;
                    }
                    State::Union(alternates) => {
                        let Some((&first, rest)) = alternates.split_first() else {
                            break;
                        };
                        cache.stack.extend(rest.iter().rev());
                        sid = first;
                    }
                    State::Capture { next, .. } => sid = *next,
                }
            }
        }
    }

    // Step every leaf over the input, stopping at a match when lower priorities die there.
    let mut matched = false;
    let mut seeds: Vec<StateId> = Vec::new();
    for &leaf in &cache.leaves {
        match &nfa.states[leaf as usize] {
            State::Match => {
                matched = true;
                if cache.kind == Kind::Forward {
                    break;
                }
            }
            State::Bytes(transitions) => {
                if let Some(byte) = input
                    && let Some(t) = crate::nfa::step(transitions, byte)
                    && !seeds.contains(&t.next)
                {
                    seeds.push(t.next);
                }
            }
            _ => {}
        }
    }
    let next = Key {
        side: side_for(nfa, input),
        seeding: key.seeding && !matched,
        matched,
        seeds: seeds.into_boxed_slice(),
    };
    let next_id = cache.intern(next);
    let column = column(cache, input);
    let index = cache.index(current) * cache.stride + column;
    cache.transitions[index] = next_id;
    next_id
}

/// Takes the transition `table` has no fast answer for: builds it if unknown, gives up on a quit
/// byte or on a cache that keeps overflowing with little progress.
fn slow_step(
    nfa: &Nfa,
    cache: &mut Cache,
    id: u32,
    next: u32,
    input: Option<u8>,
    progress: &mut usize,
    searched: usize,
) -> Result<u32, GaveUp> {
    let next = if next == UNKNOWN {
        let clears = cache.clears;
        let next = compute(nfa, cache, id, input);
        if cache.clears != clears {
            if cache.clears > MAX_CLEARS
                && searched.abs_diff(*progress) < MIN_BYTES_PER_STATE * cache.keys.len().max(1)
            {
                return Err(GaveUp);
            }
            *progress = searched;
        }
        next
    } else {
        next
    };
    if next == QUIT { Err(GaveUp) } else { Ok(next) }
}

fn column(cache: &Cache, input: Option<u8>) -> usize {
    input.map_or(cache.stride - 1, |b| {
        usize::from(cache.classes[usize::from(b)])
    })
}

/// Where [`fast_forward`] stopped: bytes it consumed and the state it is in.
struct Stopped {
    consumed: usize,
    id: u32,
}

/// Follows transitions over `bytes` from `id`, four lookups per round; stops at the end, or
/// before the byte whose transition has a tag in `stop_on` (returned with it). `UNTAGGED`: the
/// fast path stops on every tag, so the ids it carries on with have none to strip. `BY_BYTE`:
/// rows are indexed by the byte itself.
#[allow(clippy::inline_always)] // The search loop: a call per tagged byte costs more than the copies.
#[inline(always)]
fn fast_forward<const UNTAGGED: bool, const BY_BYTE: bool>(
    table: &[u32],
    classes: &[u8; 256],
    id: u32,
    bytes: &[u8],
    stop_on: u32,
) -> (Stopped, Option<u32>) {
    debug_assert!(!UNTAGGED || stop_on == TAGS);
    let step = |id: u32, byte: u8| {
        let row = if UNTAGGED { id } else { id & !TAGS };
        let column = if BY_BYTE {
            usize::from(byte)
        } else {
            usize::from(classes[usize::from(byte)])
        };
        table[row as usize + column]
    };
    // Only the first id can carry a tag on the untagged path.
    let mut id = id & !TAGS;
    let (quads, rest) = bytes.as_chunks::<4>();
    for (i, quad) in quads.iter().enumerate() {
        for (j, &byte) in quad.iter().enumerate() {
            let next = step(id, byte);
            if next & stop_on != 0 {
                return (
                    Stopped {
                        consumed: i * 4 + j,
                        id,
                    },
                    Some(next),
                );
            }
            id = next;
        }
    }
    let done = quads.len() * 4;
    for (j, &byte) in rest.iter().enumerate() {
        let next = step(id, byte);
        if next & stop_on != 0 {
            return (
                Stopped {
                    consumed: done + j,
                    id,
                },
                Some(next),
            );
        }
        id = next;
    }
    (
        Stopped {
            consumed: bytes.len(),
            id,
        },
        None,
    )
}

/// Searches forward from `start`; the end of the leftmost-first match, or with `earliest`, the
/// end of the first match seen (enough to know there is one). With `prefixes`, every match
/// starts with one of them, and the search skips to them while nothing is in progress.
#[allow(clippy::too_many_arguments)] // One search's inputs; a struct would only rename them.
#[inline]
pub fn find_end(
    nfa: &Nfa,
    cache: &mut Cache,
    haystack: &[u8],
    start: usize,
    end: usize,
    anchored: bool,
    earliest: bool,
    prefixes: Option<&Prefilter>,
) -> Result<Option<usize>, GaveUp> {
    // A search without a prefilter (anchored, or nothing to skip to) is compiled apart, without
    // the prefilter's bookkeeping.
    if prefixes.is_some() {
        find_end_with::<true>(
            nfa, cache, haystack, start, end, anchored, earliest, prefixes,
        )
    } else {
        find_end_with::<false>(nfa, cache, haystack, start, end, anchored, earliest, None)
    }
}

#[allow(clippy::too_many_arguments)] // As `find_end`.
fn find_end_with<const PREFILTER: bool>(
    nfa: &Nfa,
    cache: &mut Cache,
    haystack: &[u8],
    start: usize,
    end: usize,
    anchored: bool,
    earliest: bool,
    prefixes: Option<&Prefilter>,
) -> Result<Option<usize>, GaveUp> {
    let prefixes = if PREFILTER { prefixes } else { None };
    cache.clears = 0;
    let mut progress = start;
    let before = |at: usize| at.checked_sub(1).map(|i| haystack[i]);
    let mut id = start_state(nfa, cache, before(start), anchored);
    let mut last = None;
    let mut at = start;
    // A prefilter that keeps landing a few bytes on is dropped for the rest of the search (the
    // DFA alone is faster there); `stop` then lets idle states through the fast path.
    let mut prefilter = prefixes;
    // The caller found `start` with the prefilter already: searching again there finds it.
    let mut known = prefilter.is_some();
    let (mut calls, mut skipped) = (0_usize, 0_usize);
    let mut stop = TAGS;
    loop {
        if id & START != 0
            && !std::mem::take(&mut known)
            && let Some(found) = prefilter
        {
            // Nothing is in progress: no match starts before the next candidate.
            match found.find(&haystack[..end], at) {
                None => return Ok(last),
                Some(next) => {
                    calls += 1;
                    skipped += next - at;
                    if next > at {
                        at = next;
                        id = start_state(nfa, cache, before(at), anchored);
                    }
                }
            }
            if calls >= PREFILTER_TRIAL && skipped < calls * PREFILTER_MIN_SKIP {
                prefilter = None;
                stop = MATCH | DEAD;
            }
        }
        // The fast path: one lookup per byte until a state with a tag.
        let (table, classes, bytes) = (&cache.transitions, &cache.classes, &haystack[at..end]);
        let (stopped, next) = match (stop == TAGS, cache.by_byte) {
            (true, true) => fast_forward::<true, true>(table, classes, id, bytes, stop),
            (true, false) => fast_forward::<true, false>(table, classes, id, bytes, stop),
            (false, true) => fast_forward::<false, true>(table, classes, id, bytes, stop),
            (false, false) => fast_forward::<false, false>(table, classes, id, bytes, stop),
        };
        at += stopped.consumed;
        id = stopped.id;
        let Some(next) = next else {
            break;
        };
        let input = Some(haystack[at]);
        id = slow_step(nfa, cache, id, next, input, &mut progress, at)?;
        if id & MATCH != 0 {
            last = Some(at);
            if earliest {
                return Ok(last);
            }
        }
        if id & DEAD != 0 {
            return Ok(last);
        }
        at += 1;
    }
    let input = haystack.get(end).copied();
    let next = cache.transitions[(id & !TAGS) as usize + column(cache, input)];
    let id = slow_step(nfa, cache, id, next, input, &mut progress, end)?;
    if id & MATCH != 0 {
        last = Some(end);
    }
    Ok(last)
}

/// Searches backward from `end` (where a match ends) down to `start`; where the leftmost match
/// ending at `end` starts.
pub fn find_start(
    nfa: &Nfa,
    cache: &mut Cache,
    haystack: &[u8],
    start: usize,
    end: usize,
) -> Result<Option<usize>, GaveUp> {
    cache.clears = 0;
    let mut progress = end;
    let mut id = start_state(nfa, cache, haystack.get(end).copied(), true);
    let mut last = None;
    let mut at = end;
    while at > start {
        let (table, classes) = (&cache.transitions, &cache.classes);
        let next =
            table[(id & !TAGS) as usize + usize::from(classes[usize::from(haystack[at - 1])])];
        id = if next & TAGS == 0 {
            next
        } else {
            slow_step(
                nfa,
                cache,
                id,
                next,
                Some(haystack[at - 1]),
                &mut progress,
                at,
            )?
        };
        at -= 1;
        if id & TAGS != 0 {
            if id & MATCH != 0 {
                last = Some(at + 1);
            }
            if id & DEAD != 0 {
                return Ok(last);
            }
        }
    }
    let input = start.checked_sub(1).map(|i| haystack[i]);
    let next = cache.transitions[(id & !TAGS) as usize + column(cache, input)];
    let id = slow_step(nfa, cache, id, next, input, &mut progress, start)?;
    if id & MATCH != 0 {
        last = Some(start);
    }
    Ok(last)
}
