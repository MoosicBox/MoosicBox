//! A buffer to read into that tracks how much of it is filled and initialized.

use std::{fmt, mem::MaybeUninit};

/// A wrapper around a byte buffer that is incrementally filled and initialized.
///
/// The buffer has three regions: filled (data read so far), initialized but unfilled, and
/// uninitialized. Mirrors `tokio::io::ReadBuf`.
pub struct ReadBuf<'a> {
    buf: &'a mut [MaybeUninit<u8>],
    filled: usize,
    initialized: usize,
}

impl<'a> ReadBuf<'a> {
    /// A new `ReadBuf` over a fully initialized buffer.
    #[must_use]
    pub fn new(buf: &'a mut [u8]) -> Self {
        let initialized = buf.len();
        // SAFETY: `u8` and `MaybeUninit<u8>` have the same layout, and the bytes stay initialized
        // (`initialized` covers them, and nothing de-initializes initialized bytes).
        let buf = unsafe { &mut *(std::ptr::from_mut::<[u8]>(buf) as *mut [MaybeUninit<u8>]) };
        Self {
            buf,
            filled: 0,
            initialized,
        }
    }

    /// A new `ReadBuf` over a possibly uninitialized buffer.
    #[must_use]
    pub const fn uninit(buf: &'a mut [MaybeUninit<u8>]) -> Self {
        Self {
            buf,
            filled: 0,
            initialized: 0,
        }
    }

    /// The total capacity of the buffer.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// The filled part of the buffer.
    #[must_use]
    pub fn filled(&self) -> &[u8] {
        // SAFETY: `filled <= initialized`, so these bytes are initialized.
        unsafe { slice_assume_init(&self.buf[..self.filled]) }
    }

    /// The filled part of the buffer, mutably.
    #[must_use]
    pub fn filled_mut(&mut self) -> &mut [u8] {
        // SAFETY: `filled <= initialized`, so these bytes are initialized.
        unsafe { slice_assume_init_mut(&mut self.buf[..self.filled]) }
    }

    /// A new `ReadBuf` over the unfilled part of this one, at most `n` bytes long.
    #[must_use]
    pub fn take(&mut self, n: usize) -> ReadBuf<'_> {
        let max = n.min(self.remaining());
        let initialized = self.initialized.saturating_sub(self.filled).min(max);
        ReadBuf {
            buf: &mut self.buf[self.filled..self.filled + max],
            filled: 0,
            initialized,
        }
    }

    /// The initialized part of the buffer (filled or not).
    #[must_use]
    pub fn initialized(&self) -> &[u8] {
        // SAFETY: the first `initialized` bytes are initialized.
        unsafe { slice_assume_init(&self.buf[..self.initialized]) }
    }

    /// The initialized part of the buffer, mutably.
    #[must_use]
    pub fn initialized_mut(&mut self) -> &mut [u8] {
        // SAFETY: the first `initialized` bytes are initialized.
        unsafe { slice_assume_init_mut(&mut self.buf[..self.initialized]) }
    }

    /// The whole buffer, possibly uninitialized.
    ///
    /// # Safety
    ///
    /// The caller must not de-initialize any initialized byte.
    #[must_use]
    pub const unsafe fn inner_mut(&mut self) -> &mut [MaybeUninit<u8>] {
        self.buf
    }

    /// The unfilled part of the buffer, possibly uninitialized.
    ///
    /// # Safety
    ///
    /// The caller must not de-initialize any initialized byte.
    #[must_use]
    pub unsafe fn unfilled_mut(&mut self) -> &mut [MaybeUninit<u8>] {
        &mut self.buf[self.filled..]
    }

    /// The unfilled part of the buffer, initializing it with zeroes first.
    #[must_use]
    pub fn initialize_unfilled(&mut self) -> &mut [u8] {
        self.initialize_unfilled_to(self.remaining())
    }

    /// The first `n` unfilled bytes, initializing them with zeroes first.
    ///
    /// # Panics
    ///
    /// * If `n` is more than [`Self::remaining`]
    #[must_use]
    pub fn initialize_unfilled_to(&mut self, n: usize) -> &mut [u8] {
        assert!(self.remaining() >= n, "n overflows remaining");
        let end = self.filled + n;
        if self.initialized < end {
            for byte in &mut self.buf[self.initialized..end] {
                byte.write(0);
            }
            self.initialized = end;
        }
        // SAFETY: just initialized up to `end`.
        unsafe { slice_assume_init_mut(&mut self.buf[self.filled..end]) }
    }

    /// The number of bytes left to fill.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.capacity() - self.filled
    }

    /// Clears the filled region (keeping initialization).
    pub const fn clear(&mut self) {
        self.filled = 0;
    }

    /// Marks `n` more bytes as filled.
    ///
    /// # Panics
    ///
    /// * If the filled region would extend past the initialized region
    pub fn advance(&mut self, n: usize) {
        let new = self.filled.checked_add(n).expect("filled overflow");
        self.set_filled(new);
    }

    /// Sets the filled length.
    ///
    /// # Panics
    ///
    /// * If `n` is past the initialized region
    pub fn set_filled(&mut self, n: usize) {
        assert!(
            n <= self.initialized,
            "filled must not become larger than initialized"
        );
        self.filled = n;
    }

    /// Asserts that the first `n` unfilled bytes are initialized.
    ///
    /// # Safety
    ///
    /// The caller must have initialized those bytes.
    pub const unsafe fn assume_init(&mut self, n: usize) {
        let new = self.filled + n;
        if new > self.initialized {
            self.initialized = new;
        }
    }

    /// Appends `buf` to the filled region.
    ///
    /// # Panics
    ///
    /// * If there is not enough room
    pub fn put_slice(&mut self, buf: &[u8]) {
        assert!(
            self.remaining() >= buf.len(),
            "buf.len() must fit in remaining()"
        );
        let end = self.filled + buf.len();
        for (dst, src) in self.buf[self.filled..end].iter_mut().zip(buf) {
            dst.write(*src);
        }
        if self.initialized < end {
            self.initialized = end;
        }
        self.filled = end;
    }
}

impl fmt::Debug for ReadBuf<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadBuf")
            .field("filled", &self.filled)
            .field("initialized", &self.initialized)
            .field("capacity", &self.capacity())
            .finish()
    }
}

/// # Safety
///
/// Every byte of `slice` must be initialized.
const unsafe fn slice_assume_init(slice: &[MaybeUninit<u8>]) -> &[u8] {
    // SAFETY: the caller guarantees initialization; the layouts match.
    unsafe { &*(std::ptr::from_ref::<[MaybeUninit<u8>]>(slice) as *const [u8]) }
}

/// # Safety
///
/// Every byte of `slice` must be initialized.
const unsafe fn slice_assume_init_mut(slice: &mut [MaybeUninit<u8>]) -> &mut [u8] {
    // SAFETY: the caller guarantees initialization; the layouts match.
    unsafe { &mut *(std::ptr::from_mut::<[MaybeUninit<u8>]>(slice) as *mut [u8]) }
}

#[cfg(test)]
mod tests {
    use super::ReadBuf;

    #[test]
    fn put_slice_fills_and_initializes() {
        let mut storage = [0_u8; 8];
        let mut buf = ReadBuf::new(&mut storage);
        buf.put_slice(b"abc");
        assert_eq!(buf.filled(), b"abc");
        assert_eq!(buf.remaining(), 5);
        let mut inner = buf.take(2);
        inner.put_slice(b"de");
        assert_eq!(inner.filled(), b"de");
    }

    #[test]
    fn uninit_initializes_on_demand() {
        let mut storage = [std::mem::MaybeUninit::<u8>::uninit(); 4];
        let mut buf = ReadBuf::uninit(&mut storage);
        assert!(buf.initialized().is_empty());
        buf.initialize_unfilled_to(2).copy_from_slice(b"xy");
        buf.advance(2);
        assert_eq!(buf.filled(), b"xy");
        assert_eq!(buf.initialized().len(), 2);
    }
}
