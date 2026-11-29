# Test vector provenance

Every file here is test-only material. None of the keys protect anything.

## `cctv-age/` — C2SP age testkit

* Source: <https://github.com/C2SP/CCTV>, directory `age/testdata`, commit
  `b88c4b206254ac543df240097e0f1fcc6a664821` (2026-11-01), copied byte for byte (147 files).
* License: 0BSD, CC0 1.0 or Unlicense, at the user's choice (`age/README.md` in that repository);
  no attribution required.
* Format: `age/README.md` in that repository. Files with `compressed: zlib` are decompressed by
  the test.
* Used by `src/owned/tests.rs::c2sp_age_testkit`. Vectors for features the owned implementation
  deliberately omits (armor, passphrase-only `scrypt`, post-quantum hybrid identities) are skipped
  as the testkit README permits; the test pins how many run and how many are skipped.

## `rfc8439-appendix-a.txt` — ChaCha20, Poly1305, AEAD known answers

* Extracted from RFC 8439 Appendix A (<https://www.rfc-editor.org/rfc/rfc8439.txt>, SHA-256
  `25bef70fbf7a07ff45c2fe4cb7c6ce954eac687413d8610603268b4e4415324c`) by
  `tools/extract_rfc8439.py`: `python3 -I tools/extract_rfc8439.py rfc8439.txt`.
* Section 2 examples (2.3.2, 2.4.2, 2.5.2, 2.8.2), RFC 7748 (X25519), RFC 4231 (HMAC), RFC 5869
  (HKDF), RFC 4648 (base64), BIP 173 (Bech32) and FIPS 180-4 (SHA-2) vectors are transcribed
  inline in the unit tests next to the code they test, each citing its section.

## `rsa-oaep-sha256-openssl.txt` — RSA-OAEP-SHA-256 known answer

* A 2048-bit key from `openssl genrsa 2048` (OpenSSL 3.5.9) and a ciphertext of 16 random bytes
  under age's `ssh-rsa` OAEP label from `openssl pkeyutl -encrypt -pkeyopt
  rsa_padding_mode:oaep -pkeyopt rsa_oaep_md:sha256 -pkeyopt rsa_mgf1_md:sha256 -pkeyopt
  rsa_oaep_label:<hex>`, checked by decrypting with `openssl pkeyutl -decrypt`. It is an oracle
  independent of both this code and the `rsa` crate.

## `ssh/` — SSH key fixtures

Generated with OpenSSH 10.5p1 `ssh-keygen`:

* `ed25519` — `ssh-keygen -t ed25519 -N ''`
* `rsa2048` — `ssh-keygen -t rsa -b 2048 -N ''` (OpenSSH format)
* `rsa3072-pkcs1` — `ssh-keygen -t rsa -b 3072 -m PEM -N ''` (`BEGIN RSA PRIVATE KEY`)
* `ed25519-encrypted` — `ssh-keygen -t ed25519 -N 'test passphrase'` (must be refused)
* `ecdsa` — `ssh-keygen -t ecdsa -N ''` (unsupported type, must be refused)

## `go-age/` — files from the Go reference implementation

Produced by `age` v1.3.1 (filippo.io/age, the reference implementation; `GENERATOR.txt`):

* `x25519.key.txt` — `age-keygen`.
* `<recipient>-<len>.age` — `age -r <recipient> -o <file>` over `len` bytes where byte `i` is
  `(i * 31 + 7) % 256`, for X25519, `ssh/ed25519`, `ssh/rsa2048` (lengths 0, 16, 65536, 65537)
  and `ssh/rsa3072-pkcs1` (16).
* `all-16.age` — the same 16 bytes to all four recipients at once.
