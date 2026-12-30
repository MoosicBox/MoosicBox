//! Sets of numbers kept as ranges: packets received, bytes acknowledged.

use std::collections::BTreeMap;
use std::ops::Range;

/// A set of numbers, as ranges that neither touch nor overlap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    /// The empty set.
    #[must_use]
    pub const fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// Whether the set is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// How many ranges there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// The ranges, ascending.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = Range<u64>> + '_ {
        self.0.iter().map(|(start, end)| *start..*end)
    }

    /// Whether `value` is in the set.
    #[must_use]
    pub fn contains(&self, value: u64) -> bool {
        self.0
            .range(..=value)
            .next_back()
            .is_some_and(|(_, end)| *end > value)
    }

    /// The largest number in the set.
    #[must_use]
    pub fn max(&self) -> Option<u64> {
        self.0.last_key_value().map(|(_, end)| end - 1)
    }

    /// Add `range`. Returns how many of its numbers were not in the set.
    pub fn insert(&mut self, range: Range<u64>) -> u64 {
        if range.is_empty() {
            return 0;
        }
        let (mut start, mut end) = (range.start, range.end);
        let mut known = 0;
        // Those that touch it, from the last on.
        while let Some((&from, &to)) = self.0.range(..=end).next_back() {
            if to < start {
                break;
            }
            known += to.min(range.end).saturating_sub(from.max(range.start));
            start = start.min(from);
            end = end.max(to);
            self.0.remove(&from);
        }
        self.0.insert(start, end);
        range.end - range.start - known
    }

    /// Remove `range`.
    pub fn remove(&mut self, range: Range<u64>) {
        if range.is_empty() {
            return;
        }
        while let Some((&from, &to)) = self.0.range(..range.end).next_back() {
            if to <= range.start {
                break;
            }
            self.0.remove(&from);
            if to > range.end {
                self.0.insert(range.end, to);
            }
            if from < range.start {
                self.0.insert(from, range.start);
            }
        }
    }

    /// Take the lowest range out of the set.
    pub fn pop_first(&mut self) -> Option<Range<u64>> {
        self.0.pop_first().map(|(start, end)| start..end)
    }

    /// The lowest range.
    #[must_use]
    pub fn first(&self) -> Option<Range<u64>> {
        self.iter().next()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::Ranges;

    /// Against a plain set, for every small range in a fixed scramble.
    #[test]
    fn it_is_the_set_it_stands_for() {
        let mut ranges = Ranges::default();
        let mut set = BTreeSet::new();
        let mut state = 7_u64;
        for _ in 0..5000 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let start = state >> 40 & 63;
            let range = start..start + (state >> 50 & 7);
            if state >> 60 & 1 == 0 {
                let new = range.clone().filter(|value| set.insert(*value)).count();
                assert_eq!(ranges.insert(range), new as u64);
            } else {
                set.retain(|value| !range.contains(value));
                ranges.remove(range);
            }
            assert!(ranges.iter().flatten().eq(set.iter().copied()));
            assert_eq!(ranges.max(), set.last().copied());
            let apart: Vec<_> = ranges.iter().collect();
            assert!(apart.windows(2).all(|pair| pair[0].end < pair[1].start));
            assert!((0..72).all(|value| ranges.contains(value) == set.contains(&value)));
        }
    }
}
