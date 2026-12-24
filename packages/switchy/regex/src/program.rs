//! A compiled pattern and the searches over it, on bytes. [`crate::Regex`] and
//! [`crate::bytes::Regex`] are views of this.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use crate::backtrack;
use crate::dfa::{self, Kind};
use crate::error::Error;
use crate::hir::{self, Class, Flags, Hir, Look};
use crate::literal::{self, Needle, Needles, Prefilter};
use crate::look::is_char_boundary;
use crate::nfa::{self, Nfa};
use crate::onepass::{self, OnePass};
use crate::parse;
use crate::pikevm::{self, Limits, NONE, OverLimit};
use crate::pool::Pool;
use crate::unit::Unit;

/// The default limit on a compiled pattern's size, as in regex 1.x.
pub const DEFAULT_SIZE_LIMIT: usize = 10 * (1 << 20);

/// The most memory a program keeps between searches in each cache that has no limit of its
/// own (the lazy DFAs do): one search that needed much must not hold on to it.
const KEEP: usize = 1 << 20;

/// How a pattern is compiled.
#[derive(Clone, Debug)]
pub struct Config {
    pub case_insensitive: bool,
    pub unicode: bool,
    pub size_limit: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            case_insensitive: false,
            unicode: true,
            size_limit: DEFAULT_SIZE_LIMIT,
        }
    }
}

pub struct Program {
    pub pattern: String,
    forward: Nfa,
    reverse: Nfa,
    /// Each group's name (group 0 first).
    pub names: Vec<Option<Box<str>>>,
    /// Whether matches must be valid UTF-8 (a `&str` regex): empty matches never split a
    /// character.
    utf8: bool,
    shape: Shape,
    /// The caches searches use: the first searching thread's without a lock, spares for others.
    caches: Pool<Caches>,
    /// The one-pass DFA that places groups, built at the first search for them (`None` when
    /// the pattern is not one-pass).
    onepass: OnceLock<Option<OnePass>>,
    /// What one simulation of the NFA may use.
    limits: Limits,
    /// The bytes the caches held after the last search.
    cached: AtomicUsize,
}

/// What the pattern's form lets a search skip.
struct Shape {
    /// Every match starts at the start of the haystack (`^` or `\A`, not multi-line).
    anchored_start: bool,
    /// Every match ends at the end of the haystack (`$` or `\z`, not multi-line).
    anchored_end: bool,
    /// The pattern is exactly this needle (no groups, no assertions): a match is an occurrence.
    exact: Option<Needle>,
    /// Every match starts with one of these literals, or with one of these bytes.
    prefixes: Option<Prefilter>,
    /// Every match contains one of these.
    required: Option<Needles>,
    /// The fewest bytes a match spans.
    min_len: usize,
}

impl Shape {
    fn of(hir: &Hir, groups: usize, forward: &Nfa) -> Self {
        let mut has_looks = false;
        hir.visit_looks(&mut |_| has_looks = true);
        let wide = forward.wide;
        let (prefixes, exact) = match literal::prefixes(hir, wide) {
            Some((needles, true)) if !has_looks && groups == 1 => (None, needles.single().cloned()),
            Some((needles, _)) => (Some(Prefilter::Needles(needles)), None),
            None => (
                forward
                    .first_bytes()
                    .and_then(|set| Prefilter::starts(&set)),
                None,
            ),
        };
        Self {
            anchored_start: anchored(hir, Look::Start, <[Hir]>::first),
            anchored_end: anchored(hir, Look::End, <[Hir]>::last),
            exact,
            prefixes,
            required: literal::required(hir, wide),
            min_len: min_len(hir),
        }
    }
}

/// The fewest bytes a match of `hir` spans (`usize::MAX` when it never matches).
fn min_len(hir: &Hir) -> usize {
    match hir {
        Hir::Empty | Hir::Look(_) | Hir::Clear { .. } | Hir::Repetition { min: 0, .. } => 0,
        Hir::Literal(bytes) => bytes.len(),
        Hir::Class(Class::Bytes(class)) => {
            if class.ranges().is_empty() {
                usize::MAX
            } else {
                1
            }
        }
        Hir::Class(Class::Units(class)) => {
            if class.is_empty() {
                usize::MAX
            } else {
                1
            }
        }
        // Ranges ascend, so the first character is the shortest to encode.
        Hir::Class(Class::Unicode(class)) => class
            .ranges()
            .first()
            .map_or(usize::MAX, |&(first, _)| first.len_utf8()),
        Hir::Capture { sub, .. } => min_len(sub),
        Hir::Repetition { min, sub, .. } => min_len(sub).saturating_mul(*min as usize),
        Hir::Concat(subs) => subs
            .iter()
            .fold(0, |total, sub| total.saturating_add(min_len(sub))),
        Hir::Alternation(subs) => subs.iter().map(min_len).min().unwrap_or(usize::MAX),
    }
}

/// Whether every match of `hir` passes `look` at the edge `edge` picks out of a concatenation.
fn anchored(hir: &Hir, look: Look, edge: fn(&[Hir]) -> Option<&Hir>) -> bool {
    match hir {
        Hir::Look(l) => *l == look,
        Hir::Concat(subs) => edge(subs).is_some_and(|sub| anchored(sub, look, edge)),
        Hir::Alternation(subs) => subs.iter().all(|sub| anchored(sub, look, edge)),
        Hir::Capture { sub, .. } => anchored(sub, look, edge),
        Hir::Repetition { min, sub, .. } => *min > 0 && anchored(sub, look, edge),
        Hir::Empty | Hir::Literal(_) | Hir::Class(_) | Hir::Clear { .. } => false,
    }
}

struct Caches {
    forward: dfa::Cache,
    reverse: dfa::Cache,
    pike: pikevm::Cache,
    backtrack: backtrack::Cache,
}

impl Caches {
    fn new(forward: &Nfa, reverse: &Nfa, shape: &Shape) -> Self {
        Self {
            forward: dfa::Cache::new(forward, Kind::Forward, shape.prefixes.is_some()),
            reverse: dfa::Cache::new(reverse, Kind::Reverse, false),
            pike: pikevm::Cache::default(),
            backtrack: backtrack::Cache::default(),
        }
    }

    /// The bytes held.
    fn memory(&self) -> usize {
        self.forward.memory() + self.reverse.memory() + self.pike.memory() + self.backtrack.memory()
    }
}

impl Program {
    pub fn new(pattern: &str, config: &Config, utf8: bool) -> Result<Arc<Self>, Error> {
        let ast = parse::parse(pattern).map_err(|e| Error::syntax(pattern, &e))?;
        let flags = Flags::initial(config.case_insensitive, config.unicode);
        let hir = hir::translate(&ast, flags, utf8).map_err(|e| Error::syntax(pattern, &e))?;
        drop(ast);
        let too_big = |_| Error::too_big(config.size_limit);
        let program =
            Self::from_hir(pattern, &hir, false, utf8, config.size_limit).map_err(too_big)?;
        Ok(Arc::new(program))
    }

    /// Compiles `hir` (16-bit code units when `wide`, else bytes), naming groups as the
    /// expression's captures do.
    pub fn from_hir(
        pattern: &str,
        hir: &Hir,
        wide: bool,
        utf8: bool,
        size_limit: usize,
    ) -> Result<Self, nfa::TooBig> {
        let forward = nfa::compile(hir, false, size_limit, wide)?;
        let reverse = nfa::compile(hir, true, size_limit, wide)?;
        let mut names = vec![None; forward.slots / 2];
        collect_names(hir, &mut names);
        let shape = Shape::of(hir, names.len(), &forward);
        Ok(Self {
            pattern: pattern.to_string(),
            forward,
            reverse,
            names,
            utf8,
            shape,
            caches: Pool::new(),
            onepass: OnceLock::new(),
            limits: Limits::NONE,
            cached: AtomicUsize::new(0),
        })
    }

    /// Makes searches give up past `limits` (only [`Program::captures_at`] reports it: a
    /// program with limits is searched with nothing else).
    pub const fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// The bytes the program takes, with the caches of the thread that searched last.
    pub fn memory(&self) -> usize {
        size_of::<Self>()
            + self.forward.memory
            + self.reverse.memory
            + self
                .onepass
                .get()
                .and_then(Option::as_ref)
                .map_or(0, OnePass::memory)
            + self.cached.load(Ordering::Relaxed)
    }

    /// Runs `f` with a set of caches no other search is using.
    fn with_caches<T>(&self, f: impl FnOnce(&mut Caches) -> T) -> T {
        self.caches.with(
            || Caches::new(&self.forward, &self.reverse, &self.shape),
            |caches| {
                let out = f(caches);
                caches.pike.trim(KEEP);
                caches.backtrack.trim(KEEP);
                self.cached.store(caches.memory(), Ordering::Relaxed);
                out
            },
        )
    }

    /// Whether some assertion looks at Unicode word characters.
    pub const fn has_unicode_word_boundary(&self) -> bool {
        self.forward.unicode_word
    }

    /// Whether an empty match could land inside a character and must be skipped.
    const fn skips_splits(&self) -> bool {
        self.utf8 && self.forward.can_be_empty
    }

    /// Whether the pattern's form rules out any match at or after `start`. (A search anchored at
    /// either end is short already; scanning for a required literal would only add to it.)
    fn ruled_out<U: Unit>(&self, haystack: &[U], start: usize, anchored: bool) -> bool {
        if haystack.len().saturating_sub(start) < self.shape.min_len {
            return true;
        }
        if self.shape.anchored_start {
            return start > 0;
        }
        // With prefixes, the search itself skips to them.
        !anchored
            && !self.shape.anchored_end
            && self.shape.prefixes.is_none()
            && self
                .shape
                .required
                .as_ref()
                .is_some_and(|needles| needles.find(haystack, start).is_none())
    }

    pub fn is_match<U: Unit>(&self, haystack: &[U], start: usize) -> bool {
        if let Some(needle) = &self.shape.exact {
            return needle.find(haystack, start).is_some();
        }
        if self.ruled_out(haystack, start, false) {
            return false;
        }
        if self.skips_splits() {
            return self.find(haystack, start).is_some();
        }
        let Some(start) = self.first_candidate(haystack, start) else {
            return false;
        };
        self.with_caches(|caches| {
            let len = haystack.len();
            let found = if self.shape.anchored_end && !self.shape.anchored_start {
                dfa::find_start(&self.reverse, &mut caches.reverse, haystack, start, len)
            } else {
                dfa::find_end(
                    &self.forward,
                    &mut caches.forward,
                    haystack,
                    start,
                    len,
                    self.shape.anchored_start,
                    true,
                    self.prefixes(),
                )
            };
            found.map_or_else(
                |dfa::GaveUp| {
                    pikevm::search(
                        &self.forward,
                        &mut caches.pike,
                        haystack,
                        start,
                        len,
                        false,
                        &mut [],
                        self.limits,
                    )
                    .unwrap_or(false)
                },
                |found| found.is_some(),
            )
        })
    }

    /// Where a match can first start at or after `start`: the first prefix occurrence when
    /// every match starts with a prefix (found before taking any cache, so text without one
    /// costs only the scan), else `start`.
    fn first_candidate<U: Unit>(&self, haystack: &[U], start: usize) -> Option<usize> {
        match self.prefixes() {
            Some(needles) if !self.shape.anchored_end => needles.find(haystack, start),
            _ => Some(start),
        }
    }

    /// The prefixes an unanchored forward search can skip to.
    fn prefixes(&self) -> Option<&Prefilter> {
        self.shape
            .prefixes
            .as_ref()
            .filter(|_| !self.shape.anchored_start)
    }

    /// The leftmost-first match at or after `start`.
    pub fn find<U: Unit>(&self, haystack: &[U], start: usize) -> Option<(usize, usize)> {
        self.find_at(haystack, start, false).unwrap_or(None)
    }

    /// The leftmost-first match at or after `start`, or with `anchored`, the match starting at
    /// `start`; an error when deciding that takes more than the program's limits.
    fn find_at<U: Unit>(
        &self,
        haystack: &[U],
        start: usize,
        anchored: bool,
    ) -> Result<Option<(usize, usize)>, OverLimit> {
        if !anchored && let Some(needle) = &self.shape.exact {
            return Ok(needle
                .find(haystack, start)
                .map(|at| (at, at + needle.units::<U>())));
        }
        let mut start = start;
        loop {
            if self.ruled_out(haystack, start, anchored) {
                return Ok(None);
            }
            let candidate = if anchored {
                start
            } else {
                match self.first_candidate(haystack, start) {
                    Some(candidate) => candidate,
                    None => return Ok(None),
                }
            };
            let Some(found) =
                self.with_caches(|caches| self.find_once(caches, haystack, candidate, anchored))?
            else {
                return Ok(None);
            };
            if found.0 == found.1
                && self.skips_splits()
                && !is_char_boundary(U::bytes(haystack), found.1)
            {
                if anchored {
                    return Ok(None);
                }
                start = found.1 + 1;
                if start > haystack.len() {
                    return Ok(None);
                }
                continue;
            }
            return Ok(Some(found));
        }
    }

    fn find_once<U: Unit>(
        &self,
        caches: &mut Caches,
        haystack: &[U],
        start: usize,
        anchored: bool,
    ) -> Result<Option<(usize, usize)>, OverLimit> {
        let len = haystack.len();
        let anchored_start = anchored || self.shape.anchored_start;
        if self.shape.anchored_end && !anchored_start {
            // Every match ends at the end: the leftmost start of one that does is the match.
            return match dfa::find_start(&self.reverse, &mut caches.reverse, haystack, start, len) {
                Ok(found) => Ok(found.map(|found| (found, len))),
                Err(dfa::GaveUp) => self.pike_find(caches, haystack, start, false),
            };
        }
        let end = match dfa::find_end(
            &self.forward,
            &mut caches.forward,
            haystack,
            start,
            len,
            anchored_start,
            false,
            if anchored { None } else { self.prefixes() },
        ) {
            Ok(None) => return Ok(None),
            Ok(Some(end)) => end,
            Err(dfa::GaveUp) => return self.pike_find(caches, haystack, start, anchored_start),
        };
        if anchored_start {
            return Ok(Some((start, end)));
        }
        match dfa::find_start(&self.reverse, &mut caches.reverse, haystack, start, end) {
            Ok(Some(found)) => Ok(Some((found, end))),
            Ok(None) | Err(dfa::GaveUp) => self.pike_find(caches, haystack, start, false),
        }
    }

    fn pike_find<U: Unit>(
        &self,
        caches: &mut Caches,
        haystack: &[U],
        start: usize,
        anchored: bool,
    ) -> Result<Option<(usize, usize)>, OverLimit> {
        let mut slots = [NONE; 2];
        let found = pikevm::search(
            &self.forward,
            &mut caches.pike,
            haystack,
            start,
            haystack.len(),
            anchored,
            &mut slots,
            self.limits,
        )?;
        Ok(found.then(|| slots.into()))
    }

    /// The leftmost-first match at or after `start` with every group's slots.
    pub fn captures<U: Unit>(&self, haystack: &[U], start: usize) -> Option<Vec<usize>> {
        self.captures_at(haystack, start, false).unwrap_or(None)
    }

    /// The leftmost-first match at or after `start` (or with `anchored`, the match starting at
    /// `start`) with every group's slots; an error when finding it takes more than the
    /// program's limits.
    pub fn captures_at<U: Unit>(
        &self,
        haystack: &[U],
        start: usize,
        anchored: bool,
    ) -> Result<Option<Vec<usize>>, OverLimit> {
        let Some((found_start, found_end)) = self.find_at(haystack, start, anchored)? else {
            return Ok(None);
        };
        let mut slots = vec![NONE; self.forward.slots];
        if self.forward.slots == 2 {
            slots[0] = found_start;
            slots[1] = found_end;
            return Ok(Some(slots));
        }
        if let Some(onepass) = self.onepass.get_or_init(|| {
            if self.forward.clears {
                None
            } else {
                onepass::build(&self.forward)
            }
        }) {
            let matched = onepass.search(haystack, found_start, found_end, &mut slots);
            debug_assert!(
                matched,
                "the match found is found again by the one-pass DFA: {:?} {:?} {found_start}..{found_end}",
                self.pattern,
                String::from_utf8_lossy(U::bytes(haystack))
            );
            return Ok(matched.then_some(slots));
        }
        // The match is known; the groups only have to be placed inside it: by backtracking
        // when the span is short enough, else by the NFA simulation (the same answer).
        let matched = self.with_caches(|caches| {
            if backtrack::fits(&self.forward, found_start, found_end) {
                Ok(backtrack::search_anchored(
                    &self.forward,
                    &mut caches.backtrack,
                    haystack,
                    found_start,
                    found_end,
                    &mut slots,
                ))
            } else {
                pikevm::search(
                    &self.forward,
                    &mut caches.pike,
                    haystack,
                    found_start,
                    found_end,
                    true,
                    &mut slots,
                    self.limits,
                )
            }
        })?;
        debug_assert!(
            matched,
            "the match found is found again anchored at its start"
        );
        Ok(matched.then_some(slots))
    }
}

fn collect_names(hir: &Hir, names: &mut [Option<Box<str>>]) {
    match hir {
        Hir::Capture { index, name, sub } => {
            if let Some(slot) = names.get_mut(*index as usize) {
                slot.clone_from(name);
            }
            collect_names(sub, names);
        }
        Hir::Repetition { sub, .. } => collect_names(sub, names),
        Hir::Concat(subs) | Hir::Alternation(subs) => {
            for sub in subs {
                collect_names(sub, names);
            }
        }
        Hir::Empty | Hir::Literal(_) | Hir::Class(_) | Hir::Look(_) | Hir::Clear { .. } => {}
    }
}
