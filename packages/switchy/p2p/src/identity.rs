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
    /// The text is neither the hex nor the base32 encoding of 32 bytes.
    #[error("a peer id is 64 hex digits or 52 base32 letters: {0}")]
    InvalidText(String),
    /// The operating system gave no randomness for a new key.
    #[error("no randomness for a new key: {0}")]
    NoRandomness(String),
}

/// A peer's identity: its Ed25519 public key.
///
/// Displayed as 64 lowercase hex digits; parsed from those or, as iroh's
/// keys are, from 52 letters of RFC 4648 base32 (either case, no padding).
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
        if text.len() == KEY_LENGTH * 2 {
            hex::decode_to_slice(text, &mut bytes)
                .map_err(|_| KeyError::InvalidText(text.into()))?;
        } else {
            bytes = decode_base32(text).ok_or_else(|| KeyError::InvalidText(text.into()))?;
        }
        Self::from_bytes(&bytes)
    }
}

/// The 32 bytes `text` encodes in unpadded RFC 4648 base32 (52 letters,
/// either case, the last one's spare bits zero).
fn decode_base32(text: &str) -> Option<[u8; KEY_LENGTH]> {
    const LETTERS: usize = (KEY_LENGTH * 8).div_ceil(5);
    if text.len() != LETTERS {
        return None;
    }
    let mut bytes = [0_u8; KEY_LENGTH];
    let (mut buffer, mut bits, mut written) = (0_u16, 0_u32, 0);
    for letter in text.bytes() {
        let value = match letter.to_ascii_uppercase() {
            letter @ b'A'..=b'Z' => letter - b'A',
            letter @ b'2'..=b'7' => letter - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u16::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes[written] = u8::try_from((buffer >> bits) & 0xff).ok()?;
            written += 1;
            buffer &= (1 << bits) - 1;
        }
    }
    (written == KEY_LENGTH && buffer == 0).then_some(bytes)
}

#[cfg(feature = "serde")]
impl serde::Serialize for PeerId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.collect_str(self)
        } else {
            self.0.serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for PeerId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if deserializer.is_human_readable() {
            let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
            text.parse().map_err(serde::de::Error::custom)
        } else {
            let bytes = <[u8; KEY_LENGTH]>::deserialize(deserializer)?;
            Self::from_bytes(&bytes).map_err(serde::de::Error::custom)
        }
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for SecretKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for SecretKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        ed25519_dalek::SigningKey::deserialize(deserializer).map(Self)
    }
}

/// A peer's secret key. Its [`Debug`](fmt::Debug) output never shows the key,
/// and the key is zeroed when dropped.
#[derive(Clone)]
pub struct SecretKey(ed25519_dalek::SigningKey);

impl SecretKey {
    /// A new random secret key, from `switchy_random`'s secure bytes: the
    /// operating system's entropy, or a simulation run's seed when built
    /// for simulations (never the general-purpose generator, whose output
    /// other code shows peers).
    ///
    /// # Panics
    ///
    /// * The operating system has no randomness to give (see
    ///   [`Self::try_generate`] to handle that)
    #[must_use]
    pub fn generate() -> Self {
        Self::try_generate().unwrap_or_else(|error| panic!("{error}"))
    }

    /// [`Self::generate`], reporting a lack of randomness.
    ///
    /// # Errors
    ///
    /// * [`KeyError::NoRandomness`] when the operating system has none to give
    pub fn try_generate() -> Result<Self, KeyError> {
        let mut bytes = [0_u8; KEY_LENGTH];
        switchy_random::secure_fill_bytes(&mut bytes)
            .map_err(|error| KeyError::NoRandomness(error.to_string()))?;
        let key = Self::from_bytes(&bytes);
        bytes.fill(0);
        Ok(key)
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

    /// RFC 4648 base32 of `bytes`, unpadded, lowercase.
    fn base32(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
        let mut text = String::new();
        let (mut buffer, mut bits) = (0_u32, 0_u32);
        for byte in bytes {
            buffer = (buffer << 8) | u32::from(*byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                text.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
            }
        }
        if bits > 0 {
            text.push(char::from(ALPHABET[((buffer << (5 - bits)) & 31) as usize]));
        }
        text
    }

    #[test]
    fn a_peer_id_parses_from_base32_as_iroh_writes_it() {
        let id = SecretKey::from_bytes(&[9; KEY_LENGTH]).public();
        let text = base32(id.as_bytes());
        assert_eq!(text.len(), 52);
        assert_eq!(text.parse::<PeerId>().unwrap(), id);
        assert_eq!(text.to_ascii_uppercase().parse::<PeerId>().unwrap(), id);
        let mut corrupt = text.clone();
        corrupt.replace_range(0..1, "1");
        assert!(corrupt.parse::<PeerId>().is_err());
        // 256 bits leave the last letter one data bit and four spare ones,
        // so it is "a" or "q"; setting a spare bit makes the text invalid.
        let mut spare = text;
        let last = spare.pop().unwrap();
        assert!(last == 'a' || last == 'q');
        spare.push(if last == 'a' { 'b' } else { 'r' });
        assert!(spare.parse::<PeerId>().is_err());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn peer_ids_and_secret_keys_serialize_as_iroh_keys_do() {
        let secret = SecretKey::from_bytes(&[5; KEY_LENGTH]);
        let id = secret.public();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, format!("\"{id}\""));
        assert_eq!(serde_json::from_str::<PeerId>(&json).unwrap(), id);
        let base32 = format!("\"{}\"", base32(id.as_bytes()));
        assert_eq!(serde_json::from_str::<PeerId>(&base32).unwrap(), id);
        let json = serde_json::to_string(&secret).unwrap();
        let back: SecretKey = serde_json::from_str(&json).unwrap();
        assert_eq!(back.to_bytes(), secret.to_bytes());
    }
}
