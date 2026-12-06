//! SHA-256 (FIPS 180-4, section 6.2): message padding and buffering, and the choice of block
//! compression backend.

use core::fmt;

#[cfg(sha256_armv8)]
mod aarch64;
mod portable;
#[cfg(test)]
mod tests;
#[cfg(sha256_sha_ni)]
mod x86_64;

/// Length of a SHA-256 digest in bytes.
pub const SHA256_LEN: usize = 32;

/// SHA-256 processes its message in blocks of this many bytes.
const BLOCK_LEN: usize = 64;

/// The message length closes the padding as a 64-bit big-endian count of bits.
const LENGTH_LEN: usize = 8;

/// The initial hash value H(0) (FIPS 180-4, 5.3.3).
const INITIAL_STATE: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// The round constants K (FIPS 180-4, 4.2.2), grouped four rounds at a time as the hardware
/// backends consume them.
const ROUND_CONSTANTS: [[u32; 4]; 16] = [
    [0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5],
    [0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5],
    [0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3],
    [0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174],
    [0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc],
    [0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da],
    [0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7],
    [0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967],
    [0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13],
    [0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85],
    [0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3],
    [0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070],
    [0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5],
    [0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3],
    [0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208],
    [0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2],
];

/// How blocks are compressed. Every backend computes the same function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    /// Portable Rust, on every target.
    Portable,
    /// The `ARMv8` cryptography extension's SHA-256 instructions.
    #[cfg(sha256_armv8)]
    Armv8,
    /// Intel SHA extensions (SHA-NI) with SSSE3 and SSE4.1.
    #[cfg(sha256_sha_ni)]
    ShaNi,
}

impl Backend {
    /// The fastest backend this CPU runs.
    // It could be `const` only on targets that build no hardware backend.
    #[allow(clippy::missing_const_for_fn)]
    fn detect() -> Self {
        #[cfg(sha256_armv8)]
        if aarch64::supported() {
            return Self::Armv8;
        }
        #[cfg(sha256_sha_ni)]
        if x86_64::supported() {
            return Self::ShaNi;
        }
        Self::Portable
    }

    fn compress(self, state: &mut [u32; 8], blocks: &[[u8; BLOCK_LEN]]) {
        match self {
            Self::Portable => portable::compress(state, blocks),
            #[cfg(sha256_armv8)]
            // SAFETY: `Armv8` is only chosen when the CPU has the `sha2` feature.
            Self::Armv8 => unsafe { aarch64::compress(state, blocks) },
            #[cfg(sha256_sha_ni)]
            // SAFETY: `ShaNi` is only chosen when the CPU has the features it enables.
            Self::ShaNi => unsafe { x86_64::compress(state, blocks) },
        }
    }
}

/// A streaming SHA-256 hasher: feed it with [`Sha256::update`] (or, with the `std` feature, as
/// a `std::io::Write`), then take the digest with [`Sha256::finalize`].
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    /// Message bytes not yet compressed: always fewer than a block.
    pending: [u8; BLOCK_LEN],
    pending_len: usize,
    /// Message length in bytes so far.
    message_len: u64,
    backend: Backend,
}

impl Sha256 {
    /// A hasher for a new message.
    #[must_use]
    pub fn new() -> Self {
        Self::with_backend(Backend::detect())
    }

    const fn with_backend(backend: Backend) -> Self {
        Self {
            state: INITIAL_STATE,
            pending: [0; BLOCK_LEN],
            pending_len: 0,
            message_len: 0,
            backend,
        }
    }

    /// Append `bytes` to the message.
    pub fn update(&mut self, bytes: impl AsRef<[u8]>) {
        let mut bytes = bytes.as_ref();
        self.message_len = self.message_len.wrapping_add(bytes.len() as u64);
        if self.pending_len > 0 {
            let take = (BLOCK_LEN - self.pending_len).min(bytes.len());
            let (head, rest) = bytes.split_at(take);
            self.pending[self.pending_len..self.pending_len + take].copy_from_slice(head);
            self.pending_len += take;
            bytes = rest;
            if self.pending_len < BLOCK_LEN {
                return;
            }
            self.backend
                .compress(&mut self.state, core::slice::from_ref(&self.pending));
            self.pending_len = 0;
        }
        let (blocks, rest) = bytes.as_chunks::<BLOCK_LEN>();
        if !blocks.is_empty() {
            self.backend.compress(&mut self.state, blocks);
        }
        self.pending[..rest.len()].copy_from_slice(rest);
        self.pending_len = rest.len();
    }

    /// The digest of the message.
    #[must_use]
    pub fn finalize(mut self) -> [u8; SHA256_LEN] {
        // Padding: the `0x80` marker, zeroes, and the length in bits modulo 2^64, big-endian
        // (FIPS 180-4, 5.1.1), in one block or, without room for the length, two.
        let length_at = BLOCK_LEN - LENGTH_LEN;
        self.pending[self.pending_len] = 0x80;
        self.pending[self.pending_len + 1..].fill(0);
        if self.pending_len + 1 > length_at {
            self.backend
                .compress(&mut self.state, core::slice::from_ref(&self.pending));
            self.pending = [0; BLOCK_LEN];
        }
        self.pending[length_at..].copy_from_slice(&self.message_len.wrapping_mul(8).to_be_bytes());
        self.backend
            .compress(&mut self.state, core::slice::from_ref(&self.pending));
        let mut digest = [0_u8; SHA256_LEN];
        for (bytes, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *bytes = word.to_be_bytes();
        }
        digest
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sha256")
            .field("message_len", &self.message_len)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "std")]
impl std::io::Write for Sha256 {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.update(bytes);
        Ok(bytes.len())
    }

    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.update(bytes);
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
