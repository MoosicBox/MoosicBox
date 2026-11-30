# switchy_digest

Message digests for the switchy stack: SHA-256 (FIPS 180-4), one-shot or streaming, with
lowercase hex output.

## Usage

```rust
// One-shot.
let digest: [u8; 32] = switchy_digest::sha256(b"abc");
let text: String = switchy_digest::sha256_hex(b"abc");
assert_eq!(text, switchy_digest::hex(&digest));

// Streaming, directly or as a `std::io::Write`.
let mut hasher = switchy_digest::Sha256::new();
hasher.update(b"a");
std::io::copy(&mut &b"bc"[..], &mut hasher).unwrap();
assert_eq!(hasher.finalize(), digest);
```

## Backends

Blocks are compressed with the CPU's SHA-256 instructions when it has them, chosen once per
hasher with the standard library's runtime feature detection, and in portable Rust otherwise:

- **aarch64**: the ARMv8 cryptography extension (`sha2` feature)
- **x86_64**: Intel SHA extensions (SHA-NI) with SSSE3 and SSE4.1
- **everywhere else**: portable Rust

Every backend computes the same function, so a digest never depends on the machine.

## Determinism

Digests are pure functions of their input. The only machine state read is the CPU's feature
set, which selects how fast a digest is computed, never its value; the crate has no globals,
no I/O, no clocks and no randomness, so it is safe to run inside deterministic simulations.

## Verification

The unit tests run every backend the machine supports against NIST's CAVP SHA-256 vectors
(`tests/data`: the byte-oriented `SHA256ShortMsg`, `SHA256LongMsg` and `SHA256Monte`
response files from the SHAVS suite), the FIPS 180-4 examples (including one million `a`),
and compare streaming against one-shot hashing at every split point across the padding
boundaries.

The x86_64 SHA-NI backend follows Intel's reference implementation; CI machines without SHA
extensions run the portable backend.
