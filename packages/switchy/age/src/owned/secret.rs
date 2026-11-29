//! Secret custody helpers: wiping, constant-time comparison and selection.
//!
//! Wiping uses volatile writes followed by a compiler fence so the stores cannot be elided as
//! dead. It does not reach copies the compiler or allocator made elsewhere (registers, spilled
//! stack temporaries, freed reallocations); callers avoid growing secret `Vec`s for that reason.

use core::sync::atomic::{Ordering, compiler_fence};

/// Overwrite `bytes` with zeros in a way the optimizer must keep.
pub fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` is a valid, aligned, exclusive reference to a `u8`.
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Overwrite `words` with zeros in a way the optimizer must keep.
pub fn wipe_u64(words: &mut [u64]) {
    for word in words.iter_mut() {
        // SAFETY: `word` is a valid, aligned, exclusive reference to a `u64`.
        unsafe { core::ptr::write_volatile(word, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Overwrite `words` with zeros in a way the optimizer must keep.
pub fn wipe_u32(words: &mut [u32]) {
    for word in words.iter_mut() {
        // SAFETY: `word` is a valid, aligned, exclusive reference to a `u32`.
        unsafe { core::ptr::write_volatile(word, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Hide a value from the optimizer so mask arithmetic is not turned back into branches.
#[inline]
pub const fn barrier_u8(value: u8) -> u8 {
    core::hint::black_box(value)
}

/// Hide a value from the optimizer so mask arithmetic is not turned back into branches.
#[inline]
pub const fn barrier_u64(value: u64) -> u64 {
    core::hint::black_box(value)
}

/// Constant-time equality of two byte strings. The running time depends only on the lengths,
/// which are public in every caller (MAC and tag lengths are fixed).
#[must_use]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    ct_is_zero_u8(diff) == 0xff
}

/// `0xff` if `value == 0`, else `0x00`, without branching.
#[must_use]
pub fn ct_is_zero_u8(value: u8) -> u8 {
    let value = u16::from(barrier_u8(value));
    // value - 1 underflows (sets bit 8) only when value is 0.
    let borrow = (value.wrapping_sub(1) >> 8) & 1;
    #[allow(clippy::cast_possible_truncation)] // borrow is 0 or 1
    0_u8.wrapping_sub(borrow as u8)
}

/// `u64::MAX` if `value == 0`, else 0, without branching.
#[must_use]
pub const fn ct_is_zero_u64(value: u64) -> u64 {
    let value = barrier_u64(value);
    // The top bit of (value | -value) is set exactly when value != 0.
    let nonzero = (value | value.wrapping_neg()) >> 63;
    nonzero.wrapping_sub(1)
}

/// `0xff` if `a == b`, else `0x00`, without branching.
#[must_use]
pub fn ct_eq_u8(a: u8, b: u8) -> u8 {
    ct_is_zero_u8(a ^ b)
}

/// A fixed-size secret that is wiped when dropped.
pub struct Secret<const N: usize>(pub [u8; N]);

impl<const N: usize> Secret<N> {
    #[must_use]
    pub const fn zero() -> Self {
        Self([0; N])
    }
}

impl<const N: usize> Drop for Secret<N> {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// A heap buffer of secret bytes that is wiped when dropped. Its capacity is fixed at creation
/// so no reallocation leaves an unwiped copy behind.
pub struct SecretVec(Vec<u8>);

impl SecretVec {
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self(Vec::with_capacity(capacity))
    }

    #[must_use]
    pub fn from_slice(bytes: &[u8]) -> Self {
        let mut out = Self::with_capacity(bytes.len());
        out.extend_from_slice(bytes);
        out
    }

    /// Append without reallocating.
    ///
    /// # Panics
    /// Panics if the append would exceed the capacity fixed at creation (a logic error).
    pub fn extend_from_slice(&mut self, bytes: &[u8]) {
        assert!(
            self.0.len() + bytes.len() <= self.0.capacity(),
            "secret buffer would reallocate"
        );
        self.0.extend_from_slice(bytes);
    }

    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Hand the bytes to a caller that takes over their custody.
    #[must_use]
    pub fn into_vec(mut self) -> Vec<u8> {
        core::mem::take(&mut self.0)
    }
}

impl Drop for SecretVec {
    fn drop(&mut self) {
        // Wipe the spare capacity too: decryption may have written there before truncating.
        // Resizing within the capacity never reallocates.
        let capacity = self.0.capacity();
        self.0.resize(capacity, 0);
        wipe(&mut self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_helpers_agree_with_plain_comparisons() {
        for a in 0..=255_u8 {
            assert_eq!(ct_is_zero_u8(a) == 0xff, a == 0);
            assert_eq!(ct_eq_u8(a, 7) == 0xff, a == 7);
        }
        for value in [0_u64, 1, 2, u64::MAX, 1 << 63, 12345] {
            assert_eq!(ct_is_zero_u64(value) == u64::MAX, value == 0);
        }
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
        assert!(ct_eq(b"", b""));
    }

    #[test]
    fn wipe_clears() {
        let mut bytes = [7_u8; 9];
        wipe(&mut bytes);
        assert_eq!(bytes, [0; 9]);
    }
}
