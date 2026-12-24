//! A one-pass DFA: places capture groups in a known match with one table lookup per byte, for
//! patterns where the next byte always decides which path a match takes.
//!
//! Each state is an NFA state a byte led to. Its row holds, per byte class, the state the byte
//! leads to and what the epsilon path there passes: capture slots to set to the current position
//! and assertions that must hold at it. A state some epsilon path from which reaches the match
//! state holds that path's slots and assertions too. A pattern is one-pass when no state reaches
//! two paths for one byte class, reaches the match state twice, or reaches some NFA state by two
//! epsilon paths; for anything else [`build`] gives `None` and captures are placed another way.
//!
//! Paths explored after the match state (lower priority, under leftmost-first) are left out: a
//! search records the match and carries on only along paths that rank above it, which is what the
//! NFA simulation would report.

use crate::look::{self, LookSet};
use crate::nfa::{Nfa, State, StateId, UnitClasses};
use crate::unit::Unit;

/// No transition: the search stops.
const DEAD: u32 = u32::MAX;
/// The most table entries (states times byte classes) a one-pass DFA may have.
const MAX_ENTRIES: usize = 1 << 17;

/// What an epsilon path passes: slots unset (`clears`, then) slots set to the position, and
/// assertions that must hold there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Epsilons {
    slots: u64,
    clears: u64,
    looks: LookSet,
}

impl Epsilons {
    /// Whether the path's assertions hold at `at`.
    fn hold<U: Unit>(self, haystack: &[U], at: usize) -> bool {
        self.looks.is_empty() || self.looks.iter().all(|l| look::holds(l, haystack, at))
    }

    /// Unsets the path's cleared slots, then sets its slots to `at`.
    const fn save(self, slots: &mut [usize], at: usize) {
        let mut bits = self.clears;
        while bits != 0 {
            slots[bits.trailing_zeros() as usize] = crate::pikevm::NONE;
            bits &= bits - 1;
        }
        let mut bits = self.slots;
        while bits != 0 {
            slots[bits.trailing_zeros() as usize] = at;
            bits &= bits - 1;
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Transition {
    /// The next state's row start (its index times the stride), or [`DEAD`].
    next: u32,
    epsilons: Epsilons,
}

pub struct OnePass {
    table: Vec<Transition>,
    stride: usize,
    /// Each state's path to the match state, if it has one (by row start / stride).
    matches: Vec<Option<Epsilons>>,
    slots: usize,
    classes: [u8; 256],
    units: Option<UnitClasses>,
}

/// The one-pass DFA of `nfa`, if its pattern is one-pass (and small enough).
pub fn build(nfa: &Nfa) -> Option<OnePass> {
    if nfa.slots > 64 {
        return None;
    }
    let stride = if nfa.wide {
        nfa.unit_classes.len
    } else {
        nfa.byte_classes.len
    };
    let mut builder = Builder {
        nfa,
        stride,
        table: Vec::new(),
        matches: Vec::new(),
        index: vec![DEAD; nfa.states.len()],
        roots: Vec::new(),
        seen: vec![false; nfa.states.len()],
        visited: Vec::new(),
    };
    builder.state(nfa.start)?;
    let mut next = 0;
    while let Some(&root) = builder.roots.get(next) {
        builder.fill(next, root)?;
        next += 1;
    }
    Some(OnePass {
        table: builder.table,
        stride,
        matches: builder.matches,
        slots: nfa.slots,
        classes: nfa.byte_classes.map,
        units: nfa.wide.then(|| nfa.unit_classes.clone()),
    })
}

impl OnePass {
    /// The bytes the tables take.
    pub fn memory(&self) -> usize {
        self.table.capacity() * size_of::<Transition>()
            + self.matches.capacity() * size_of::<Option<Epsilons>>()
            + self.units.as_ref().map_or(0, UnitClasses::memory)
    }
}

struct Builder<'a> {
    nfa: &'a Nfa,
    stride: usize,
    table: Vec<Transition>,
    matches: Vec<Option<Epsilons>>,
    /// Each NFA state's DFA row start, once it has one.
    index: Vec<u32>,
    /// The NFA state each DFA state stands for.
    roots: Vec<StateId>,
    /// NFA states the closure being filled has reached, and the list of them to reset.
    seen: Vec<bool>,
    visited: Vec<StateId>,
}

impl Builder<'_> {
    /// The row start of the DFA state for NFA state `id`, adding it if new.
    fn state(&mut self, id: StateId) -> Option<u32> {
        if self.index[id as usize] != DEAD {
            return Some(self.index[id as usize]);
        }
        let row = self.roots.len() * self.stride;
        if row + self.stride > MAX_ENTRIES {
            return None;
        }
        let row = u32::try_from(row).ok()?;
        self.index[id as usize] = row;
        self.roots.push(id);
        self.matches.push(None);
        self.table.extend(std::iter::repeat_n(
            Transition {
                next: DEAD,
                epsilons: Epsilons::default(),
            },
            self.stride,
        ));
        Some(row)
    }

    /// Fills DFA state `state`'s row from the epsilon closure of `root`, in priority order.
    fn fill(&mut self, state: usize, root: StateId) -> Option<()> {
        for id in self.visited.drain(..) {
            self.seen[id as usize] = false;
        }
        let mut stack = vec![(root, Epsilons::default())];
        let mut matched = false;
        // Whether the match depends on assertions (paths below it then still count).
        let mut conditional = false;
        while let Some((id, epsilons)) = stack.pop() {
            if std::mem::replace(&mut self.seen[id as usize], true) {
                // Two epsilon paths to one state.
                return None;
            }
            self.visited.push(id);
            match &self.nfa.states[id as usize] {
                State::Bytes(transitions) => {
                    if matched {
                        if conditional {
                            // Taken exactly when the match's assertions fail: two paths.
                            return None;
                        }
                        // Below the match in priority: leftmost-first never takes it.
                        continue;
                    }
                    for t in transitions {
                        let next = self.state(t.next)?;
                        let mut last_class = None;
                        for byte in t.start..=t.end {
                            let class = if self.nfa.wide {
                                self.nfa.unit_classes.get(byte)
                            } else {
                                usize::from(self.nfa.byte_classes.map[usize::from(byte)])
                            };
                            if last_class == Some(class) {
                                continue;
                            }
                            last_class = Some(class);
                            let entry = &mut self.table[state * self.stride + class];
                            if entry.next != DEAD {
                                return None;
                            }
                            *entry = Transition { next, epsilons };
                        }
                    }
                }
                State::Look { look, next } => {
                    let mut epsilons = epsilons;
                    epsilons.looks.insert(*look);
                    stack.push((*next, epsilons));
                }
                State::Union(alternates) => {
                    stack.extend(alternates.iter().rev().map(|&a| (a, epsilons)));
                }
                State::Capture { slot, next } => {
                    let mut epsilons = epsilons;
                    if (*slot as usize) < self.nfa.slots {
                        epsilons.slots |= 1_u64 << slot;
                    }
                    stack.push((*next, epsilons));
                }
                State::Clear { first, last, next } => {
                    let mut epsilons = epsilons;
                    for slot in *first..=*last {
                        if (slot as usize) < self.nfa.slots {
                            epsilons.clears |= 1_u64 << slot;
                            epsilons.slots &= !(1_u64 << slot);
                        }
                    }
                    stack.push((*next, epsilons));
                }
                State::Match => {
                    if matched {
                        return None;
                    }
                    matched = true;
                    conditional = !epsilons.looks.is_empty();
                    self.matches[state] = Some(epsilons);
                }
                State::Fail => {}
            }
        }
        Some(())
    }
}

impl OnePass {
    /// Places the groups of the match that starts at `start` and ends by `end` (assertions see
    /// all of `haystack`) in `slots`; whether there is one.
    pub fn search<U: Unit>(
        &self,
        haystack: &[U],
        start: usize,
        end: usize,
        slots: &mut [usize],
    ) -> bool {
        let mut current = [crate::pikevm::NONE; 64];
        let current = &mut current[..self.slots];
        let mut state = 0_usize;
        let mut at = start;
        let mut found = false;
        loop {
            if let Some(epsilons) = self.matches[state / self.stride]
                && epsilons.hold(haystack, at)
            {
                let n = slots.len().min(current.len());
                slots[..n].copy_from_slice(&current[..n]);
                epsilons.save(slots, at);
                found = true;
            }
            if at >= end {
                break;
            }
            let unit = haystack[at].get();
            let class = match &self.units {
                Some(units) if U::WIDE => units.get(unit),
                _ => usize::from(self.classes[usize::from(unit)]),
            };
            let t = self.table[state + class];
            if t.next == DEAD || !t.epsilons.hold(haystack, at) {
                break;
            }
            t.epsilons.save(current, at);
            state = t.next as usize;
            at += 1;
        }
        found
    }
}
