//! The parts of age (<https://age-encryption.org/v1>) this crate's callers use.
//!
//! X25519, `ssh-ed25519` and `ssh-rsa` recipients, the v1 header and the STREAM payload.
//!
//! Not supported (by design, because nothing here uses them): passphrase (`scrypt`) recipients,
//! ASCII armor, plugins, post-quantum hybrid recipients, encrypted SSH private keys, and
//! streaming I/O. Decryption is all-or-nothing: plaintext is released only after every chunk
//! authenticates, and intermediate plaintext is wiped on failure.
//!
//! This backend is **not** the production default; see `SECURITY-REVIEW.md` next to this module
//! for what a reviewer should check before it becomes one.

mod chacha20poly1305;
mod encoding;
mod entropy;
mod format;
mod hmac;
mod protocol;
mod rsa;
mod secret;
mod sha2;
mod ssh;
mod x25519;

#[cfg(test)]
mod tests;

use core::fmt;
use core::str::FromStr;

pub use protocol::{DecryptError, EncryptError};
pub use secret::SecretVec as SecretBytes;

const X25519_RECIPIENT_HRP: &str = "age";
const X25519_IDENTITY_HRP: &str = "age-secret-key-";

/// Why a key string could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    /// Malformed, or internally inconsistent.
    Invalid,
    /// Well formed, but a key type this implementation does not handle.
    Unsupported,
    /// A passphrase-protected SSH private key.
    Encrypted,
}

impl From<ssh::KeyError> for KeyError {
    fn from(error: ssh::KeyError) -> Self {
        match error {
            ssh::KeyError::Invalid => Self::Invalid,
            ssh::KeyError::Unsupported => Self::Unsupported,
            ssh::KeyError::Encrypted => Self::Encrypted,
        }
    }
}

/// A native age X25519 recipient (`age1...`).
#[derive(Clone, PartialEq, Eq)]
pub struct X25519Recipient([u8; 32]);

impl FromStr for X25519Recipient {
    type Err = KeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes =
            encoding::bech32_decode(s.as_bytes(), X25519_RECIPIENT_HRP).ok_or(KeyError::Invalid)?;
        Ok(Self(
            bytes.as_slice().try_into().map_err(|_| KeyError::Invalid)?,
        ))
    }
}

impl fmt::Display for X25519Recipient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let encoded = encoding::bech32_encode(X25519_RECIPIENT_HRP, &self.0, false);
        f.write_str(core::str::from_utf8(encoded.as_slice()).map_err(|_| fmt::Error)?)
    }
}

impl fmt::Debug for X25519Recipient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A native age X25519 identity (`AGE-SECRET-KEY-1...`). The scalar is wiped on drop.
pub struct X25519Identity(secret::Secret<32>);

impl X25519Identity {
    /// Generate a new identity from the operating system's generator.
    ///
    /// # Errors
    /// [`EncryptError::Entropy`] when the generator fails.
    pub fn generate() -> Result<Self, EncryptError> {
        let mut scalar = secret::Secret::<32>::zero();
        entropy::fill(&mut scalar.0).map_err(|_| EncryptError::Entropy)?;
        Ok(Self(scalar))
    }

    /// The matching recipient.
    #[must_use]
    pub fn to_public(&self) -> X25519Recipient {
        X25519Recipient(x25519::x25519(&self.0.0, &x25519::BASEPOINT))
    }

    /// The `AGE-SECRET-KEY-1...` encoding, in a buffer wiped on drop.
    #[must_use]
    pub fn to_secret_string(&self) -> SecretBytes {
        encoding::bech32_encode(X25519_IDENTITY_HRP, &self.0.0, true)
    }
}

impl FromStr for X25519Identity {
    type Err = KeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes =
            encoding::bech32_decode(s.as_bytes(), X25519_IDENTITY_HRP).ok_or(KeyError::Invalid)?;
        let mut scalar = secret::Secret::<32>::zero();
        if bytes.len() != 32 {
            return Err(KeyError::Invalid);
        }
        scalar.0.copy_from_slice(bytes.as_slice());
        Ok(Self(scalar))
    }
}

/// Any supported recipient: `age1...`, or an `ssh-ed25519` / `ssh-rsa` public key line.
#[derive(Clone)]
pub struct Recipient(protocol::Recipient);

impl Recipient {
    /// Parse an SSH public key line only (what `switchy_age::wrap` accepts).
    ///
    /// # Errors
    /// [`KeyError`] for malformed or unsupported keys, and RSA moduli outside 2048..=4096 bits.
    pub fn from_ssh_line(line: &str) -> Result<Self, KeyError> {
        Ok(Self(protocol::Recipient::Ssh(ssh::PublicKey::from_line(
            line,
        )?)))
    }
}

impl From<X25519Recipient> for Recipient {
    fn from(recipient: X25519Recipient) -> Self {
        Self(protocol::Recipient::X25519(recipient.0))
    }
}

impl FromStr for Recipient {
    type Err = KeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("age1"))
        {
            return trimmed.parse::<X25519Recipient>().map(Into::into);
        }
        Self::from_ssh_line(trimmed)
    }
}

/// Any supported identity: `AGE-SECRET-KEY-1...`, or an unencrypted OpenSSH / PKCS#1 private key.
pub struct Identity(protocol::Identity);

impl Identity {
    /// Parse an SSH private key only (what `switchy_age::unwrap` accepts).
    ///
    /// # Errors
    /// [`KeyError`]; passphrase-protected keys give [`KeyError::Encrypted`].
    pub fn from_ssh_pem(pem: &str) -> Result<Self, KeyError> {
        Ok(Self(protocol::Identity::Ssh(ssh::PrivateKey::from_pem(
            pem,
        )?)))
    }
}

impl From<X25519Identity> for Identity {
    fn from(identity: X25519Identity) -> Self {
        let mut scalar = secret::Secret::<32>::zero();
        scalar.0 = identity.0.0;
        Self(protocol::Identity::X25519(scalar))
    }
}

impl FromStr for Identity {
    type Err = KeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed
            .get(..16)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("AGE-SECRET-KEY-1"))
        {
            return trimmed.parse::<X25519Identity>().map(Into::into);
        }
        Self::from_ssh_pem(trimmed)
    }
}

/// Encrypt `plaintext` to `recipients` as an age v1 file (binary, not armored).
///
/// # Errors
/// [`EncryptError`] when there are no recipients, a recipient is degenerate, or entropy fails.
pub fn encrypt(recipients: &[Recipient], plaintext: &[u8]) -> Result<Vec<u8>, EncryptError> {
    let inner: Vec<protocol::Recipient> = recipients.iter().map(|r| r.0.clone()).collect();
    protocol::encrypt(&inner, plaintext)
}

/// Decrypt an age v1 file (binary) with any of `identities`.
///
/// # Errors
/// [`DecryptError`] describing the first failure; no plaintext is released on any error.
pub fn decrypt(identities: &[Identity], ciphertext: &[u8]) -> Result<SecretBytes, DecryptError> {
    let inner: Vec<&protocol::Identity> = identities.iter().map(|i| &i.0).collect();
    protocol::decrypt_refs(&inner, ciphertext)
}

#[cfg(test)]
pub(crate) mod test_util {
    use std::collections::BTreeMap;

    pub fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(s.len().is_multiple_of(2), "odd hex length");
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// Blank-line separated blocks of `key = value` lines; `#` lines are comments.
    pub fn vector_blocks(text: &str) -> Vec<BTreeMap<String, String>> {
        let mut blocks = Vec::new();
        let mut current = BTreeMap::new();
        for line in text.lines() {
            if line.starts_with('#') {
                continue;
            }
            if line.trim().is_empty() {
                if !current.is_empty() {
                    blocks.push(std::mem::take(&mut current));
                }
                continue;
            }
            let (k, v) = line.split_once(" = ").unwrap();
            current.insert(k.to_owned(), v.to_owned());
        }
        if !current.is_empty() {
            blocks.push(current);
        }
        blocks
    }
}
