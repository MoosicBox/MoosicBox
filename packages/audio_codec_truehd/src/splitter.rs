//! Finding access units in an elementary stream.

use crate::{
    TrueHdError,
    sync::{MajorSync, Unit, has_major_sync, unit_size},
};

/// The bytes that tell whether a unit has a major sync.
const LOOKAHEAD: usize = 8;

/// Cuts an elementary stream into access units, starting with one that can be decoded.
#[derive(Debug, Clone, Default)]
pub struct Splitter {
    buffer: Vec<u8>,
    start: usize,
    /// The stream's description while in step with it.
    sync: Option<MajorSync>,
    skipped: u64,
}

impl Splitter {
    /// Creates a splitter.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buffer: Vec::new(),
            start: 0,
            sync: None,
            skipped: 0,
        }
    }

    /// Adds data from the stream.
    pub fn push(&mut self, data: &[u8]) {
        self.buffer.drain(..self.start);
        self.start = 0;
        self.buffer.extend_from_slice(data);
    }

    /// Forgets the buffered data, as after a seek.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Bytes that belonged to no access unit so far.
    #[must_use]
    pub const fn skipped(&self) -> u64 {
        self.skipped
    }

    /// The next complete access unit, or `None` until more data arrives.
    pub fn next_unit(&mut self) -> Option<&[u8]> {
        loop {
            let rest = &self.buffer[self.start..];
            if rest.len() < LOOKAHEAD {
                return None;
            }
            let unit = if self.sync.is_some() || has_major_sync(rest) {
                unit_size(rest)
                    .and_then(|size| Unit::parse(rest, self.sync.as_ref()).map(|unit| (size, unit)))
            } else {
                Err(TrueHdError::Invalid("start"))
            };
            match unit {
                Ok((size, unit)) => {
                    self.sync = unit.sync.or(self.sync);
                    let unit = self.start..self.start + size;
                    self.start = unit.end;
                    return Some(&self.buffer[unit]);
                }
                Err(TrueHdError::Truncated) => return None,
                Err(_) => {
                    self.sync = None;
                    let next = (1..=rest.len() - LOOKAHEAD)
                        .find(|&next| has_major_sync(&rest[next..]))
                        .unwrap_or(rest.len() - LOOKAHEAD + 1);
                    self.start += next;
                    self.skipped += next as u64;
                }
            }
        }
    }
}
