//! The single source of randomness for file keys, ephemeral keys, payload nonces and OAEP seeds.
//!
//! Seam: this reads the operating system's generator through `getrandom` 0.4 today. When the
//! owned OS entropy source (`MoosicBox` lane 4, `switchy_random`'s OS backend) lands, only this
//! function changes. Simulation builds redirect `getrandom` to the run's seed
//! (`switchy_random::getrandom`), which keeps simulated runs deterministic.

/// The generator could not supply bytes; callers abort rather than continue with weak values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntropyError;

/// Fill `dest` from the operating system's cryptographic generator, failing closed.
///
/// # Errors
/// [`EntropyError`] when the generator reports a failure.
pub fn fill(dest: &mut [u8]) -> Result<(), EntropyError> {
    getrandom_04::fill(dest).map_err(|_| EntropyError)
}
