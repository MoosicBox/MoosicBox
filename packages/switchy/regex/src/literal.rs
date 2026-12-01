//! Literal facts about a pattern that let a search skip text: what every match starts with
//! (prefixes) and what every match contains (required literals), as needles. A needle is a
//! short sequence of positions, each matching one to three bytes (`error` case-insensitively is
//! `[eE][rR][rR][oO][rR]`), found by scanning eight bytes at a time for the bytes of its rarest
//! position and then checking the rest.

use crate::hir::{Class, Hir};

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
    /// there are too many to scan for.
    fn rank(&self) -> Option<u32> {
        let (bytes, len) = self.scan?;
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
    /// The rarest position that can be scanned for, and the next rarest (when there is another):
    /// a candidate has both, which rules out most false ones.
    rare: usize,
    pair: Option<usize>,
}

impl Needle {
    /// A needle, if some position is narrow enough to scan for.
    fn new(sets: Vec<ByteSet>) -> Option<Self> {
        let mut ranked: Vec<(u32, usize)> = (0..sets.len())
            .filter_map(|i| Some((sets[i].rank()?, i)))
            .collect();
        ranked.sort_unstable();
        let rare = ranked.first()?.1;
        let pair = ranked.get(1).map(|&(_, i)| i);
        Some(Self { sets, rare, pair })
    }

    pub const fn len(&self) -> usize {
        self.sets.len()
    }

    fn scan_of(&self, position: usize) -> Scan {
        let (bytes, len) = self.sets[position].scan.unwrap_or(([0; MAX_SET], 0));
        Scan::new(&bytes[..usize::from(len)])
    }

    fn matches_at(&self, haystack: &[u8], at: usize) -> bool {
        haystack.len() >= at + self.sets.len()
            && self
                .sets
                .iter()
                .zip(&haystack[at..])
                .all(|(set, &b)| set.contains(b))
    }

    /// Where the needle first occurs at or after `start`.
    pub fn find(&self, haystack: &[u8], start: usize) -> Option<usize> {
        let last_start = haystack.len().checked_sub(self.sets.len())?;
        if start > last_start {
            return None;
        }
        let first = self.scan_of(self.rare);
        let Some(pair) = self.pair else {
            let mut from = start;
            while from <= last_start {
                let window = &haystack[from + self.rare..=last_start + self.rare];
                let at = from + first.find(window)?;
                if self.matches_at(haystack, at) {
                    return Some(at);
                }
                from = at + 1;
            }
            return None;
        };
        let second = self.scan_of(pair);
        let scan = |from| {
            pair_find::<64>(&first, &second, self.rare, pair, haystack, from, last_start)
                .or_else(|at| {
                    pair_find::<16>(&first, &second, self.rare, pair, haystack, at, last_start)
                })
                .or_else(|at| {
                    pair_find::<1>(&first, &second, self.rare, pair, haystack, at, last_start)
                })
                .unwrap_or(None)
        };
        let mut from = start;
        loop {
            let at = scan(from)?;
            // A candidate has both positions; the rest decides.
            if self.matches_at(haystack, at) {
                return Some(at);
            }
            from = at + 1;
        }
    }
}

/// Scans candidate starts `p` in blocks of `N`, from `start` while a whole block fits before
/// `last_start`, for the first with `first`'s bytes at `p + first_at` and `second`'s at
/// `p + second_at`.
/// `Ok(Some)` is a candidate, `Ok(None)` none up to `last_start`, `Err(p)` where the blocks
/// stopped fitting.
#[allow(clippy::too_many_arguments)] // The two positions and their scans; a struct would rename them.
fn pair_find<const N: usize>(
    first: &Scan,
    second: &Scan,
    first_at: usize,
    second_at: usize,
    haystack: &[u8],
    start: usize,
    last_start: usize,
) -> Result<Option<usize>, usize> {
    let ([f0, f1, f2], [s0, s1, s2]) = (first.bytes, second.bytes);
    let mut p = start;
    while p + N <= last_start + 1 {
        let (Ok(xs), Ok(ys)) = (
            <&[u8; N]>::try_from(&haystack[p + first_at..p + first_at + N]),
            <&[u8; N]>::try_from(&haystack[p + second_at..p + second_at + N]),
        ) else {
            return Err(p);
        };
        // No early exit inside a block: the compiler turns it into vector compares.
        let mut any = 0_u8;
        for t in 0..N {
            let (x, y) = (xs[t], ys[t]);
            let first_hit = u8::from(x == f0) | u8::from(x == f1) | u8::from(x == f2);
            let second_hit = u8::from(y == s0) | u8::from(y == s1) | u8::from(y == s2);
            any |= first_hit & second_hit;
        }
        if any != 0 {
            return Ok((0..N)
                .find(|&t| first.hit(xs[t]) && second.hit(ys[t]))
                .map(|t| p + t));
        }
        p += N;
    }
    if p > last_start { Ok(None) } else { Err(p) }
}

/// Needles any of which marks where a match may be.
#[derive(Clone, Debug)]
pub struct Needles {
    needles: Vec<Needle>,
}

impl Needles {
    fn new(needles: Vec<Needle>) -> Option<Self> {
        (!needles.is_empty()).then_some(Self { needles })
    }

    /// The earliest position at or after `start` where one of the needles occurs.
    pub fn find(&self, haystack: &[u8], start: usize) -> Option<usize> {
        let mut best: Option<usize> = None;
        for needle in &self.needles {
            // Only text before the best occurrence so far can hold an earlier one.
            let limit = best.map_or(haystack.len(), |b| (b + needle.len()).min(haystack.len()));
            if let Some(at) = needle.find(&haystack[..limit], start) {
                best = Some(best.map_or(at, |b| b.min(at)));
            }
        }
        best
    }

    /// The single needle, if there is exactly one.
    pub const fn single(&self) -> Option<&Needle> {
        match self.needles.as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }

    /// The shortest needle's length.
    fn shortest(&self) -> usize {
        self.needles.iter().map(Needle::len).min().unwrap_or(0)
    }
}

/// Needles made of literals, when every literal can be scanned for.
fn needles_of(lits: Vec<Lit>) -> Option<Needles> {
    Needles::new(
        lits.into_iter()
            .map(|lit| Needle::new(lit.sets))
            .collect::<Option<Vec<_>>>()?,
    )
}

/// What every match starts with, as needles (`None` when matches may start with too many
/// things, or with anything). `exact` means the single needle is the whole pattern: a match is
/// exactly an occurrence of it.
pub fn prefixes(hir: &Hir) -> Option<(Needles, bool)> {
    let seq = prefix_seq(hir)?;
    if seq.is_empty() || seq.iter().any(|lit| lit.sets.is_empty()) {
        return None;
    }
    let exact = seq.len() == 1 && seq[0].exact;
    Some((needles_of(seq)?, exact))
}

/// Needles at least one of which every match contains, when they are long enough to be worth
/// searching for.
pub fn required(hir: &Hir) -> Option<Needles> {
    let needles = required_needles(hir)?;
    (needles.shortest() >= 3).then_some(needles)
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
fn class_lits(class: &Class) -> Option<Vec<Lit>> {
    match class {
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
            let encoded: Vec<Vec<u8>> = chars.map(|ch| ch.to_string().into_bytes()).collect();
            let len = encoded[0].len();
            if encoded.iter().any(|e| e.len() != len) {
                return None;
            }
            let sets = (0..len)
                .map(|i| ByteSet::new(encoded.iter().map(|e| e[i])))
                .collect::<Option<Vec<_>>>()?;
            Some(vec![Lit { sets, exact: false }])
        }
    }
}

const fn class_is_empty(class: &Class) -> bool {
    match class {
        Class::Bytes(c) => c.is_empty(),
        Class::Unicode(c) => c.is_empty(),
    }
}

/// Every literal a match of `hir` may start with (`None`: too many, or unknowable).
fn prefix_seq(hir: &Hir) -> Option<Vec<Lit>> {
    let exact = |sets| Lit { sets, exact: true };
    match hir {
        Hir::Empty | Hir::Look(_) => Some(vec![exact(Vec::new())]),
        Hir::Literal(bytes) => Some(vec![exact(
            bytes.iter().map(|&b| ByteSet::single(b)).collect(),
        )]),
        Hir::Class(class) if class_is_empty(class) => Some(Vec::new()),
        Hir::Class(class) => class_lits(class),
        Hir::Capture { sub, .. } => prefix_seq(sub),
        Hir::Repetition { min, sub, .. } => {
            let mut seq: Vec<Lit> = prefix_seq(sub)?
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
                seq.extend(prefix_seq(sub)?);
            }
            limit(seq)
        }
        Hir::Concat(subs) => {
            let mut seq = vec![exact(Vec::new())];
            for sub in subs {
                if seq.iter().all(|lit| !lit.exact) {
                    break;
                }
                let Some(next) = prefix_seq(sub) else {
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
fn required_needles(hir: &Hir) -> Option<Needles> {
    match hir {
        Hir::Literal(_) | Hir::Class(_) => {
            let seq = prefix_seq(hir)?;
            if seq.is_empty() || seq.iter().any(|lit| lit.sets.is_empty()) {
                return None;
            }
            needles_of(seq)
        }
        Hir::Capture { sub, .. } => required_needles(sub),
        Hir::Repetition { min, sub, .. } if *min > 0 => required_needles(sub),
        Hir::Alternation(subs) => {
            let mut all = Vec::new();
            for sub in subs {
                all.extend(required_needles(sub)?.needles);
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
                let single = prefix_seq(sub).filter(|seq| seq.len() == 1 && seq[0].exact);
                match single {
                    Some(seq) if !seq[0].sets.is_empty() => run.extend(seq[0].sets.iter().cloned()),
                    // Assertions and empty pieces neither add to a run nor end it.
                    Some(_) if !matches!(sub, Hir::Empty) => {}
                    _ => {
                        if !run.is_empty() {
                            let mut sets = std::mem::take(&mut run);
                            sets.truncate(MAX_LEN);
                            runs.extend(Needle::new(sets).and_then(|n| Needles::new(vec![n])));
                        }
                    }
                }
            }
            subs.iter()
                .filter_map(required_needles)
                .chain(runs)
                .max_by_key(score)
        }
        _ => None,
    }
}

/// How much searching for `needles` narrows a search: long and few is best.
fn score(needles: &Needles) -> (usize, std::cmp::Reverse<usize>) {
    (needles.shortest(), std::cmp::Reverse(needles.needles.len()))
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

/// A scan for any of up to three bytes.
struct Scan {
    bytes: [u8; MAX_SET],
}

impl Scan {
    fn new(bytes: &[u8]) -> Self {
        let first = bytes.first().copied().unwrap_or(0);
        let mut out = [first; MAX_SET];
        for (slot, &b) in out.iter_mut().zip(bytes) {
            *slot = b;
        }
        Self { bytes: out }
    }

    fn hit(&self, x: u8) -> bool {
        let [a, b, c] = self.bytes;
        // Bytes, not booleans: the compiler vectorizes it without short-circuit branches.
        (u8::from(x == a) | u8::from(x == b) | u8::from(x == c)) != 0
    }

    /// The index of the first byte of `haystack` this scan looks for: sixty-four bytes at a
    /// time (written so the compiler turns each block into vector compares), then eight at a
    /// time in a word, then one by one.
    fn find(&self, haystack: &[u8]) -> Option<usize> {
        let hit = |x: u8| self.hit(x);
        let (blocks, rest) = haystack.as_chunks::<64>();
        for (i, block) in blocks.iter().enumerate() {
            let mut any = 0_u8;
            for &x in block {
                any |= u8::from(hit(x));
            }
            if any != 0 {
                return block.iter().position(|&x| hit(x)).map(|j| i * 64 + j);
            }
        }
        let mut offset = blocks.len() * 64;
        let lanes = self.bytes.map(|byte| LO * u64::from(byte));
        let (words, tail) = rest.as_chunks::<8>();
        for word in words {
            let word = u64::from_le_bytes(*word);
            let found = equal_lanes(word, lanes[0])
                | equal_lanes(word, lanes[1])
                | equal_lanes(word, lanes[2]);
            if found != 0 {
                // The lowest flagged lane is exact for whichever byte flagged it.
                return Some(offset + found.trailing_zeros() as usize / 8);
            }
            offset += 8;
        }
        tail.iter().position(|&x| hit(x)).map(|j| offset + j)
    }
}

const LO: u64 = 0x0101_0101_0101_0101;
const HI: u64 = 0x8080_8080_8080_8080;

/// The high bit of each lane of `word` holding the byte `repeated` repeats (exact for the
/// lowest such lane; higher ones may be false positives).
const fn equal_lanes(word: u64, repeated: u64) -> u64 {
    let x = word ^ repeated;
    x.wrapping_sub(LO) & !x & HI
}
