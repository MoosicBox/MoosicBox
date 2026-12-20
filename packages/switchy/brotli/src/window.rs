//! The sliding window: the most recent output, which back-references copy from. It
//! grows with the output up to the stream's window size, then wraps.

#[derive(Debug, Clone, Default)]
pub struct Window {
    buf: Vec<u8>,
    /// Bytes written so far.
    pos: u64,
    /// Bytes handed to the caller so far (the rest are only in `buf`).
    flushed: u64,
    /// The ring size once grown: `1 << WBITS`.
    max: usize,
}

/// The most bytes written between room checks (less for smaller windows).
const CHUNK: usize = 1 << 15;

impl Window {
    pub const fn new(max: usize) -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
            flushed: 0,
            max,
        }
    }

    pub const fn total(&self) -> u64 {
        self.pos
    }

    /// The most bytes one [`Window::room`] call may ask for.
    pub const fn chunk(&self) -> usize {
        if self.max < CHUNK { self.max } else { CHUNK }
    }

    /// Make room for `n` (at most [`Window::chunk`]) more bytes: grow while the window is below its
    /// full size, and hand unflushed bytes to `out` before the ring would overwrite them.
    #[inline]
    pub fn room(&mut self, n: usize, out: &mut Vec<u8>) {
        debug_assert!(n <= self.chunk());
        if self.buf.len() < self.max {
            #[allow(clippy::cast_possible_truncation)]
            let need = self.pos as usize + n;
            if need > self.buf.len() {
                let size = need.next_power_of_two().clamp(1024, self.max);
                self.buf.resize(size, 0);
            }
        }
        if self.pos + n as u64 - self.flushed > self.buf.len() as u64 {
            self.flush(out);
        }
    }

    /// Hand the bytes written since the last flush to `out`.
    pub fn flush(&mut self, out: &mut Vec<u8>) {
        while self.flushed < self.pos {
            let i = self.index(self.flushed);
            #[allow(clippy::cast_possible_truncation)]
            let n = ((self.pos - self.flushed) as usize).min(self.buf.len() - i);
            out.extend_from_slice(&self.buf[i..i + n]);
            self.flushed += n as u64;
        }
    }

    #[inline]
    const fn index(&self, pos: u64) -> usize {
        #[allow(clippy::cast_possible_truncation)]
        let pos = pos as usize;
        pos & (self.buf.len() - 1)
    }

    /// The byte `back` (1 or more) positions before the end, or 0 before the start.
    #[inline]
    pub fn back(&self, back: usize) -> u8 {
        if (back as u64) > self.pos {
            0
        } else {
            self.buf[self.index(self.pos - back as u64)]
        }
    }

    /// Append one byte; [`Window::room`] must have been made for it.
    #[inline]
    pub fn push(&mut self, byte: u8) {
        let i = self.index(self.pos);
        self.buf[i] = byte;
        self.pos += 1;
    }

    /// Append `bytes`.
    pub fn write(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        for chunk in bytes.chunks(self.chunk()) {
            self.room(chunk.len(), out);
            let mut rest = chunk;
            while !rest.is_empty() {
                let i = self.index(self.pos);
                let n = rest.len().min(self.buf.len() - i);
                self.buf[i..i + n].copy_from_slice(&rest[..n]);
                self.pos += n as u64;
                rest = &rest[n..];
            }
        }
    }

    /// Copy `length` bytes from `distance` back (at most the bytes written and the window
    /// size), byte by byte in effect, so overlapping copies repeat.
    pub fn copy(&mut self, distance: usize, length: usize, out: &mut Vec<u8>) {
        let chunk = self.chunk();
        let mut remaining = length;
        while remaining > 0 {
            let n = remaining.min(chunk);
            self.room(n, out);
            let size = self.buf.len();
            let s = self.index(self.pos - distance as u64);
            let d = self.index(self.pos);
            if s + n <= size && d + n <= size {
                if distance >= n {
                    self.buf.copy_within(s..s + n, d);
                } else {
                    // Overlapping: each byte may be one this copy wrote.
                    for k in 0..n {
                        self.buf[d + k] = self.buf[s + k];
                    }
                }
            } else {
                let mask = size - 1;
                for k in 0..n {
                    self.buf[(d + k) & mask] = self.buf[(s + k) & mask];
                }
            }
            self.pos += n as u64;
            remaining -= n;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive(history: &[u8], distance: usize, length: usize) -> Vec<u8> {
        let mut all = history.to_vec();
        for _ in 0..length {
            all.push(all[all.len() - distance]);
        }
        all[history.len()..].to_vec()
    }

    #[test]
    fn copies_match_byte_by_byte_semantics_across_wraps() {
        let history: Vec<u8> = (0..5000_u32).map(|i| (i * 7 % 251) as u8).collect();
        for distance in [1, 2, 3, 7, 63, 64, 65, 200, 1000, 4000] {
            for length in [1, 2, 5, 64, 300, 3000, 9000] {
                let mut window = Window::new(4096);
                let mut out = Vec::new();
                window.write(&history[..1000], &mut out);
                window.write(&history[1000..], &mut out);
                window.flush(&mut out);
                assert_eq!(out, history);
                let mut copied = Vec::new();
                window.copy(distance, length, &mut copied);
                window.flush(&mut copied);
                assert_eq!(
                    copied,
                    naive(&history, distance, length),
                    "{distance} {length}"
                );
                // The window still holds the latest bytes.
                let all = [history.clone(), copied].concat();
                for back in [1, 2, 100, 4096] {
                    assert_eq!(window.back(back), all[all.len() - back]);
                }
            }
        }
    }
}
