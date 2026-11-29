# switchy_age

SSH recipient byte wrapping with compile-time backend selection:

* Default `native`: real age ciphertext and SSH private-key unwrapping via age.
* `simulator`: deterministic, versioned simulation envelopes with synthetic identities
  (`sim-age:<name>`). Simulator takes precedence if both features are enabled.
* `owned` (not a default): an owned implementation of the age subset in use (X25519,
  `ssh-ed25519` and `ssh-rsa` recipients, the v1 header and STREAM payload), exposed as
  `switchy_age::owned`. It backs `wrap`/`unwrap` only when neither `native` nor `simulator` is
  enabled. It awaits independent review before it may become the default; see
  `src/owned/SECURITY-REVIEW.md` and `tests/vectors/PROVENANCE.md`.

Simulation envelopes contain plaintext. They provide **no confidentiality or adversarial
integrity**. Checksums model accidental corruption only. Never use real credentials in
simulation. Native ciphertext and real SSH identity strings are rejected by the simulator;
native age rejects simulation envelopes. No automatic cross-format fallback occurs.

This narrow API does not support interactive encrypted-key passwords, age plugins, streaming,
or filesystem acquisition. Callers own input size limits and secret-buffer custody.
