//! Variable-length integers (RFC 9000 section 16) and the reader the rest is decoded with.

/// The largest value a variable-length integer holds.
pub const MAX: u64 = (1 << 62) - 1;

/// The input ended early, or holds a value that is not allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("malformed")]
pub struct Malformed;

/// The bytes `value` takes.
///
/// # Panics
///
/// * If `value` is more than [`MAX`]
#[must_use]
pub const fn size(value: u64) -> usize {
    match value {
        0..=0x3f => 1,
        0x40..=0x3fff => 2,
        0x4000..=0x3fff_ffff => 4,
        _ => {
            assert!(value <= MAX, "too large for a variable-length integer");
            8
        }
    }
}

/// Append `value` in its shortest form.
///
/// # Panics
///
/// * If `value` is more than [`MAX`]
pub fn put(out: &mut Vec<u8>, value: u64) {
    let bytes = value.to_be_bytes();
    let size = size(value);
    let start = out.len();
    out.extend_from_slice(&bytes[8 - size..]);
    // (The two highest bits say how long it is: 0, 1, 2 or 3.)
    #[allow(clippy::cast_possible_truncation)]
    let length = size.trailing_zeros() as u8;
    out[start] |= length << 6;
}

/// Append `bytes` after their length.
pub fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// Reads fields off the front of a buffer.
#[derive(Debug, Clone, Copy)]
pub struct Reader<'a> {
    whole: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    /// A reader at the start of `bytes`.
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self {
            whole: bytes,
            at: 0,
        }
    }

    /// How many bytes were read.
    #[must_use]
    pub const fn position(&self) -> usize {
        self.at
    }

    /// How many bytes are left.
    #[must_use]
    pub const fn left(&self) -> usize {
        self.whole.len() - self.at
    }

    /// Whether nothing is left.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.left() == 0
    }

    /// The next `count` bytes.
    ///
    /// # Errors
    ///
    /// * If there are fewer
    pub fn take(&mut self, count: usize) -> Result<&'a [u8], Malformed> {
        let end = self.at.checked_add(count).ok_or(Malformed)?;
        let bytes = self.whole.get(self.at..end).ok_or(Malformed)?;
        self.at = end;
        Ok(bytes)
    }

    /// All that is left.
    pub fn rest(&mut self) -> &'a [u8] {
        let bytes = &self.whole[self.at..];
        self.at = self.whole.len();
        bytes
    }

    /// The next byte.
    ///
    /// # Errors
    ///
    /// * If there is none
    pub fn u8(&mut self) -> Result<u8, Malformed> {
        Ok(self.take(1)?[0])
    }

    /// The next four bytes, as a big-endian number.
    ///
    /// # Errors
    ///
    /// * If there are fewer
    pub fn u32(&mut self) -> Result<u32, Malformed> {
        let bytes = self.take(4)?.try_into().map_err(|_| Malformed)?;
        Ok(u32::from_be_bytes(bytes))
    }

    /// The next variable-length integer.
    ///
    /// # Errors
    ///
    /// * If it is cut off
    pub fn varint(&mut self) -> Result<u64, Malformed> {
        let first = self.u8()?;
        let more = self.take((1 << (first >> 6)) - 1)?;
        Ok(more.iter().fold(u64::from(first & 0x3f), |value, byte| {
            value << 8 | u64::from(*byte)
        }))
    }

    /// The next variable-length integer, as a length in memory.
    ///
    /// # Errors
    ///
    /// * If it is cut off, or more than an address space holds
    pub fn length(&mut self) -> Result<usize, Malformed> {
        usize::try_from(self.varint()?).map_err(|_| Malformed)
    }

    /// The bytes after their length.
    ///
    /// # Errors
    ///
    /// * If they are cut off
    pub fn bytes(&mut self) -> Result<&'a [u8], Malformed> {
        let length = self.length()?;
        self.take(length)
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX, Malformed, Reader, put, size};

    /// RFC 9000 appendix A.1.
    #[test]
    fn the_examples_of_the_rfc() {
        for (bytes, value) in [
            (
                &[0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c][..],
                151_288_809_941_952_652,
            ),
            (&[0x9d, 0x7f, 0x3e, 0x7d], 494_878_333),
            (&[0x7b, 0xbd], 15_293),
            (&[0x25], 37),
        ] {
            assert_eq!(Reader::new(bytes).varint(), Ok(value));
            let mut out = Vec::new();
            put(&mut out, value);
            assert_eq!(out, bytes);
            assert_eq!(size(value), bytes.len());
        }
        // (A longer form than needed reads as well.)
        assert_eq!(Reader::new(&[0x40, 0x25]).varint(), Ok(37));
    }

    #[test]
    fn every_length_ends_where_it_should() {
        for value in [0, 63, 64, 16_383, 16_384, (1 << 30) - 1, 1 << 30, MAX] {
            let mut out = Vec::new();
            put(&mut out, value);
            let mut reader = Reader::new(&out);
            assert_eq!(reader.varint(), Ok(value));
            assert!(reader.is_empty());
            assert_eq!(Reader::new(&out[..out.len() - 1]).varint(), Err(Malformed));
        }
    }
}
