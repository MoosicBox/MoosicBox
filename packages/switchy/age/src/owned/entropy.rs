//! The single source of randomness for file keys, ephemeral keys, payload nonces and OAEP seeds.
//!
//! It reads the operating system's generator through [`switchy_random::os_fill_bytes`], which
//! never falls back to a seeded generator and refuses in simulation builds. Simulations select
//! `switchy_age`'s simulator backend, so this path never runs inside a simulated run.

/// The generator could not supply bytes; callers abort rather than continue with weak values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntropyError;

/// Fill `dest` from the operating system's cryptographic generator, failing closed.
///
/// # Errors
/// [`EntropyError`] when the generator reports a failure.
pub fn fill(dest: &mut [u8]) -> Result<(), EntropyError> {
    switchy_random::os_fill_bytes(dest).map_err(|_| EntropyError)
}
