//! The checksums the zlib (Adler-32) and gzip and PNG (CRC-32) framings carry.
//!
//! Long inputs go to the CPU's carry-less multiply, CRC or wide integer instructions where it
//! has them, found with the standard library's runtime feature detection; short ones, and every
//! other CPU, to portable Rust. Both checksums are exact integer functions and every tier
//! computes the same one: the choice only affects speed. With the `simulator` feature only the
//! portable code is built.

// The sums are reduced below the moduli before narrowing, and lengths are within a run; the
// short names follow the published algorithms.
#![allow(clippy::cast_possible_truncation, clippy::many_single_char_names)]

#[cfg(all(
    target_arch = "aarch64",
    target_endian = "little",
    not(feature = "simulator")
))]
mod aarch64;
#[cfg(all(
    any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_endian = "little")
    ),
    not(feature = "simulator")
))]
mod folding;
mod portable;
#[cfg(test)]
mod tests;
#[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
mod x86_64;

/// How a run of bytes is added to a CRC-32. Every backend computes the same function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrcBackend {
    /// Table lookups, on every target.
    Portable,
    /// Four 128-bit folds a step with PCLMULQDQ.
    #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
    Pclmul,
    /// Four 256-bit folds a step with VPCLMULQDQ and AVX2.
    #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
    Vpclmul256,
    /// Four 512-bit folds a step with VPCLMULQDQ and AVX-512.
    #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
    Vpclmul512,
    /// The `ARMv8` CRC-32 instructions, eight bytes a step.
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        not(feature = "simulator")
    ))]
    Crc,
    /// Four 128-bit folds a step with `ARMv8` PMULL, finished by the CRC-32 instructions.
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        not(feature = "simulator")
    ))]
    Pmull,
}

impl CrcBackend {
    /// The fastest backend this CPU runs for `len` bytes.
    // It could be `const` only on targets that build no hardware backend.
    #[allow(clippy::missing_const_for_fn)]
    fn detect(len: usize) -> Self {
        #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
        if len >= x86_64::CRC_MIN {
            if len >= x86_64::CRC_WIDE_MIN {
                if x86_64::vpclmul512_supported() {
                    return Self::Vpclmul512;
                }
                if x86_64::vpclmul256_supported() {
                    return Self::Vpclmul256;
                }
            }
            if x86_64::pclmul_supported() {
                return Self::Pclmul;
            }
        }
        #[cfg(all(
            target_arch = "aarch64",
            target_endian = "little",
            not(feature = "simulator")
        ))]
        if len >= aarch64::CRC_MIN {
            if len >= aarch64::CRC_FOLD_MIN && aarch64::pmull_supported() {
                return Self::Pmull;
            }
            if aarch64::crc_supported() {
                return Self::Crc;
            }
        }
        let _ = len;
        Self::Portable
    }

    /// The CRC-32 state after `bytes`, from the state `crc`.
    fn update(self, crc: u32, bytes: &[u8]) -> u32 {
        match self {
            Self::Portable => portable::crc32(crc, bytes),
            // SAFETY (here and below): a hardware backend is only chosen when the CPU has the
            // features its function enables.
            #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
            Self::Pclmul => unsafe { x86_64::crc32_pclmul(crc, bytes) },
            #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
            // SAFETY: as above.
            Self::Vpclmul256 => unsafe { x86_64::crc32_vpclmul256(crc, bytes) },
            #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
            // SAFETY: as above.
            Self::Vpclmul512 => unsafe { x86_64::crc32_vpclmul512(crc, bytes) },
            #[cfg(all(
                target_arch = "aarch64",
                target_endian = "little",
                not(feature = "simulator")
            ))]
            // SAFETY: as above.
            Self::Crc => unsafe { aarch64::crc32(crc, bytes) },
            #[cfg(all(
                target_arch = "aarch64",
                target_endian = "little",
                not(feature = "simulator")
            ))]
            // SAFETY: as above.
            Self::Pmull => unsafe { aarch64::crc32_pmull(crc, bytes) },
        }
    }
}

/// How a run of bytes is added to an Adler-32. Every backend computes the same function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdlerBackend {
    /// Per-lane sums the compiler vectorizes for the target's baseline.
    Portable,
    /// AVX2 sums of absolute differences and byte multiply-adds, 64 bytes a step.
    #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
    Avx2,
    /// NEON pairwise and per-column sums, 32 bytes a step.
    #[cfg(all(
        target_arch = "aarch64",
        target_endian = "little",
        not(feature = "simulator")
    ))]
    Neon,
}

impl AdlerBackend {
    /// The fastest backend this CPU runs for `len` bytes.
    // It could be `const` only on targets that need no detection.
    #[allow(clippy::missing_const_for_fn)]
    fn detect(len: usize) -> Self {
        #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
        if len >= x86_64::ADLER_MIN && x86_64::avx2_supported() {
            return Self::Avx2;
        }
        #[cfg(all(
            target_arch = "aarch64",
            target_endian = "little",
            not(feature = "simulator")
        ))]
        if len >= aarch64::ADLER_MIN {
            return Self::Neon;
        }
        let _ = len;
        Self::Portable
    }

    /// The Adler-32 sums after `bytes`, from the sums `a` and `b`.
    fn update(self, a: u32, b: u32, bytes: &[u8]) -> (u32, u32) {
        match self {
            Self::Portable => portable::adler32(a, b, bytes),
            #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
            // SAFETY: `Avx2` is only chosen when the CPU has AVX2.
            Self::Avx2 => unsafe { x86_64::adler32_avx2(a, b, bytes) },
            #[cfg(all(
                target_arch = "aarch64",
                target_endian = "little",
                not(feature = "simulator")
            ))]
            Self::Neon => aarch64::adler32_neon(a, b, bytes),
        }
    }
}

/// CRC-32 (ISO-HDLC: reflected polynomial `0xedb88320`), as gzip and PNG use it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    /// A CRC-32 of no bytes.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: !0 }
    }

    /// Add `bytes` to the checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        self.state = CrcBackend::detect(bytes.len()).update(self.state, bytes);
    }

    /// The checksum of the bytes added so far.
    #[must_use]
    pub const fn finish(self) -> u32 {
        !self.state
    }

    /// The checksum of the bytes added so far, without consuming the state.
    #[must_use]
    pub const fn value(&self) -> u32 {
        !self.state
    }
}

/// The CRC-32 of `bytes`.
#[must_use]
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(bytes);
    crc.finish()
}

/// Adler-32 (RFC 1950).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adler32 {
    a: u32,
    b: u32,
}

const ADLER_MOD: u32 = 65_521;

impl Default for Adler32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Adler32 {
    /// An Adler-32 of no bytes.
    #[must_use]
    pub const fn new() -> Self {
        Self { a: 1, b: 0 }
    }

    /// Add `bytes` to the checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        (self.a, self.b) = AdlerBackend::detect(bytes.len()).update(self.a, self.b, bytes);
    }

    /// The checksum of the bytes added so far.
    #[must_use]
    pub const fn finish(self) -> u32 {
        (self.b << 16) | self.a
    }

    /// The checksum of the bytes added so far, without consuming the state.
    #[must_use]
    pub const fn value(&self) -> u32 {
        (self.b << 16) | self.a
    }
}

/// The Adler-32 of `bytes`.
#[must_use]
pub fn adler32(bytes: &[u8]) -> u32 {
    let mut adler = Adler32::new();
    adler.update(bytes);
    adler.finish()
}
