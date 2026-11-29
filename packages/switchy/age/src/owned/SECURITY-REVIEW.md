# Owned age implementation: security review guide

Status: **not in production.** `switchy_age`'s default backend is still the `age` crate. This
code compiles only with the non-default `owned` feature, and it serves `switchy_age::wrap` /
`unwrap` only in a build that enables `owned` without `native` and without `simulator`. Nothing
enables that today. Switching the default is waiting on an independent review. This file is the
reviewer's map.

## Scope

It implements exactly what `switchy_age` and `sshenv_vault` use from age:

| Piece | Spec | File |
|---|---|---|
| SHA-256, SHA-512 | FIPS 180-4 | `sha2.rs` |
| HMAC-SHA-256, HKDF-SHA-256 | RFC 2104 / 4231, RFC 5869 | `hmac.rs` |
| ChaCha20, Poly1305, ChaCha20-Poly1305 | RFC 8439 | `chacha20poly1305.rs` |
| X25519, GF(2^255-19), Ed25519 to X25519 public key map | RFC 7748, RFC 8032 | `x25519.rs` |
| RSA-OAEP-SHA-256 (MGF1-SHA-256) | RFC 8017 | `rsa.rs` |
| base64, Bech32 | RFC 4648, BIP 173 (no length limit) | `encoding.rs` |
| OpenSSH and PKCS#1 private keys, SSH public key lines | PROTOCOL.key, RFC 4253, RFC 8017 A.1.2 | `ssh.rs` |
| age v1 header, STREAM payload | C2SP age spec | `format.rs` |
| X25519, `ssh-ed25519`, `ssh-rsa` recipients; encrypt / decrypt | C2SP age spec, age's SSH recipients | `protocol.rs` |
| OS randomness | `getrandom` 0.4 | `entropy.rs` |
| Wiping, constant-time compare and select | | `secret.rs` |

Left out on purpose (nothing here uses them): scrypt passphrase recipients, ASCII armor, plugins,
post-quantum hybrid recipients, passphrase-protected SSH keys (refused with
`KeyError::Encrypted`), streaming I/O. `sshenv_vault` still uses the `age` crate directly for its
X25519 recipients, plugin recipients and encrypted SSH keys; only `switchy_age` has an owned
backend.

## What to check

### Constant-time claims

The claim: no branch and no memory index depends on a secret, except where noted below.

* `x25519.rs`: 5x51-bit limbs, `u128` products. Check the limb bounds stated in the comments
  (`weak_reduce` output below 2^51 + 2^13, `mul` inputs below 2^54, the `16p` bias in `sub`), that
  `to_bytes` computes the final subtraction of p with a carry and no comparison, that the ladder
  swaps with `cswap` masks (`barrier_u64` keeps the mask opaque), and that `invert` and `pow_p58`
  are fixed addition chains. The scalar is clamped per RFC 7748. Scalar bit positions are public;
  bit values only feed masks.
* `chacha20poly1305.rs`: Poly1305 is poly1305-donna-32. Check the carry chain bounds and that the
  final `h` versus `h - p` choice is masked. Tag comparison is `secret::ct_eq`.
* `rsa.rs`: the private exponentiation `pow_secret` runs `16 * limbs` fixed windows of four
  squarings and one multiplication, independent of `d`'s value or length; the table entry is
  selected by scanning all 16 entries with masks; Montgomery reduction ends with a masked
  subtraction. OAEP decoding (`oaep_decode`) scans every byte, accumulates masks and branches once.
  **Not done:** RSA blinding (age's `rsa` crate uses `decrypt_blinded`) and CRT; there is no fault
  check of the result beyond OAEP itself. A reviewer should decide whether blinding is required on
  top of the constant-time ladder. Everything that depends only on the public modulus (`R^2 mod n`,
  `n0inv`, the public exponentiation) is variable-time on purpose.
* `encoding.rs`: base64 and Bech32 character mapping use comparison masks (libsodium style)
  instead of lookup tables; validity is a mask branched on once. Bech32's checksum `polymod` uses
  masks, not branches, per generator bit. OpenSSH private keys and `AGE-SECRET-KEY-1` strings pass
  through these.
* `ssh.rs`: `mpint` minimality uses masks (private exponents pass through it); the OpenSSH check
  integers and padding are compared with masks. Lengths and offsets are treated as public: the
  lengths of `d`, `p`, `q` in a key file leak to a timing observer of key parsing. Flag if that
  matters.
* `secret.rs`: `ct_eq`, `ct_is_zero_*` and the `barrier_*` helpers (`core::hint::black_box`).
  Nobody has inspected the generated assembly for branches the optimizer may have reintroduced,
  and no statistical timing test (dudect-style) has been run. Both are recommended.

### Nonces and key use

* File key: 16 bytes from the OS generator per file (`protocol::encrypt`).
* Payload: 16-byte random nonce per file; payload key = HKDF-SHA-256(salt = nonce, ikm = file key,
  info = "payload"). STREAM chunk nonce = 88-bit big-endian counter || final flag byte
  (`format::chunk_nonce`). The counter is a `u128` and cannot wrap within an in-memory payload.
* Stanza wrapping: ChaCha20-Poly1305 with an all-zero nonce, which is safe only because every
  wrapping key is single-use: derived from a fresh ephemeral X25519 key per stanza. Check that
  `Recipient::wrap` always draws a new ephemeral secret.
* RSA: a fresh 32-byte OAEP seed per encryption.
* Entropy failure is fatal: `EncryptError::Entropy`, nothing produced (`entropy.rs` fails closed).
  The seam for the owned OS entropy source (MoosicBox lane 4) is that one function.

### Key schedule (all HKDF-SHA-256 with 32-byte output)

| Use | salt | ikm | info |
|---|---|---|---|
| Header MAC key | empty | file key | `header` |
| Payload key | payload nonce | file key | `payload` |
| X25519 wrap key | epk \|\| recipient pk | X25519(esk, pk) | `age-encryption.org/v1/X25519` |
| ssh-ed25519 tweak | SSH public key blob | empty | `age-encryption.org/v1/ssh-ed25519` |
| ssh-ed25519 wrap key | epk \|\| X25519(pk of the Ed25519 key) | X25519(tweak, X25519(esk, pk)) | `age-encryption.org/v1/ssh-ed25519` |

The Ed25519 identity's X25519 scalar is `SHA-512(seed)[..32]` (clamped by X25519). The Ed25519
public key maps to X25519 as `u = (1 + y) / (1 - y)` after checking the point decompresses (same
rule as `curve25519-dalek`). The header MAC is HMAC-SHA-256 over the header bytes through `---`,
verified with `ct_eq` only after a file key is unwrapped.

### Parsing untrusted input

* `format::parse_header` accepts only the canonical header: exact version line, LF only,
  arguments of bytes 0x21..=0x7e, body lines of exactly 64 columns ending in one shorter line
  (possibly empty), canonical unpadded base64 everywhere, a 43-character canonical MAC, at least one
  stanza. It works on a borrowed slice, so input size is the caller's limit (callers own input size
  limits, as before).
* `protocol::unwrap_file_key` rejects an `scrypt` stanza that is not alone, then tries identities in
  order. For X25519 stanzas: exactly one 32-byte share argument, a 32-byte body, and an all-zero
  shared secret is an error; an AEAD failure means "not mine". For SSH stanzas the 4-byte tag selects
  the key; after a tag match any failure is an error (as in age).
* `format::decrypt_chunks`: a short piece must be final; a full piece is tried non-final then
  final; a final chunk must end the payload; only a sole chunk may be empty.
  `format::decrypt_payload` collects into a fixed-capacity buffer that is wiped if any chunk fails,
  so **no plaintext is ever released from a damaged file** through the public API.
* RSA identity and recipient moduli must be 2048..=4096 bits and odd; `e` odd, 3..2^33. A private
  key is checked at load by an encrypt/decrypt round trip, and an OpenSSH Ed25519 seed must produce
  the file's public key.

### Secret custody

`Secret<N>` and `SecretVec` wipe with volatile writes plus a compiler fence. `SecretVec` never
reallocates (capacity is fixed up front). Limits: copies in registers, spilled stack temporaries
and the arguments of non-owned callers are not wiped; `switchy_age::unwrap` returns a plain
`Vec<u8>` (the same API as the `age` backend), so its caller owns that buffer's custody.

## Deliberate differences from the `age` crate

All are stricter; each rejects input `age` would accept or refuses a degenerate operation.

* Encrypting to an `ssh-ed25519` key whose point has low order fails (`age` silently produces a
  file with a public wrapping key). X25519 behaves like `age` (refused).
* Bech32 with nonzero padding bits is rejected (the Go reference also rejects it).
* SSH public key lines must use canonical base64 with correct or absent padding; trailing garbage
  inside the base64 token is rejected (`age` decodes the longest valid prefix).
* OpenSSH private keys: the embedded public key must match the outer one, the Ed25519 seed must
  match the public key, and nothing may follow the private section.
* `ssh-ed25519` stanzas with a matching tag but a malformed share are an error rather than skipped.
* Multi-prime PKCS#1 keys are refused.

## What was verified

All in `cargo test -p switchy_age --features owned` (see the module tests and `tests.rs`):

* Known answers: FIPS 180-4 SHA-256/512 examples (including the million-`a` SHA-512); RFC 4231
  HMAC cases 1-7; RFC 5869 HKDF cases 1-3; RFC 8439 sections 2.3.2, 2.4.2, 2.5.2, 2.8.2 and every
  Appendix A vector (A.1-A.5, including the Poly1305 reduction edge cases); RFC 7748 section 5.2
  (single and 1/1000-iteration; 1,000,000 under `--ignored`) and 6.1; RFC 8032 test 1's key through
  the Ed25519 map; RFC 4648 section 10; BIP 173 valid/invalid strings; an OpenSSL-produced
  RSA-OAEP-SHA-256 ciphertext.
* The C2SP age testkit (vendored, commit `b88c4b2`): all 68 vectors that use only X25519
  identities, unarmored (14 success, 32 header failure, 18 payload failure, 3 no match, 1 HMAC
  failure), including all header/HMAC/stanza/STREAM must-fail cases and `scrypt_and_x25519`; success
  vectors also re-encode their header and re-encrypt their payload byte-identically; payload-failure
  vectors check the hash of what the streaming layer released. Armor, passphrase-only and hybrid
  vectors are skipped (counted and pinned).
* The reverse direction against Go `age` v1.3.1 was run by hand (not in CI, it needs the CLI):
  the ignored test `export_for_reference_decryption` wrote 20 owned-encrypted files (four recipient
  types x 0/16/65536/65537/200000 bytes) and `age -d` decrypted all 20 to the expected bytes.
* Files from the Go reference `age` v1.3.1 for X25519, `ssh-ed25519`, `ssh-rsa` (OpenSSH and PKCS#1
  keys), multi-recipient, at 0/16/65536/65537 bytes.
* Randomized round trips in both directions against the `age` crate (X25519, both SSH types,
  multi-recipient, lengths around chunk boundaries plus random lengths up to 200 KB).
* Every single-bit flip (two bit positions per byte) and every truncation of a two-recipient file
  is rejected (and `age` agrees for the flips); damage in a later chunk and swapped chunks release
  nothing; wrong keys give `NoMatch`.

## What was not verified

* No assembly inspection or measured timing analysis of the constant-time code.
* No fuzzing campaign (the parsers are small and strict, but untested beyond the cases above).
* No formal verification of field or Montgomery arithmetic beyond the known-answer and
  differential tests; limb-bound comments are reasoned, not machine-checked.
* RSA without blinding or CRT; no RSA fault check.
* Zeroization is best effort (see above).
* Windows and Linux were not run; development was on macOS (aarch64). The code is portable Rust
  with no platform-specific paths except `getrandom`.
