//! A bounded backtracker: places capture groups in a short span faster than the NFA simulation,
//! with the same answer.
//!
//! It explores paths depth first in priority order (the order a backtracking engine tries them,
//! which is the order the NFA simulation ranks threads by), so the first path to reach the match
//! state is the leftmost-first match. Each (state, position) pair is explored at most once: a
//! pair reached again comes by a lower-priority path that can only do what the first did, which
//! did not lead to a match. That bounds the work by states times positions, and the memory to a
//! bit for each, which is why spans are limited to what [`MAX_VISITED`] bits allow.

use crate::look;
use crate::nfa::{Nfa, State, StateId};
use crate::pikevm::NONE;
use crate::unit::Unit;

/// The most (state, position) pairs one search may track.
const MAX_VISITED: usize = 256 * 1024 * 8;

#[derive(Clone, Copy, Debug)]
enum Frame {
    Explore { id: StateId, at: usize },
    Restore { slot: usize, value: usize },
}

/// Reusable memory for searches with one NFA.
#[derive(Clone, Debug, Default)]
pub struct Cache {
    visited: Vec<u64>,
    stack: Vec<Frame>,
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
        self.visited.capacity() * 8 + self.stack.capacity() * size_of::<Frame>()
    }
}

/// Whether a search of `start..=end` is small enough to backtrack.
pub const fn fits(nfa: &Nfa, start: usize, end: usize) -> bool {
    nfa.states.len().saturating_mul(end - start + 1) <= MAX_VISITED
}

/// Searches for a match starting exactly at `start` and ending by `end` (assertions see all of
/// `haystack`), filling `slots`; whether there is one. The span must [`fits`].
pub fn search_anchored<U: Unit>(
    nfa: &Nfa,
    cache: &mut Cache,
    haystack: &[U],
    start: usize,
    end: usize,
    slots: &mut [usize],
) -> bool {
    let width = end - start + 1;
    let words = (nfa.states.len() * width).div_ceil(64);
    cache.visited.clear();
    cache.visited.resize(words, 0);
    cache.stack.clear();
    cache.stack.push(Frame::Explore {
        id: nfa.start,
        at: start,
    });
    while let Some(frame) = cache.stack.pop() {
        let (mut id, mut at) = match frame {
            Frame::Restore { slot, value } => {
                slots[slot] = value;
                continue;
            }
            Frame::Explore { id, at } => (id, at),
        };
        loop {
            let bit = id as usize * width + (at - start);
            let word = &mut cache.visited[bit / 64];
            if *word & (1 << (bit % 64)) != 0 {
                break;
            }
            *word |= 1 << (bit % 64);
            match &nfa.states[id as usize] {
                State::Match => return true,
                State::Fail => break,
                State::Bytes(transitions) => {
                    let Some(next) = haystack
                        .get(at)
                        .filter(|_| at < end)
                        .and_then(|&unit| crate::nfa::step(transitions, unit.get()))
                    else {
                        break;
                    };
                    id = next.next;
                    at += 1;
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
                    cache
                        .stack
                        .extend(rest.iter().rev().map(|&id| Frame::Explore { id, at }));
                    id = first;
                }
                State::Capture { slot, next } => {
                    let slot = *slot as usize;
                    if slot < slots.len() {
                        cache.stack.push(Frame::Restore {
                            slot,
                            value: slots[slot],
                        });
                        slots[slot] = at;
                    }
                    id = *next;
                }
                State::Clear { first, last, next } => {
                    for slot in *first as usize..=*last as usize {
                        if slot < slots.len() && slots[slot] != NONE {
                            cache.stack.push(Frame::Restore {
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
    false
}
