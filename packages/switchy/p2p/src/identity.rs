//! Peer identity: an Ed25519 key pair.
//!
//! A peer is named by its public key ([`PeerId`]), never by an address: every
//! backend proves, during its handshake, that the peer it reached holds the
//! secret key for the [`PeerId`] it dialed. Addresses only say where to look.

use std::fmt;
use std::str::FromStr;

/// The length of a [`PeerId`] and of a [`SecretKey`], in bytes.
pub const KEY_LENGTH: usize = 32;

/// The length of a [`Signature`], in bytes.
pub const SIGNATURE_LENGTH: usize = 64;

/// A key or signature that is not valid Ed25519.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    /// The bytes are not a valid Ed25519 public key.
    #[error("not a valid Ed25519 public key")]
    InvalidPublicKey,
    /// The text is not the hex encoding of 32 bytes.
    #[error("a peer id is 64 hex digits: {0}")]
    InvalidText(String),
}

/// A peer's identity: its Ed25519 public key.
///
/// Displayed (and parsed) as 64 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerId([u8; KEY_LENGTH]);

impl PeerId {
    /// The peer id for these public key bytes.
    ///
    /// # Errors
    ///
    /// * [`KeyError::InvalidPublicKey`] if the bytes are not a valid Ed25519 public key
    pub fn from_bytes(bytes: &[u8; KEY_LENGTH]) -> Result<Self, KeyError> {
        ed25519_dalek::VerifyingKey::from_bytes(bytes).map_err(|_| KeyError::InvalidPublicKey)?;
        Ok(Self(*bytes))
    }

    /// The peer id for public key bytes a backend has already validated (an
    /// iroh public key, say).
    #[cfg(feature = "iroh")]
    pub(crate) const fn from_valid_bytes(bytes: [u8; KEY_LENGTH]) -> Self {
        Self(bytes)
    }

    /// The public key bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; KEY_LENGTH] {
        &self.0
    }

    /// The first ten hex digits, for logs.
    #[must_use]
    pub fn fmt_short(&self) -> String {
        hex::encode(&self.0[..5])
    }

    /// Whether `signature` is this peer's signature of `message`.
    #[must_use]
    pub fn verify(&self, message: &[u8], signature: &Signature) -> bool {
        ed25519_dalek::VerifyingKey::from_bytes(&self.0).is_ok_and(|key| {
            key.verify_strict(message, &ed25519_dalek::Signature::from_bytes(&signature.0))
                .is_ok()
        })
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "PeerId({})", self.fmt_short())
    }
}

impl FromStr for PeerId {
    type Err = KeyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut bytes = [0; KEY_LENGTH];
        hex::decode_to_slice(text, &mut bytes).map_err(|_| KeyError::InvalidText(text.into()))?;
        Self::from_bytes(&bytes)
    }
}

/// A peer's secret key. Its [`Debug`](fmt::Debug) output never shows the key,
/// and the key is zeroed when dropped.
#[derive(Clone)]
pub struct SecretKey(ed25519_dalek::SigningKey);

impl SecretKey {
    /// A new random secret key, from `switchy_random` (so a simulation run's
    /// seed decides it).
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0_u8; KEY_LENGTH];
        switchy_random::rng().fill(&mut bytes[..]);
        let key = Self::from_bytes(&bytes);
        bytes.fill(0);
        key
    }

    /// The secret key with these bytes.
    #[must_use]
    pub fn from_bytes(bytes: &[u8; KEY_LENGTH]) -> Self {
        Self(ed25519_dalek::SigningKey::from_bytes(bytes))
    }

    /// The secret key's bytes.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; KEY_LENGTH] {
        self.0.to_bytes()
    }

    /// The identity this key proves.
    #[must_use]
    pub fn public(&self) -> PeerId {
        PeerId(self.0.verifying_key().to_bytes())
    }

    /// Sign `message`.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> Signature {
        use ed25519_dalek::Signer as _;
        Signature(self.0.sign(message).to_bytes())
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "SecretKey(for {})", self.public().fmt_short())
    }
}

/// An Ed25519 signature.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Signature(pub [u8; SIGNATURE_LENGTH]);

impl fmt::Debug for Signature {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Signature({}…)", hex::encode(&self.0[..4]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_id_round_trips_through_text_and_verifies_its_signatures() {
        let secret = SecretKey::from_bytes(&[7; KEY_LENGTH]);
        let id = secret.public();
        assert_eq!(id.to_string().parse::<PeerId>().unwrap(), id);
        let signature = secret.sign(b"hello");
        assert!(id.verify(b"hello", &signature));
        assert!(!id.verify(b"hullo", &signature));
        assert!("abc".parse::<PeerId>().is_err());
        assert!(!format!("{secret:?}").contains(&hex::encode(secret.to_bytes())));
    }
}
