//! The bytes of one direction of a stream (or of the handshake), at either end.

use std::collections::VecDeque;
use std::ops::Range;

use crate::ranges::Ranges;

/// Ranges of bytes that may wait for one before them. Each stands for a lost packet: a peer that
/// makes more holes than this does it on purpose.
const MAX_PIECES: usize = 4096;

/// What was written and is not acknowledged yet.
#[derive(Debug, Default)]
pub struct Sending {
    bytes: VecDeque<u8>,
    /// The offset of the first of `bytes`.
    start: u64,
    /// The offset of the first byte that was never sent.
    unsent: u64,
    /// What was sent and lost.
    lost: Ranges,
    /// What was acknowledged after `start`.
    acked: Ranges,
}

impl Sending {
    /// Nothing written.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: VecDeque::new(),
            start: 0,
            unsent: 0,
            lost: Ranges::new(),
            acked: Ranges::new(),
        }
    }

    /// Add bytes to send.
    pub fn write(&mut self, bytes: &[u8]) {
        self.bytes.extend(bytes);
    }

    /// The offset after the last byte written.
    #[must_use]
    pub fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }

    /// How many bytes are kept.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether all that was written was acknowledged.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Whether there is something to send.
    #[must_use]
    pub fn has_more(&self) -> bool {
        !self.lost.is_empty() || self.unsent < self.end()
    }

    /// Where the next bytes to send start.
    #[must_use]
    pub fn next_offset(&self) -> u64 {
        self.lost.first().map_or(self.unsent, |range| range.start)
    }

    /// Take the next bytes to send, at most `room`: what was lost, then what is new.
    pub fn take(&mut self, room: usize) -> Range<u64> {
        let room = room as u64;
        if let Some(lost) = self.lost.first() {
            let range = lost.start..lost.end.min(lost.start + room);
            self.lost.remove(range.clone());
            return range;
        }
        let range = self.unsent..self.end().min(self.unsent + room);
        self.unsent = range.end;
        range
    }

    /// Append the bytes of `range` to `out`.
    pub fn copy(&self, range: Range<u64>, out: &mut Vec<u8>) {
        let from = usize::try_from(range.start - self.start).expect("kept in memory");
        let to = usize::try_from(range.end - self.start).expect("kept in memory");
        let (first, second) = self.bytes.as_slices();
        let split = first.len();
        if from < split {
            out.extend_from_slice(&first[from..to.min(split)]);
        }
        if to > split {
            out.extend_from_slice(&second[from.max(split) - split..to - split]);
        }
    }

    /// `range` arrived. Returns how many bytes no longer have to be kept.
    pub fn acked(&mut self, range: Range<u64>) -> usize {
        let range = range.start.max(self.start)..range.end.max(self.start);
        self.lost.remove(range.clone());
        self.acked.insert(range);
        let Some(first) = self.acked.first().filter(|first| first.start == self.start) else {
            return 0;
        };
        self.acked.pop_first();
        let count = usize::try_from(first.end - self.start).expect("kept in memory");
        self.bytes.drain(..count);
        self.start = first.end;
        if self.bytes.is_empty() && self.bytes.capacity() > 64 * 1024 {
            self.bytes = VecDeque::new();
        }
        count
    }

    /// `range` has to be sent again, as far as it did not arrive by other means.
    pub fn lost(&mut self, range: Range<u64>) {
        let range = range.start.max(self.start)..range.end.max(self.start);
        self.lost.insert(range.clone());
        for acked in self.acked.iter() {
            if acked.start < range.end && acked.end > range.start {
                self.lost.remove(acked);
            }
        }
    }

    /// Send everything that is not acknowledged once more.
    pub fn restart(&mut self) {
        self.lost(self.start..self.unsent);
    }

    /// Forget everything. Returns how many bytes were kept.
    pub fn clear(&mut self) -> usize {
        let count = self.bytes.len();
        self.start = self.end();
        self.unsent = self.start;
        self.bytes = VecDeque::new();
        self.lost = Ranges::default();
        self.acked = Ranges::default();
        count
    }
}

/// What was received and is not read yet.
#[derive(Debug, Default)]
pub struct Receiving {
    /// Everything from `start` on, with holes.
    bytes: VecDeque<u8>,
    start: u64,
    /// What of it is there.
    present: Ranges,
}

/// There are more holes than are kept track of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooManyPieces;

impl Receiving {
    /// The offset of the next byte to read.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.start
    }

    /// Whether there is something to read.
    #[must_use]
    pub fn is_readable(&self) -> bool {
        self.ready() > 0
    }

    /// How many bytes can be read now.
    #[must_use]
    pub fn ready(&self) -> usize {
        self.present
            .first()
            .filter(|first| first.start == self.start)
            .map_or(0, |first| {
                usize::try_from(first.end - self.start).expect("kept in memory")
            })
    }

    /// Put `data` where it belongs. (Whoever calls limits how far that may be.)
    ///
    /// # Errors
    ///
    /// * If there are too many holes
    pub fn insert(&mut self, offset: u64, data: &[u8]) -> Result<(), TooManyPieces> {
        let known = usize::try_from(self.start.saturating_sub(offset)).unwrap_or(usize::MAX);
        let Some(data) = data.get(known..).filter(|data| !data.is_empty()) else {
            return Ok(());
        };
        let offset = offset.max(self.start);
        let at = usize::try_from(offset - self.start).expect("fits in memory");
        let length = self.bytes.len();
        if at >= length {
            self.bytes.resize(at, 0);
            self.bytes.extend(data);
        } else {
            let (inside, after) = data.split_at(data.len().min(length - at));
            let (first, second) = self.bytes.as_mut_slices();
            let split = first.len();
            let in_first = inside.len().min(split.saturating_sub(at));
            first[at.min(split)..][..in_first].copy_from_slice(&inside[..in_first]);
            let rest = &inside[in_first..];
            if !rest.is_empty() {
                second[at.max(split) - split..][..rest.len()].copy_from_slice(rest);
            }
            self.bytes.extend(after);
        }
        self.present.insert(offset..offset + data.len() as u64);
        if self.present.len() > MAX_PIECES {
            return Err(TooManyPieces);
        }
        Ok(())
    }

    /// Move the next bytes to `out`, as many as are there and fit. Returns how many.
    pub fn read(&mut self, out: &mut [u8]) -> usize {
        let count = self.ready().min(out.len());
        let (first, second) = self.bytes.as_slices();
        let in_first = count.min(first.len());
        out[..in_first].copy_from_slice(&first[..in_first]);
        out[in_first..count].copy_from_slice(&second[..count - in_first]);
        self.bytes.drain(..count);
        let from = self.start;
        self.start += count as u64;
        self.present.remove(from..self.start);
        if self.bytes.is_empty() && self.bytes.capacity() > 64 * 1024 {
            self.bytes = VecDeque::new();
        }
        count
    }

    /// Forget everything.
    pub fn clear(&mut self) {
        self.bytes = VecDeque::new();
        self.present = Ranges::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scramble(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *state >> 33
    }

    #[allow(clippy::cast_possible_truncation)]
    fn byte(at: u64) -> u8 {
        (at.wrapping_mul(31) >> 3) as u8
    }

    /// Bytes written get to the other side whole, whatever is lost, doubled or late.
    #[test]
    fn everything_arrives_in_order() {
        const LENGTH: u64 = 200_000;
        let mut state = 5;
        let (mut sending, mut receiving) = (Sending::default(), Receiving::default());
        let mut flying: Vec<(Range<u64>, Vec<u8>)> = Vec::new();
        let mut written = 0;
        let mut read = 0;
        while !(written == LENGTH && sending.is_empty()) {
            let more = (written + scramble(&mut state) % 3000).min(LENGTH);
            if sending.len() < 20_000 {
                sending.write(&(written..more).map(byte).collect::<Vec<_>>());
                written = more;
            }
            for _ in 0..scramble(&mut state) % 5 {
                if sending.has_more() {
                    let offset = sending.next_offset();
                    let room = 1 + usize::try_from(scramble(&mut state) % 1400).unwrap();
                    let range = sending.take(room);
                    assert_eq!(range.start, offset);
                    let mut bytes = Vec::new();
                    sending.copy(range.clone(), &mut bytes);
                    flying.push((range, bytes));
                }
            }
            for _ in 0..scramble(&mut state) % 5 {
                if flying.is_empty() {
                    break;
                }
                let pick = usize::try_from(scramble(&mut state)).unwrap() % flying.len();
                let (range, bytes) = flying.swap_remove(pick);
                match scramble(&mut state) % 4 {
                    0 => sending.lost(range),
                    1 => {
                        // Told lost, though it arrives.
                        sending.lost(range.clone());
                        receiving.insert(range.start, &bytes).unwrap();
                        sending.acked(range);
                    }
                    _ => {
                        receiving.insert(range.start, &bytes).unwrap();
                        sending.acked(range);
                    }
                }
            }
            let mut out = vec![0; usize::try_from(scramble(&mut state) % 2500).unwrap()];
            let count = receiving.read(&mut out);
            for got in &out[..count] {
                assert_eq!(*got, byte(read));
                read += 1;
            }
        }
        let mut out = vec![0; 100_000];
        let count = receiving.read(&mut out);
        assert!(
            out[..count]
                .iter()
                .zip(read..)
                .all(|(got, at)| *got == byte(at))
        );
        assert_eq!(read + count as u64, LENGTH);
        assert!(!receiving.is_readable() && !sending.has_more());
    }

    #[test]
    fn holes_are_limited() {
        let mut receiving = Receiving::default();
        let refused = (0..10_000).find(|at| receiving.insert(at * 2 + 1, b"x").is_err());
        assert_eq!(refused, Some(MAX_PIECES as u64));
    }
}
