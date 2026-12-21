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

/// The states live at one position, in priority order, each with its capture slots.
#[derive(Clone, Debug, Default)]
struct Active {
    dense: Vec<StateId>,
    sparse: Vec<u32>,
    slots: Vec<usize>,
    per_state: usize,
}

impl Active {
    fn reset(&mut self, states: usize, per_state: usize) {
        self.dense.clear();
        if self.sparse.len() != states {
            self.sparse = vec![0; states];
        }
        self.per_state = per_state;
        let needed = states * per_state;
        if self.slots.len() != needed {
            self.slots = vec![NONE; needed];
        }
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

    fn slots_of(&mut self, id: StateId) -> &mut [usize] {
        let start = id as usize * self.per_state;
        &mut self.slots[start..start + self.per_state]
    }
}

/// Searches `haystack[start..end]` (assertions see all of `haystack`). `slots` receives the
/// match's capture slots (as many as it has room for: none to only decide whether there is a
/// match, two for its bounds, all for every group). Returns whether there is a match.
pub fn search<U: Unit>(
    nfa: &Nfa,
    cache: &mut Cache,
    haystack: &[U],
    start: usize,
    end: usize,
    anchored: bool,
    slots: &mut [usize],
) -> bool {
    let per_state = slots.len();
    let Cache {
        curr,
        next,
        stack,
        scratch,
    } = cache;
    curr.reset(nfa.states.len(), per_state);
    next.reset(nfa.states.len(), per_state);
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
            closure(nfa, stack, scratch, curr, haystack, at, nfa.start);
        }
        for i in 0..curr.dense.len() {
            let id = curr.dense[i];
            match &nfa.states[id as usize] {
                State::Bytes(transitions) => {
                    let Some(byte) = haystack.get(at).filter(|_| at < end).map(|u| u.get()) else {
                        continue;
                    };
                    if let Some(t) = crate::nfa::step(transitions, byte) {
                        scratch.copy_from_slice(curr.slots_of(id));
                        closure(nfa, stack, scratch, next, haystack, at + 1, t.next);
                    }
                }
                State::Match => {
                    slots.copy_from_slice(curr.slots_of(id));
                    matched = true;
                    break;
                }
                _ => {}
            }
        }
        if at >= end {
            break;
        }
        at += 1;
        std::mem::swap(curr, next);
        next.dense.clear();
    }
    matched
}

/// Adds the states reachable from `id` without consuming input to `active`, in priority order,
/// recording capture positions on the way (`slots` is restored before returning).
fn closure<U: Unit>(
    nfa: &Nfa,
    stack: &mut Vec<Frame>,
    slots: &mut [usize],
    active: &mut Active,
    haystack: &[U],
    at: usize,
    id: StateId,
) {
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
                    active.slots_of(id).copy_from_slice(slots);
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
}
