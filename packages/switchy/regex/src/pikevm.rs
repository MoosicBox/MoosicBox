//! The NFA simulation: every search in time linear in the haystack (times the NFA's size),
//! reporting the leftmost-first match and its capture groups.
//!
//! Threads are kept in priority order; at each position a thread's epsilon closure is explored
//! depth first with higher-priority alternatives first, and a state reached once is not reached
//! again at that position, so the surviving path into each state is the one a backtracking
//! engine would try first. When the highest-priority live thread reaches the match state, every
//! lower-priority thread is dropped.

use crate::look;
use crate::nfa::{Nfa, State, StateId};
use crate::unit::Unit;

/// An unset capture slot.
pub const NONE: usize = usize::MAX;

/// What one search may use; past it, the search gives up.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The capture slots the threads at one position may hold in all.
    pub slots: usize,
    /// The work: a unit for each state explored and each capture slot copied.
    pub work: u64,
}

impl Limits {
    pub const NONE: Self = Self {
        slots: usize::MAX,
        work: u64::MAX,
    };
}

/// A search that ran past its [`Limits`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverLimit;

/// What exploring a state counts for as work, next to copying a slot.
const STATE_WORK: u64 = 8;

/// Reusable memory for searches with one NFA.
#[derive(Clone, Debug, Default)]
pub struct Cache {
    curr: Active,
    next: Active,
    stack: Vec<Frame>,
    scratch: Vec<usize>,
}

#[derive(Clone, Copy, Debug)]
enum Frame {
    Explore(StateId),
    Restore { slot: usize, value: usize },
}

impl Cache {
    /// Gives memory above `keep` bytes back.
    pub fn trim(&mut self, keep: usize) {
        if self.memory() > keep {
            *self = Self::default();
        }
    }

    /// The bytes held.
    pub const fn memory(&self) -> usize {
        self.curr.memory()
            + self.next.memory()
            + self.stack.capacity() * size_of::<Frame>()
            + self.scratch.capacity() * size_of::<usize>()
    }
}

/// The states live at one position, and in priority order the threads there: the states that
/// read a unit or match, each with its capture slots. (Most states are only passed through, and
/// a pattern with many groups has as many states as slots, so slots for each state would take
/// memory quadratic in the pattern.)
#[derive(Clone, Debug, Default)]
struct Active {
    dense: Vec<StateId>,
    sparse: Vec<u32>,
    threads: Vec<StateId>,
    /// `per_state` slots for each thread.
    slots: Vec<usize>,
    per_state: usize,
    /// The most `slots` may hold, and whether a thread did not fit.
    most: usize,
    full: bool,
}

impl Active {
    fn reset(&mut self, states: usize, per_state: usize, most: usize) {
        self.clear();
        self.most = most;
        self.full = false;
        if self.sparse.len() != states {
            self.sparse = vec![0; states];
        }
        self.per_state = per_state;
    }

    fn clear(&mut self) {
        self.dense.clear();
        self.threads.clear();
        self.slots.clear();
    }

    const fn memory(&self) -> usize {
        (self.dense.capacity() + self.sparse.capacity() + self.threads.capacity()) * 4
            + self.slots.capacity() * size_of::<usize>()
    }

    fn contains(&self, id: StateId) -> bool {
        let i = self.sparse[id as usize] as usize;
        i < self.dense.len() && self.dense[i] == id
    }

    /// Adds `id`; whether it was new.
    fn insert(&mut self, id: StateId) -> bool {
        if self.contains(id) {
            return false;
        }
        self.sparse[id as usize] = u32::try_from(self.dense.len()).unwrap_or(u32::MAX);
        self.dense.push(id);
        true
    }

    /// Adds the thread in state `id`, if there is room.
    fn push(&mut self, id: StateId, slots: &[usize]) {
        if self.slots.len() + slots.len() > self.most {
            self.full = true;
            return;
        }
        self.threads.push(id);
        self.slots.extend_from_slice(slots);
    }

    fn slots_of(&self, thread: usize) -> &[usize] {
        let start = thread * self.per_state;
        &self.slots[start..start + self.per_state]
    }
}

/// Searches `haystack[start..end]` (assertions see all of `haystack`). `slots` receives the
/// match's capture slots (as many as it has room for: none to only decide whether there is a
/// match, two for its bounds, all for every group). Returns whether there is a match, unless
/// deciding that takes more than `limits`.
#[allow(clippy::too_many_arguments)] // The span, the anchoring and the limits of one search.
pub fn search<U: Unit>(
    nfa: &Nfa,
    cache: &mut Cache,
    haystack: &[U],
    start: usize,
    end: usize,
    anchored: bool,
    slots: &mut [usize],
    limits: Limits,
) -> Result<bool, OverLimit> {
    let per_state = slots.len();
    let mut work = 0;
    let Cache {
        curr,
        next,
        stack,
        scratch,
    } = cache;
    curr.reset(nfa.states.len(), per_state, limits.slots);
    next.reset(nfa.states.len(), per_state, limits.slots);
    scratch.clear();
    scratch.resize(per_state, NONE);
    let mut matched = false;
    let mut at = start;
    loop {
        if curr.dense.is_empty() && (matched || (anchored && at > start)) {
            break;
        }
        if !matched && (!anchored || at == start) {
            scratch.fill(NONE);
            work += closure(nfa, stack, scratch, curr, haystack, at, nfa.start);
        }
        for i in 0..curr.threads.len() {
            let id = curr.threads[i];
            match &nfa.states[id as usize] {
                State::Bytes(transitions) => {
                    let Some(byte) = haystack.get(at).filter(|_| at < end).map(|u| u.get()) else {
                        continue;
                    };
                    if let Some(t) = crate::nfa::step(transitions, byte) {
                        scratch.copy_from_slice(curr.slots_of(i));
                        work += closure(nfa, stack, scratch, next, haystack, at + 1, t.next);
                    }
                }
                State::Match => {
                    slots.copy_from_slice(curr.slots_of(i));
                    matched = true;
                    break;
                }
                _ => {}
            }
        }
        // (At the end too: a thread that did not fit may be the one that matches.)
        if curr.full || next.full {
            return Err(OverLimit);
        }
        if at >= end {
            break;
        }
        if work > limits.work {
            return Err(OverLimit);
        }
        at += 1;
        std::mem::swap(curr, next);
        next.clear();
    }
    Ok(matched)
}

/// Adds the states reachable from `id` without consuming input to `active`, in priority order,
/// recording capture positions on the way (`slots` is restored before returning). Returns the
/// work done (see [`Limits::work`]).
fn closure<U: Unit>(
    nfa: &Nfa,
    stack: &mut Vec<Frame>,
    slots: &mut [usize],
    active: &mut Active,
    haystack: &[U],
    at: usize,
    id: StateId,
) -> u64 {
    let (states, threads) = (active.dense.len(), active.threads.len());
    stack.push(Frame::Explore(id));
    while let Some(frame) = stack.pop() {
        let mut id = match frame {
            Frame::Restore { slot, value } => {
                slots[slot] = value;
                continue;
            }
            Frame::Explore(id) => id,
        };
        loop {
            if !active.insert(id) {
                break;
            }
            match &nfa.states[id as usize] {
                State::Bytes(_) | State::Match | State::Fail => {
                    active.push(id, slots);
                    break;
                }
                State::Look { look: l, next } => {
                    if !look::holds(*l, haystack, at) {
                        break;
                    }
                    id = *next;
                }
                State::Union(alternates) => {
                    let Some((&first, rest)) = alternates.split_first() else {
                        break;
                    };
                    stack.extend(rest.iter().rev().map(|&a| Frame::Explore(a)));
                    id = first;
                }
                State::Capture { slot, next } => {
                    let slot = *slot as usize;
                    if slot < slots.len() {
                        stack.push(Frame::Restore {
                            slot,
                            value: slots[slot],
                        });
                        slots[slot] = at;
                    }
                    id = *next;
                }
                State::Clear { first, last, next } => {
                    let last = (*last as usize).min(slots.len().saturating_sub(1));
                    for slot in *first as usize..=last {
                        if slot < slots.len() && slots[slot] != NONE {
                            stack.push(Frame::Restore {
                                slot,
                                value: slots[slot],
                            });
                            slots[slot] = NONE;
                        }
                    }
                    id = *next;
                }
            }
        }
    }
    let copied = 2 * slots.len() as u64;
    (active.dense.len() - states) as u64 * STATE_WORK
        + (active.threads.len() - threads) as u64 * copied
}

#[cfg(test)]
mod tests {
    use super::{Cache, Limits, OverLimit, search};
    use crate::hir::{self, Flags};
    use crate::{nfa, parse};

    #[test]
    fn a_thread_that_does_not_fit_at_the_end_is_no_missing_match() {
        let ast = parse::parse("a|b|").unwrap();
        let hir = hir::translate(&ast, Flags::initial(false, false), false).unwrap();
        let nfa = nfa::compile(&hir, false, 1 << 20, false).ok().unwrap();
        let run = |slots: usize| {
            let limits = Limits {
                slots,
                ..Limits::NONE
            };
            let mut cache = Cache::default();
            let mut found = [0; 2];
            search(&nfa, &mut cache, b"", 0, 0, false, &mut found, limits)
        };
        // Three threads of two slots; the last one matches.
        assert_eq!(run(6), Ok(true));
        assert_eq!(run(4), Err(OverLimit));
    }
}
