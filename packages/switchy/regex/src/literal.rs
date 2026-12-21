//! Literal facts about a pattern that let a search skip text: what every match starts with
//! (prefixes) and what every match contains (required literals), as needles. A needle is a
//! short sequence of positions, each matching one to three bytes (`error` case-insensitively is
//! `[eE][rR][rR][oO][rR]`), found by scanning eight bytes at a time for the bytes of its rarest
//! position and then checking the rest.

use crate::hir::{Class, Hir};
use crate::simd::{self, Fingerprint, Probe, Ranges};
use crate::unit::Unit;

/// The most bytes one needle position may match.
const MAX_SET: usize = 3;
/// The most positions a needle keeps.
const MAX_LEN: usize = 16;
/// The most needles a set of alternatives may have.
const MAX_NEEDLES: usize = 4;
/// The most characters a class may have to be turned into needle positions.
const MAX_CLASS_CHARS: u32 = 1024;

/// One needle position: the bytes it matches, and (when there are at most three) those bytes
/// to scan for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ByteSet {
    member: [u64; 4],
    /// The members when there are at most [`MAX_SET`] (unused slots repeat the first).
    scan: Option<([u8; MAX_SET], u8)>,
}

impl ByteSet {
    fn new(bytes: impl IntoIterator<Item = u8>) -> Option<Self> {
        let mut member = [0_u64; 4];
        for b in bytes {
            member[usize::from(b / 64)] |= 1 << (b % 64);
        }
        let count: u32 = member.iter().map(|w| w.count_ones()).sum();
        if count == 0 {
            return None;
        }
        let scan = (count as usize <= MAX_SET).then(|| {
            let mut found =
                (0..=255_u8).filter(|&b| member[usize::from(b / 64)] & (1 << (b % 64)) != 0);
            let first = found.next().unwrap_or(0);
            let mut bytes = [first; MAX_SET];
            for (slot, b) in bytes.iter_mut().skip(1).zip(found) {
                *slot = b;
            }
            (bytes, u8::try_from(count).unwrap_or(0))
        });
        Some(Self { member, scan })
    }

    fn single(b: u8) -> Self {
        let mut member = [0_u64; 4];
        member[usize::from(b / 64)] |= 1 << (b % 64);
        Self {
            member,
            scan: Some(([b; MAX_SET], 1)),
        }
    }

    const fn contains(&self, b: u8) -> bool {
        self.member[(b / 64) as usize] & (1 << (b % 64)) != 0
    }

    /// How often the bytes scanned for occur in text, summed (lower is rarer); `None` when
    /// there are too many to scan for. `wide`: the text is UTF-16, where zero bytes are the
    /// commonest (so never scanned for).
    fn rank(&self, wide: bool) -> Option<u32> {
        let (bytes, len) = self.scan?;
        // Zero bytes are everywhere in UTF-16 text: never scan for them there.
        if wide && bytes[..usize::from(len)].contains(&0) {
            return None;
        }
        Some(
            bytes[..usize::from(len)]
                .iter()
                .map(|&b| u32::from(frequency_rank(b)))
                .sum(),
        )
    }
}

/// A sequence of byte sets: matches where each position's byte is in its set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Needle {
    sets: Vec<ByteSet>,
    /// The rarest position that can be scanned for and the next rarest (the rarest twice when
    /// there is no other): a candidate has both, which rules out most false ones.
    probe: Probe,
    /// Whether both of the probe's positions take one byte.
    single: bool,
}

impl Needle {
    /// A needle, if some position is narrow enough to scan for (`wide`: in UTF-16 bytes).
    fn new(sets: Vec<ByteSet>, wide: bool) -> Option<Self> {
        let mut ranked: Vec<(u32, usize)> = (0..sets.len())
            .filter_map(|i| Some((sets[i].rank(wide)?, i)))
            .collect();
        ranked.sort_unstable();
        let rare = ranked.first()?.1;
        let pair = ranked.get(1).map_or(rare, |&(_, i)| i);
        let bytes = |i: usize| sets[i].scan.map_or([0; MAX_SET], |(bytes, _)| bytes);
        let probe = Probe {
            first_at: rare,
            first: bytes(rare),
            second_at: pair,
            second: bytes(pair),
        };
        Some(Self {
            sets,
            probe,
            single: probe.single(),
        })
    }

    /// The needle's length in bytes.
    pub const fn len(&self) -> usize {
        self.sets.len()
    }

    /// The needle's length in units of `U`.
    pub const fn units<U: Unit>(&self) -> usize {
        if U::WIDE {
            self.sets.len() / 2
        } else {
            self.sets.len()
        }
    }

    fn matches_at(&self, haystack: &[u8], at: usize) -> bool {
        haystack.len() >= at + self.sets.len()
            && self
                .sets
                .iter()
                .zip(&haystack[at..])
                .all(|(set, &b)| set.contains(b))
    }

    /// Where the needle first occurs at or after `start` (in units).
    pub fn find<U: Unit>(&self, haystack: &[U], start: usize) -> Option<usize> {
        let bytes = U::bytes(haystack);
        let last = bytes.len().checked_sub(self.sets.len())?;
        if U::WIDE {
            return simd::find(&[self.probe], self.single, bytes, start * 2, last, |at| {
                at.is_multiple_of(2) && self.matches_at(bytes, at)
            })
            .map(|at| at / 2);
        }
        simd::find(&[self.probe], self.single, bytes, start, last, |at| {
            self.matches_at(bytes, at)
        })
    }

    /// Whether every occurrence of `other` starts with an occurrence of this needle.
    fn covers(&self, other: &Self) -> bool {
        self.sets.len() <= other.sets.len()
            && self.sets.iter().zip(&other.sets).all(|(mine, theirs)| {
                theirs
                    .member
                    .iter()
                    .zip(&mine.member)
                    .all(|(t, m)| t & !m == 0)
            })
    }
}

/// Needles any of which marks where a match may be.
#[derive(Clone, Debug)]
pub struct Needles {
    each: Vec<Needle>,
    /// Every needle's probe, tested together in one pass.
    probes: Vec<Probe>,
    /// Whether every probe's positions take one byte.
    single: bool,
    /// The needles' first positions together, when there are several and this CPU can scan
    /// for them that way.
    fingerprint: Option<Fingerprint>,
    /// The shortest needle's length.
    shortest: usize,
}

impl Needles {
    fn new(needles: Vec<Needle>) -> Option<Self> {
        // A needle another one starts with is found wherever that one is: keep the shorter.
        let mut kept: Vec<Needle> = Vec::with_capacity(needles.len());
        for needle in needles {
            if kept.iter().any(|k| k.covers(&needle)) {
                continue;
            }
            kept.retain(|k| !needle.covers(k));
            kept.push(needle);
        }
        let probes = kept.iter().map(|n| n.probe).collect();
        let single = kept.iter().all(|n| n.single);
        let fingerprint = Self::fingerprint(&kept);
        let shortest = kept.iter().map(Needle::len).min().unwrap_or(0);
        (!kept.is_empty()).then_some(Self {
            shortest,
            each: kept,
            probes,
            single,
            fingerprint,
        })
    }

    /// A fingerprint of several needles' first (up to three) positions, when each of those
    /// positions takes few bytes (wide ones would make most positions candidates).
    fn fingerprint(needles: &[Needle]) -> Option<Fingerprint> {
        let len = needles.iter().map(Needle::len).min()?.min(3);
        if needles.len() < 2
            || needles
                .iter()
                .any(|n| n.sets[..len].iter().any(|set| set.scan.is_none()))
        {
            return None;
        }
        let positions: Vec<Vec<[u64; 4]>> = needles
            .iter()
            .map(|n| n.sets[..len].iter().map(|set| set.member).collect())
            .collect();
        Fingerprint::new(&positions)
    }

    /// The earliest position at or after `start` where one of the needles occurs (in units).
    pub fn find<U: Unit>(&self, haystack: &[U], start: usize) -> Option<usize> {
        if let [one] = self.each.as_slice() {
            return one.find(haystack, start);
        }
        let bytes = U::bytes(haystack);
        let last = bytes.len().checked_sub(self.shortest())?;
        let (start, step) = if U::WIDE { (start * 2, 2) } else { (start, 1) };
        let accept = |at: usize| {
            at.is_multiple_of(step) && self.each.iter().any(|n| n.matches_at(bytes, at))
        };
        let found = self.fingerprint.as_ref().map_or_else(
            || simd::find(&self.probes, self.single, bytes, start, last, accept),
            |fingerprint| fingerprint.find(bytes, start, last, accept),
        );
        found.map(|at| at / step)
    }

    /// The single needle, if there is exactly one.
    pub const fn single(&self) -> Option<&Needle> {
        match self.each.as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }

    /// The shortest needle's length.
    const fn shortest(&self) -> usize {
        self.shortest
    }
}

/// What a search can skip to while nothing is in progress: an occurrence of a literal prefix,
/// or a byte a match can start with.
#[derive(Clone, Debug)]
pub enum Prefilter {
    Needles(Needles),
    Starts(Ranges),
}

impl Prefilter {
    /// Scanning for the bytes matches start with, when none of them is common in text (a
    /// common one stops the scan nearly everywhere).
    pub fn starts(set: &[bool; 256]) -> Option<Self> {
        let common = (0..=255_u8).any(|b| set[usize::from(b)] && frequency_rank(b) >= 210);
        if common {
            return None;
        }
        Ranges::new(set).map(Self::Starts)
    }

    /// Where a match may first start at or after `start` (in units).
    pub fn find<U: Unit>(&self, haystack: &[U], start: usize) -> Option<usize> {
        match self {
            Self::Needles(needles) => needles.find(haystack, start),
            Self::Starts(ranges) => {
                let bytes = U::bytes(haystack);
                if !U::WIDE {
                    return ranges.find(bytes, start);
                }
                // Only byte NFAs have start ranges; a unit's low byte is checked here anyway.
                let mut at = start * 2;
                loop {
                    let found = ranges.find(bytes, at)?;
                    if found.is_multiple_of(2) {
                        return Some(found / 2);
                    }
                    at = found + 1;
                }
            }
        }
    }
}

/// Needles made of literals, when every literal can be scanned for.
fn needles_of(lits: Vec<Lit>, wide: bool) -> Option<Needles> {
    Needles::new(
        lits.into_iter()
            .map(|lit| Needle::new(lit.sets, wide))
            .collect::<Option<Vec<_>>>()?,
    )
}

/// What every match starts with, as needles (`None` when matches may start with too many
/// things, or with anything). `exact` means the single needle is the whole pattern: a match is
/// exactly an occurrence of it. `wide`: the pattern searches UTF-16 (needles of two bytes per
/// unit, native endian).
pub fn prefixes(hir: &Hir, wide: bool) -> Option<(Needles, bool)> {
    let seq = prefix_seq(hir, wide)?;
    if seq.is_empty() || seq.iter().any(|lit| lit.sets.is_empty()) {
        return None;
    }
    let exact = seq.len() == 1 && seq[0].exact;
    Some((needles_of(seq, wide)?, exact))
}

/// Needles at least one of which every match contains, when they are long enough to be worth
/// searching for.
pub fn required(hir: &Hir, wide: bool) -> Option<Needles> {
    let needles = required_needles(hir, wide)?;
    (needles.shortest() >= if wide { 6 } else { 3 }).then_some(needles)
}

/// A literal prefix being built: its byte sets, and whether it is all of what it came from.
#[derive(Clone, Debug)]
struct Lit {
    sets: Vec<ByteSet>,
    exact: bool,
}

/// The literals one class can be: one per character when there are few, else (for characters
/// of one encoded length) one literal of each position's possible bytes, which is wider than
/// the class and so not exact.
fn class_lits(class: &Class, wide: bool) -> Option<Vec<Lit>> {
    match class {
        Class::Units(c) => unit_lits(c, wide),
        Class::Bytes(c) => Some(vec![Lit {
            sets: vec![ByteSet::new(c.ranges().iter().flat_map(|&(a, b)| a..=b))?],
            exact: true,
        }]),
        Class::Unicode(c) if c.is_ascii() => Some(vec![Lit {
            sets: vec![ByteSet::new(c.ranges().iter().flat_map(|&(a, b)| {
                u8::try_from(a).unwrap_or(0)..=u8::try_from(b).unwrap_or(0)
            }))?],
            exact: true,
        }]),
        Class::Unicode(c) => {
            let count = c.ranges().iter().try_fold(0_u32, |n, &(a, b)| {
                n.checked_add(u32::from(b) - u32::from(a) + 1)
            })?;
            if count > MAX_CLASS_CHARS {
                return None;
            }
            let chars = c
                .ranges()
                .iter()
                .flat_map(|&(a, b)| (u32::from(a)..=u32::from(b)).filter_map(char::from_u32));
            if count as usize <= MAX_SET {
                return Some(
                    chars
                        .map(|ch| Lit {
                            sets: ch.to_string().bytes().map(ByteSet::single).collect(),
                            exact: true,
                        })
                        .collect(),
                );
            }
            // Ranges ascend, so every character encodes to one length when the first and the
            // last do.
            let len = c.ranges().first()?.0.len_utf8();
            if c.ranges().last()?.1.len_utf8() != len {
                return None;
            }
            let mut members = [[0_u64; 4]; 4];
            for ch in chars {
                let mut buf = [0; 4];
                for (member, &b) in members.iter_mut().zip(ch.encode_utf8(&mut buf).as_bytes()) {
                    member[usize::from(b / 64)] |= 1 << (b % 64);
                }
            }
            let sets = members[..len]
                .iter()
                .map(|member| {
                    ByteSet::new(
                        (0..=255_u8).filter(|&b| member[usize::from(b / 64)] >> (b % 64) & 1 != 0),
                    )
                })
                .collect::<Option<Vec<_>>>()?;
            Some(vec![Lit { sets, exact: false }])
        }
    }
}

/// The literals a unit class can be: one per unit when there are few (each unit one byte, or two
/// in UTF-16 memory order), else one literal of each byte position's possible bytes.
fn unit_lits(class: &crate::class::UnitClass, wide: bool) -> Option<Vec<Lit>> {
    let count = class.ranges().iter().try_fold(0_u32, |n, &(a, b)| {
        n.checked_add(u32::from(b) - u32::from(a) + 1)
    })?;
    if count > MAX_CLASS_CHARS && (wide || class.ranges().last()?.1 > 0xFF) {
        return None;
    }
    let units = || class.ranges().iter().flat_map(|&(a, b)| a..=b);
    let encode = |u: u16| -> Vec<u8> {
        if wide {
            u.to_ne_bytes().to_vec()
        } else {
            vec![u8::try_from(u).unwrap_or(u8::MAX)]
        }
    };
    if count as usize <= MAX_SET {
        return Some(
            units()
                .map(|u| Lit {
                    sets: encode(u).into_iter().map(ByteSet::single).collect(),
                    exact: true,
                })
                .collect(),
        );
    }
    let width = if wide { 2 } else { 1 };
    let mut members = [[0_u64; 4]; 2];
    for u in units() {
        for (member, b) in members.iter_mut().zip(encode(u)) {
            member[usize::from(b / 64)] |= 1 << (b % 64);
        }
    }
    let sets = members[..width]
        .iter()
        .map(|member| {
            ByteSet::new((0..=255_u8).filter(|&b| member[usize::from(b / 64)] >> (b % 64) & 1 != 0))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(vec![Lit { sets, exact: !wide }])
}

const fn class_is_empty(class: &Class) -> bool {
    match class {
        Class::Bytes(c) => c.is_empty(),
        Class::Unicode(c) => c.is_empty(),
        Class::Units(c) => c.is_empty(),
    }
}

/// Every literal a match of `hir` may start with (`None`: too many, or unknowable).
fn prefix_seq(hir: &Hir, wide: bool) -> Option<Vec<Lit>> {
    let exact = |sets| Lit { sets, exact: true };
    match hir {
        Hir::Empty | Hir::Look(_) | Hir::Clear { .. } => Some(vec![exact(Vec::new())]),
        Hir::Literal(bytes) => Some(vec![exact(
            bytes.iter().map(|&b| ByteSet::single(b)).collect(),
        )]),
        Hir::Class(class) if class_is_empty(class) => Some(Vec::new()),
        Hir::Class(class) => class_lits(class, wide),
        Hir::Capture { sub, .. } => prefix_seq(sub, wide),
        Hir::Repetition { min, sub, .. } => {
            let mut seq: Vec<Lit> = prefix_seq(sub, wide)?
                .into_iter()
                .map(|lit| Lit {
                    exact: false,
                    ..lit
                })
                .collect();
            if *min == 0 {
                seq.push(exact(Vec::new()));
            }
            limit(seq)
        }
        Hir::Alternation(subs) => {
            let mut seq = Vec::new();
            for sub in subs {
                seq.extend(prefix_seq(sub, wide)?);
            }
            limit(seq)
        }
        Hir::Concat(subs) => {
            let mut seq = vec![exact(Vec::new())];
            for sub in subs {
                if seq.iter().all(|lit| !lit.exact) {
                    break;
                }
                let Some(next) = prefix_seq(sub, wide) else {
                    for lit in &mut seq {
                        lit.exact = false;
                    }
                    break;
                };
                let mut joined = Vec::new();
                for lit in seq {
                    if !lit.exact {
                        joined.push(lit);
                        continue;
                    }
                    for tail in &next {
                        let mut sets = lit.sets.clone();
                        sets.extend(tail.sets.iter().cloned());
                        joined.push(Lit {
                            sets,
                            exact: tail.exact,
                        });
                    }
                }
                seq = limit(joined)?;
            }
            Some(seq)
        }
    }
}

/// Keeps a sequence of literals small: too many is unknowable; long ones are cut (and then are
/// no longer exact). Duplicates go.
fn limit(seq: Vec<Lit>) -> Option<Vec<Lit>> {
    let mut out: Vec<Lit> = Vec::with_capacity(seq.len());
    for mut lit in seq {
        if lit.sets.len() > MAX_LEN {
            lit.sets.truncate(MAX_LEN);
            lit.exact = false;
        }
        if !out
            .iter()
            .any(|o| o.sets == lit.sets && o.exact == lit.exact)
        {
            out.push(lit);
        }
    }
    (out.len() <= MAX_NEEDLES).then_some(out)
}

/// Needles at least one of which every match of `hir` contains.
fn required_needles(hir: &Hir, wide: bool) -> Option<Needles> {
    match hir {
        Hir::Literal(_) | Hir::Class(_) => {
            let seq = prefix_seq(hir, wide)?;
            if seq.is_empty() || seq.iter().any(|lit| lit.sets.is_empty()) {
                return None;
            }
            needles_of(seq, wide)
        }
        Hir::Capture { sub, .. } => required_needles(sub, wide),
        Hir::Repetition { min, sub, .. } if *min > 0 => required_needles(sub, wide),
        Hir::Alternation(subs) => {
            let mut all = Vec::new();
            for sub in subs {
                all.extend(required_needles(sub, wide)?.each);
            }
            if all.len() > MAX_NEEDLES {
                return None;
            }
            Needles::new(all)
        }
        Hir::Concat(subs) => {
            // Each child's own needles, and each run of adjacent literal children joined into
            // one: the best of them.
            let mut runs: Vec<Needles> = Vec::new();
            let mut run: Vec<ByteSet> = Vec::new();
            for sub in subs.iter().chain(std::iter::once(&Hir::Empty)) {
                let single = prefix_seq(sub, wide).filter(|seq| seq.len() == 1 && seq[0].exact);
                match single {
                    Some(seq) if !seq[0].sets.is_empty() => run.extend(seq[0].sets.iter().cloned()),
                    // Assertions and empty pieces neither add to a run nor end it.
                    Some(_) if !matches!(sub, Hir::Empty) => {}
                    _ => {
                        if !run.is_empty() {
                            let mut sets = std::mem::take(&mut run);
                            sets.truncate(MAX_LEN);
                            runs.extend(
                                Needle::new(sets, wide).and_then(|n| Needles::new(vec![n])),
                            );
                        }
                    }
                }
            }
            subs.iter()
                .filter_map(|sub| required_needles(sub, wide))
                .chain(runs)
                .max_by_key(score)
        }
        _ => None,
    }
}

/// How much searching for `needles` narrows a search: long and few is best.
const fn score(needles: &Needles) -> (usize, std::cmp::Reverse<usize>) {
    (needles.shortest(), std::cmp::Reverse(needles.each.len()))
}

/// How common `b` is in text and code: lower is rarer.
const fn frequency_rank(b: u8) -> u8 {
    match b {
        b' ' => 255,
        b'e' | b't' | b'a' | b'o' | b'i' | b'n' | b's' | b'r' | b'h' => 250,
        b'l' | b'd' | b'c' | b'u' | b'm' | b'f' | b'p' | b'g' | b'w' | b'y' | b'b' => 230,
        b'\n' | b'.' | b',' | b'_' | b'-' | b'/' | b':' | b'=' | b'(' | b')' | b'"' => 210,
        b'v' | b'k' | b'x' | b'j' | b'q' | b'z' => 200,
        b'0'..=b'9' => 190,
        b'A'..=b'Z' => 170,
        0x21..=0x7E => 150,
        0x80..=0xBF => 120,
        _ => 100,
    }
}
