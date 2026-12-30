//! Finding frames in an elementary stream.

use crate::{DtsError, core::CoreHeader, core::SYNC as CORE_SYNC, exss};

/// Bytes after a frame that tell whether an extension substream belongs to it.
const LOOKAHEAD: usize = 16;

/// Cuts an elementary stream into frames: core frames with the extension substreams that follow
/// them, or extension substreams alone.
#[derive(Debug, Clone, Default)]
pub struct Splitter {
    buffer: Vec<u8>,
    start: usize,
    skipped: u64,
}

impl Splitter {
    /// Creates a splitter.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buffer: Vec::new(),
            start: 0,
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

    /// Bytes that belonged to no frame so far.
    #[must_use]
    pub const fn skipped(&self) -> u64 {
        self.skipped
    }

    /// The next complete frame, or `None` until more data arrives. At the `end` of the stream
    /// the last frame no longer waits for what follows it.
    pub fn next_frame(&mut self, end: bool) -> Option<&[u8]> {
        loop {
            match frame_size(&self.buffer[self.start..], end) {
                Ok(Some(size)) => {
                    let frame = self.start..self.start + size;
                    self.start = frame.end;
                    return Some(&self.buffer[frame]);
                }
                Ok(None) => return None,
                Err(_) => {
                    let rest = &self.buffer[self.start..];
                    let next = rest
                        .windows(4)
                        .skip(1)
                        .position(|word| {
                            word == CORE_SYNC.to_be_bytes() || word == exss::SYNC.to_be_bytes()
                        })
                        .map_or_else(
                            // The last three bytes can start a sync word.
                            || {
                                if end {
                                    rest.len()
                                } else {
                                    rest.len().saturating_sub(3).max(1)
                                }
                            },
                            |position| position + 1,
                        );
                    self.start += next;
                    self.skipped += next as u64;
                }
            }
        }
    }
}

/// The size of the frame at the start of `data`, or `None` if more data has to tell.
pub fn frame_size(data: &[u8], end: bool) -> Result<Option<usize>, DtsError> {
    if data.is_empty() {
        return Ok(None);
    }
    if data.len() < LOOKAHEAD && !end {
        return Ok(None);
    }
    let mut size = if data.starts_with(&CORE_SYNC.to_be_bytes()) {
        CoreHeader::parse(data)?.size
    } else {
        0
    };
    let mut last_index = None;
    loop {
        // Extension substreams are aligned to four bytes.
        let next = size.next_multiple_of(4);
        if data.len() < next + LOOKAHEAD && !end {
            return Ok(None);
        }
        let Some(rest) = data.get(next..) else { break };
        match exss::Sizes::parse(rest) {
            Ok(sizes) if last_index.is_none_or(|last| sizes.index > last) => {
                last_index = Some(sizes.index);
                size = next + sizes.frame;
            }
            Err(error) if size == 0 => return Err(error),
            _ => break,
        }
    }
    if size <= data.len() {
        Ok(Some(size))
    } else if end {
        Err(DtsError::Truncated)
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    /// The header of a 96 byte core frame with 512 samples, padded to its size.
    pub fn core_frame() -> Vec<u8> {
        // Sync, normal frame, no check, 16 blocks, 96 bytes, stereo, 48 kHz.
        let mut frame = vec![0x7f, 0xfe, 0x80, 0x01, 0xfc, 0x3c, 0x05, 0xf0, 0xb4, 0x00];
        frame.resize(96, 0);
        frame
    }

    fn substream(index: u8) -> Vec<u8> {
        // A 12 byte header in a 32 byte substream.
        let word = u32::from(index) << 30 | 11 << 21 | 31 << 5;
        let mut data = vec![0x64, 0x58, 0x20, 0x25, 0];
        data.extend(word.to_be_bytes());
        data.resize(32, 0xaa);
        data
    }

    #[test]
    fn joins_a_core_frame_with_its_substreams() {
        let mut stream = b"noise".to_vec();
        for _ in 0..2 {
            stream.extend(core_frame());
            stream.extend(substream(0));
            stream.extend(substream(1));
        }
        let mut splitter = Splitter::new();
        let mut sizes = Vec::new();
        for chunk in stream.chunks(7) {
            splitter.push(chunk);
            while let Some(frame) = splitter.next_frame(false) {
                sizes.push(frame.len());
            }
        }
        assert_eq!(sizes, [160]);
        assert_eq!(splitter.next_frame(true).map(<[u8]>::len), Some(160));
        assert_eq!(splitter.next_frame(true), None);
        assert_eq!(splitter.skipped(), 5);
    }

    #[test]
    fn splits_substreams_without_a_core() {
        let mut splitter = Splitter::new();
        splitter.push(&[substream(0), substream(0)].concat());
        assert_eq!(splitter.next_frame(true).map(<[u8]>::len), Some(32));
        assert_eq!(splitter.next_frame(true).map(<[u8]>::len), Some(32));
        assert_eq!(splitter.next_frame(true), None);
    }

    #[test]
    fn drops_a_frame_the_stream_cuts_off() {
        let mut splitter = Splitter::new();
        splitter.push(&core_frame()[..90]);
        assert_eq!(splitter.next_frame(false), None);
        assert_eq!(splitter.next_frame(true), None);
        assert_eq!(splitter.skipped(), 90);
    }
}
