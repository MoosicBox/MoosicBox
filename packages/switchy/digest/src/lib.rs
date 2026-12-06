//! Message digests: SHA-256 (FIPS 180-4), one-shot or streaming, with lowercase hex.
//!
//! Digests are pure functions of their input: the same bytes give the same digest on every
//! machine and in every simulation run. Blocks are compressed with the CPU's SHA instructions
//! when it has them (`ARMv8` `sha2`; x86-64 SHA-NI with SSSE3 and SSE4.1), found once per hasher
//! with the standard library's runtime feature detection, and in portable Rust otherwise. Every
//! backend computes the same function; the choice only affects speed.
//!
//! # Examples
//!
//! One-shot:
//!
//! ```
//! let digest = switchy_digest::sha256(b"abc");
//! assert_eq!(
//!     switchy_digest::hex(&digest),
//!     "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
//! );
//! assert_eq!(switchy_digest::sha256_hex(b"abc"), switchy_digest::hex(&digest));
//! ```
//!
//! Streaming, including from any reader through `std::io::Write` (with the `std` feature):
//!
//! ```
//! # #[cfg(feature = "std")]
//! # {
//! use switchy_digest::Sha256;
//!
//! let mut hasher = Sha256::new();
//! hasher.update(b"a");
//! std::io::copy(&mut &b"bc"[..], &mut hasher).unwrap();
//! assert_eq!(hasher.finalize(), switchy_digest::sha256(b"abc"));
//! # }
//! ```
//!
//! # Features
//!
//! * `std` (default): runtime CPU feature detection for the hardware backends and the
//!   `std::io::Write` impl. Without it the crate is `no_std` (it needs `alloc` for the hex
//!   strings) and uses a hardware backend only when the build enables its target features.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![cfg_attr(not(any(feature = "std", test)), no_std)]

extern crate alloc;

use alloc::string::String;

mod sha256;

pub use sha256::{SHA256_LEN, Sha256};

/// The SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256(bytes: impl AsRef<[u8]>) -> [u8; SHA256_LEN] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize()
}

/// The SHA-256 digest of `bytes` in lowercase hex (64 characters).
#[must_use]
pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    hex(&sha256(bytes))
}

/// `bytes` in lowercase hex, two digits per byte (leading zeroes kept).
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn hex_keeps_leading_zeroes_and_is_lowercase() {
        assert_eq!(super::hex(&[0x00, 0x0a, 0xff, 0x10]), "000aff10");
        assert_eq!(super::hex(&[]), "");
    }
}
