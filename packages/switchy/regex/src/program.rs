//! A compiled pattern and the searches over it, on bytes. [`crate::Regex`] and
//! [`crate::bytes::Regex`] are views of this.

use std::sync::{Arc, Mutex, PoisonError, TryLockError};

use crate::backtrack;
use crate::dfa::{self, Kind};
use crate::error::Error;
use crate::hir::{self, Flags, Hir, Look};
use crate::literal::{self, Needle, Needles, Prefilter};
use crate::look::is_char_boundary;
use crate::nfa::{self, Nfa};
use crate::parse;
use crate::pikevm::{self, NONE};

/// The default limit on a compiled pattern's size, as in regex 1.x.
pub const DEFAULT_SIZE_LIMIT: usize = 10 * (1 << 20);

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
    /// The caches searches use; a search that finds them busy (another thread searching with
    /// this program) takes a spare.
    caches: Mutex<Caches>,
    spares: Mutex<Vec<Caches>>,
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
}

impl Shape {
    fn of(hir: &Hir, groups: usize, forward: &Nfa) -> Self {
        let mut has_looks = false;
        hir.visit_looks(&mut |_| has_looks = true);
        let (prefixes, exact) = match literal::prefixes(hir) {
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
            required: literal::required(hir),
        }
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
        Hir::Empty | Hir::Literal(_) | Hir::Class(_) => false,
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
}

impl Program {
    pub fn new(pattern: &str, config: &Config, utf8: bool) -> Result<Arc<Self>, Error> {
        let ast = parse::parse(pattern).map_err(|e| Error::syntax(pattern, &e))?;
        let flags = Flags::initial(config.case_insensitive, config.unicode);
        let hir = hir::translate(&ast, flags, utf8).map_err(|e| Error::syntax(pattern, &e))?;
        drop(ast);
        let too_big = |_| Error::too_big(config.size_limit);
        let forward = nfa::compile(&hir, false, config.size_limit).map_err(too_big)?;
        let reverse = nfa::compile(&hir, true, config.size_limit).map_err(too_big)?;
        let mut names = vec![None; forward.slots / 2];
        collect_names(&hir, &mut names);
        let shape = Shape::of(&hir, names.len(), &forward);
        let caches = Caches::new(&forward, &reverse, &shape);
        Ok(Arc::new(Self {
            pattern: pattern.to_string(),
            forward,
            reverse,
            names,
            utf8,
            shape,
            caches: Mutex::new(caches),
            spares: Mutex::new(Vec::new()),
        }))
    }

    /// Runs `f` with a set of caches no other search is using.
    fn with_caches<T>(&self, f: impl FnOnce(&mut Caches) -> T) -> T {
        match self.caches.try_lock() {
            Ok(mut caches) => return f(&mut caches),
            Err(TryLockError::Poisoned(poisoned)) => return f(&mut poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        let spare = self
            .spares
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let mut caches =
            spare.unwrap_or_else(|| Caches::new(&self.forward, &self.reverse, &self.shape));
        let out = f(&mut caches);
        self.spares
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(caches);
        out
    }

    /// Whether an empty match could land inside a character and must be skipped.
    const fn skips_splits(&self) -> bool {
        self.utf8 && self.forward.can_be_empty
    }

    /// Whether the pattern's form rules out any match at or after `start`. (A search anchored at
    /// either end is short already; scanning for a required literal would only add to it.)
    fn ruled_out(&self, haystack: &[u8], start: usize) -> bool {
        if self.shape.anchored_start {
            return start > 0;
        }
        // With prefixes, the search itself skips to them.
        !self.shape.anchored_end
            && self.shape.prefixes.is_none()
            && self
                .shape
                .required
                .as_ref()
                .is_some_and(|needles| needles.find(haystack, start).is_none())
    }

    pub fn is_match(&self, haystack: &[u8], start: usize) -> bool {
        if let Some(needle) = &self.shape.exact {
            return needle.find(haystack, start).is_some();
        }
        if self.ruled_out(haystack, start) {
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
                    )
                },
                |found| found.is_some(),
            )
        })
    }

    /// Where a match can first start at or after `start`: the first prefix occurrence when
    /// every match starts with a prefix (found before taking any cache, so text without one
    /// costs only the scan), else `start`.
    fn first_candidate(&self, haystack: &[u8], start: usize) -> Option<usize> {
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
    pub fn find(&self, haystack: &[u8], start: usize) -> Option<(usize, usize)> {
        if let Some(needle) = &self.shape.exact {
            return needle
                .find(haystack, start)
                .map(|at| (at, at + needle.len()));
        }
        let mut start = start;
        loop {
            if self.ruled_out(haystack, start) {
                return None;
            }
            let candidate = self.first_candidate(haystack, start)?;
            let found = self.with_caches(|caches| self.find_once(caches, haystack, candidate))?;
            if found.0 == found.1 && self.skips_splits() && !is_char_boundary(haystack, found.1) {
                start = found.1 + 1;
                if start > haystack.len() {
                    return None;
                }
                continue;
            }
            return Some(found);
        }
    }

    fn find_once(
        &self,
        caches: &mut Caches,
        haystack: &[u8],
        start: usize,
    ) -> Option<(usize, usize)> {
        let len = haystack.len();
        if self.shape.anchored_end && !self.shape.anchored_start {
            // Every match ends at the end: the leftmost start of one that does is the match.
            return match dfa::find_start(&self.reverse, &mut caches.reverse, haystack, start, len) {
                Ok(found) => found.map(|found| (found, len)),
                Err(dfa::GaveUp) => self.pike_find(caches, haystack, start),
            };
        }
        let end = match dfa::find_end(
            &self.forward,
            &mut caches.forward,
            haystack,
            start,
            len,
            self.shape.anchored_start,
            false,
            self.prefixes(),
        ) {
            Ok(None) => return None,
            Ok(Some(end)) => end,
            Err(dfa::GaveUp) => return self.pike_find(caches, haystack, start),
        };
        if self.shape.anchored_start {
            return Some((start, end));
        }
        match dfa::find_start(&self.reverse, &mut caches.reverse, haystack, start, end) {
            Ok(Some(found)) => Some((found, end)),
            Ok(None) | Err(dfa::GaveUp) => self.pike_find(caches, haystack, start),
        }
    }

    fn pike_find(
        &self,
        caches: &mut Caches,
        haystack: &[u8],
        start: usize,
    ) -> Option<(usize, usize)> {
        let mut slots = [NONE; 2];
        let found = pikevm::search(
            &self.forward,
            &mut caches.pike,
            haystack,
            start,
            haystack.len(),
            self.shape.anchored_start,
            &mut slots,
        );
        found.then(|| slots.into())
    }

    /// The leftmost-first match at or after `start` with every group's slots.
    pub fn captures(&self, haystack: &[u8], start: usize) -> Option<Vec<usize>> {
        let (found_start, found_end) = self.find(haystack, start)?;
        let mut slots = vec![NONE; self.forward.slots];
        // The match is known; the groups only have to be placed inside it: by backtracking
        // when the span is short enough, else by the NFA simulation (the same answer).
        let matched = self.with_caches(|caches| {
            if backtrack::fits(&self.forward, found_start, found_end) {
                backtrack::search_anchored(
                    &self.forward,
                    &mut caches.backtrack,
                    haystack,
                    found_start,
                    found_end,
                    &mut slots,
                )
            } else {
                pikevm::search(
                    &self.forward,
                    &mut caches.pike,
                    haystack,
                    found_start,
                    found_end,
                    true,
                    &mut slots,
                )
            }
        });
        debug_assert!(
            matched,
            "the match found is found again anchored at its start"
        );
        matched.then_some(slots)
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
        Hir::Empty | Hir::Literal(_) | Hir::Class(_) | Hir::Look(_) => {}
    }
}
