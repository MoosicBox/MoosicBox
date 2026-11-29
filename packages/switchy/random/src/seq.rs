//! Random choices from slices and iterators, and shuffling.
//!
//! The draws match `rand` 0.8's `seq` module, so a recorded seed picks the same elements.

use crate::{RandomSource, sample::index};

/// Random operations on slices.
pub trait SliceRandom {
    /// The element type.
    type Item;

    /// A uniformly chosen element, or `None` for an empty slice.
    fn choose<R: RandomSource + ?Sized>(&self, rng: &mut R) -> Option<&Self::Item>;

    /// A uniformly chosen element, mutably, or `None` for an empty slice.
    fn choose_mut<R: RandomSource + ?Sized>(&mut self, rng: &mut R) -> Option<&mut Self::Item>;

    /// Shuffles in place (Fisher-Yates, from the end).
    fn shuffle<R: RandomSource + ?Sized>(&mut self, rng: &mut R);
}

impl<T> SliceRandom for [T] {
    type Item = T;

    fn choose<R: RandomSource + ?Sized>(&self, rng: &mut R) -> Option<&T> {
        if self.is_empty() {
            None
        } else {
            Some(&self[index(rng, self.len())])
        }
    }

    fn choose_mut<R: RandomSource + ?Sized>(&mut self, rng: &mut R) -> Option<&mut T> {
        if self.is_empty() {
            None
        } else {
            let at = index(rng, self.len());
            Some(&mut self[at])
        }
    }

    fn shuffle<R: RandomSource + ?Sized>(&mut self, rng: &mut R) {
        for i in (1..self.len()).rev() {
            self.swap(i, index(rng, i + 1));
        }
    }
}

/// Random choice from an iterator.
pub trait IteratorRandom: Iterator + Sized {
    /// A uniformly chosen element, or `None` for an empty iterator.
    ///
    /// An iterator with an exact size hint costs one draw; otherwise reservoir sampling uses the
    /// size hints to skip ahead.
    fn choose<R: RandomSource + ?Sized>(mut self, rng: &mut R) -> Option<Self::Item> {
        let (mut lower, mut upper) = self.size_hint();
        let mut consumed = 0;
        let mut result = None;

        if upper == Some(lower) {
            return if lower == 0 {
                None
            } else {
                self.nth(index(rng, lower))
            };
        }

        loop {
            if lower > 1 {
                let ix = index(rng, lower + consumed);
                let skip = if ix < lower {
                    result = self.nth(ix);
                    lower - (ix + 1)
                } else {
                    lower
                };
                if upper == Some(lower) {
                    return result;
                }
                consumed += lower;
                if skip > 0 {
                    self.nth(skip - 1);
                }
            } else {
                let elem = self.next();
                if elem.is_none() {
                    return result;
                }
                consumed += 1;
                if index(rng, consumed) == 0 {
                    result = elem;
                }
            }

            (lower, upper) = self.size_hint();
        }
    }
}

impl<I: Iterator + Sized> IteratorRandom for I {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Xoshiro256PlusPlus;

    #[test]
    fn choose_and_shuffle_cover_every_element() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(3);
        let items = [1, 2, 3, 4, 5];
        let mut seen = [false; 5];
        for _ in 0..200 {
            seen[*items.choose(&mut rng).unwrap() - 1] = true;
        }
        assert!(seen.iter().all(|&s| s));
        let mut shuffled = items;
        shuffled.shuffle(&mut rng);
        let mut sorted = shuffled;
        sorted.sort_unstable();
        assert_eq!(sorted, items);
        assert!(<[i32]>::choose(&[], &mut rng).is_none());
        assert!(std::iter::empty::<u8>().choose(&mut rng).is_none());
    }

    #[test]
    fn iterator_without_exact_size_still_chooses_each() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(9);
        let mut seen = [false; 6];
        for _ in 0..300 {
            let pick = (0..6).filter(|_| true).choose(&mut rng).unwrap();
            seen[pick] = true;
        }
        assert!(seen.iter().all(|&s| s));
    }
}
