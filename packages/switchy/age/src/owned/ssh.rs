//! SSH key parsing for age's `ssh-ed25519` and `ssh-rsa` recipient types: public key lines
//! (`ssh-ed25519 AAAA... comment`), unencrypted OpenSSH private keys (`openssh-key-v1`), and
//! unencrypted PKCS#1 RSA private keys (`BEGIN RSA PRIVATE KEY`).
//!
//! Encrypted private keys are recognized and refused ([`KeyError::Encrypted`]); age's own SSH
//! support only uses them through an interactive passphrase callback, which this crate does not
//! offer.

use super::encoding::base64_decode_padded;
#[cfg(test)]
use super::encoding::base64_encode_padded;
use super::rsa;
use super::secret::{Secret, SecretVec, ct_eq, ct_eq_u8, ct_is_zero_u8, wipe};
use super::sha2::{Sha256, sha512};
use super::x25519;

pub const ED25519: &str = "ssh-ed25519";
pub const RSA: &str = "ssh-rsa";

/// Why a key could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    /// Malformed or internally inconsistent.
    Invalid,
    /// A well-formed key of a type age's SSH support does not cover (ECDSA, security keys...).
    Unsupported,
    /// A passphrase-protected private key.
    Encrypted,
}

/// The first four bytes of SHA-256 over the SSH public key blob (age's stanza tag).
#[must_use]
pub fn tag(public_blob: &[u8]) -> [u8; 4] {
    let digest = Sha256::digest(public_blob);
    [digest[0], digest[1], digest[2], digest[3]]
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    const fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.u32()?).ok()?;
        self.take(len)
    }

    /// An SSH `mpint` that must be non-negative and minimally encoded; returns its magnitude.
    /// The minimality check is mask arithmetic because private exponents pass through here.
    fn mpint(&mut self) -> Option<&'a [u8]> {
        let bytes = self.string()?;
        if bytes.is_empty() {
            return Some(bytes);
        }
        let first = bytes[0];
        let second = bytes.get(1).copied().unwrap_or(0);
        let has_second = if bytes.len() > 1 { 0xff } else { 0 };
        // Valid: a first byte in 1..=0x7f, or a zero first byte followed by one >= 0x80.
        let first_zero = ct_is_zero_u8(first);
        let first_small = !first_zero & ct_is_zero_u8(first & 0x80);
        let padded = first_zero & has_second & !ct_is_zero_u8(second & 0x80);
        if (first_small | padded) != 0xff {
            return None;
        }
        Some(if first == 0 { &bytes[1..] } else { bytes })
    }
}

fn write_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).expect("short").to_be_bytes());
    out.extend_from_slice(bytes);
}

fn write_mpint(out: &mut Vec<u8>, magnitude: &[u8]) {
    let start = magnitude
        .iter()
        .position(|&b| b != 0)
        .unwrap_or(magnitude.len());
    let magnitude = &magnitude[start..];
    if magnitude.first().is_some_and(|&b| b & 0x80 != 0) {
        let mut padded = Vec::with_capacity(magnitude.len() + 1);
        padded.push(0);
        padded.extend_from_slice(magnitude);
        write_string(out, &padded);
    } else {
        write_string(out, magnitude);
    }
}

/// A parsed SSH public key.
#[derive(Clone)]
pub enum PublicKey {
    Ed25519 { blob: Vec<u8>, x25519: [u8; 32] },
    Rsa { blob: Vec<u8>, key: rsa::PublicKey },
}

impl PublicKey {
    #[cfg(test)]
    #[must_use]
    pub fn blob(&self) -> &[u8] {
        match self {
            Self::Ed25519 { blob, .. } | Self::Rsa { blob, .. } => blob,
        }
    }

    /// Parse a wire-format public key blob.
    ///
    /// # Errors
    /// [`KeyError::Unsupported`] for other well-formed key types, else [`KeyError::Invalid`].
    pub fn from_blob(blob: &[u8]) -> Result<Self, KeyError> {
        let mut r = Reader(blob);
        let kind = r.string().ok_or(KeyError::Invalid)?;
        let key = match kind {
            b"ssh-ed25519" => {
                let point: [u8; 32] = r
                    .string()
                    .and_then(|p| p.try_into().ok())
                    .ok_or(KeyError::Invalid)?;
                let x25519 = x25519::ed25519_public_to_x25519(&point).ok_or(KeyError::Invalid)?;
                Self::Ed25519 {
                    blob: blob.to_vec(),
                    x25519,
                }
            }
            b"ssh-rsa" => {
                let e = r.mpint().ok_or(KeyError::Invalid)?;
                let n = r.mpint().ok_or(KeyError::Invalid)?;
                Self::Rsa {
                    blob: blob.to_vec(),
                    key: rsa::PublicKey::new(n, e).ok_or(KeyError::Invalid)?,
                }
            }
            _ => return Err(KeyError::Unsupported),
        };
        if r.0.is_empty() {
            Ok(key)
        } else {
            Err(KeyError::Invalid)
        }
    }

    /// Parse an `authorized_keys`-style line: `TYPE BASE64 [comment]`.
    ///
    /// # Errors
    /// As [`Self::from_blob`]; also [`KeyError::Invalid`] when the declared type and the blob's
    /// type differ or the base64 is malformed.
    pub fn from_line(line: &str) -> Result<Self, KeyError> {
        let mut parts = line.split_ascii_whitespace();
        let kind = parts.next().ok_or(KeyError::Invalid)?;
        let body = parts.next().ok_or(KeyError::Invalid)?;
        let blob = base64_decode_padded(body.as_bytes()).ok_or(KeyError::Invalid)?;
        let declared = Reader(blob.as_slice()).string().ok_or(KeyError::Invalid)?;
        if declared != kind.as_bytes() {
            return Err(KeyError::Invalid);
        }
        Self::from_blob(blob.as_slice())
    }

    /// The canonical `TYPE BASE64` line.
    #[cfg(test)]
    #[must_use]
    pub fn to_line(&self) -> String {
        let kind = match self {
            Self::Ed25519 { .. } => ED25519,
            Self::Rsa { .. } => RSA,
        };
        format!("{kind} {}", base64_encode_padded(self.blob()))
    }
}

/// A parsed, unencrypted SSH private key, reduced to what age needs.
pub enum PrivateKey {
    /// The X25519 scalar `SHA-512(seed)[..32]` and the public key blob.
    Ed25519 {
        blob: Vec<u8>,
        scalar: Secret<32>,
    },
    Rsa {
        blob: Vec<u8>,
        key: rsa::PrivateKey,
    },
}

impl PrivateKey {
    #[must_use]
    pub fn blob(&self) -> &[u8] {
        match self {
            Self::Ed25519 { blob, .. } | Self::Rsa { blob, .. } => blob,
        }
    }

    /// Parse PEM text holding an OpenSSH or PKCS#1 RSA private key.
    ///
    /// # Errors
    /// [`KeyError::Encrypted`] for passphrase-protected keys, [`KeyError::Unsupported`] for key
    /// types other than Ed25519 and RSA, [`KeyError::Invalid`] otherwise.
    pub fn from_pem(text: &str) -> Result<Self, KeyError> {
        if let Some(body) = pem_body(text, "OPENSSH PRIVATE KEY") {
            let der = decode_pem_lines(body)?;
            return parse_openssh(der.as_slice());
        }
        if let Some(body) = pem_body(text, "RSA PRIVATE KEY") {
            if body.contains("Proc-Type:") || body.contains("DEK-Info:") {
                return Err(KeyError::Encrypted);
            }
            let der = decode_pem_lines(body)?;
            return parse_pkcs1(der.as_slice());
        }
        Err(KeyError::Invalid)
    }
}

fn pem_body<'a>(text: &'a str, label: &str) -> Option<&'a str> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = text.trim_start().strip_prefix(&begin)?;
    let stop = start.find(&end)?;
    Some(&start[..stop])
}

fn decode_pem_lines(body: &str) -> Result<SecretVec, KeyError> {
    let mut joined = SecretVec::with_capacity(body.len());
    for line in body.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        joined.extend_from_slice(line.as_bytes());
    }
    base64_decode_padded(joined.as_slice()).ok_or(KeyError::Invalid)
}

fn check_padding(rest: &[u8]) -> Result<(), KeyError> {
    // OpenSSH pads the private section with 1, 2, 3, ... to the cipher block size.
    let mut bad = 0_u8;
    for (i, &b) in rest.iter().enumerate() {
        #[allow(clippy::cast_possible_truncation)] // padding is shorter than a cipher block
        {
            bad |= !ct_eq_u8(b, (i + 1) as u8);
        }
    }
    if rest.len() < 256 && bad == 0 {
        Ok(())
    } else {
        Err(KeyError::Invalid)
    }
}

fn parse_openssh(data: &[u8]) -> Result<PrivateKey, KeyError> {
    let mut reader = Reader(data);
    if reader.take(15) != Some(b"openssh-key-v1\0") {
        return Err(KeyError::Invalid);
    }
    let cipher = reader.string().ok_or(KeyError::Invalid)?;
    let kdf = reader.string().ok_or(KeyError::Invalid)?;
    let kdf_options = reader.string().ok_or(KeyError::Invalid)?;
    if cipher != b"none" || kdf != b"none" || !kdf_options.is_empty() {
        return if cipher == b"none" {
            Err(KeyError::Invalid)
        } else {
            Err(KeyError::Encrypted)
        };
    }
    if reader.u32() != Some(1) {
        return Err(KeyError::Invalid);
    }
    let public_blob = reader.string().ok_or(KeyError::Invalid)?;
    let private = reader.string().ok_or(KeyError::Invalid)?;
    if !reader.0.is_empty() {
        return Err(KeyError::Invalid);
    }
    let public = PublicKey::from_blob(public_blob)?;

    let mut section = Reader(private);
    let check1 = section.take(4).ok_or(KeyError::Invalid)?;
    let check2 = section.take(4).ok_or(KeyError::Invalid)?;
    if !ct_eq(check1, check2) {
        return Err(KeyError::Invalid);
    }
    let kind = section.string().ok_or(KeyError::Invalid)?;
    let key = match (kind, &public) {
        (b"ssh-ed25519", PublicKey::Ed25519 { .. }) => {
            let pubkey = section.string().ok_or(KeyError::Invalid)?;
            let keypair = section.string().ok_or(KeyError::Invalid)?;
            let expected_pub = &public_blob[public_blob.len() - 32..];
            if keypair.len() != 64 || pubkey != expected_pub || &keypair[32..] != expected_pub {
                return Err(KeyError::Invalid);
            }
            let mut hashed = sha512(&keypair[..32]);
            let mut scalar = Secret::<32>::zero();
            scalar.0.copy_from_slice(&hashed[..32]);
            wipe(&mut hashed);
            // The file only ties the public half to itself; tie the seed to it too, so a damaged
            // seed is refused instead of silently producing a key that can never decrypt.
            let PublicKey::Ed25519 {
                x25519: expected, ..
            } = &public
            else {
                unreachable!("matched above")
            };
            if !ct_eq(&x25519::x25519(&scalar.0, &x25519::BASEPOINT), expected) {
                return Err(KeyError::Invalid);
            }
            PrivateKey::Ed25519 {
                blob: public_blob.to_vec(),
                scalar,
            }
        }
        (
            b"ssh-rsa",
            PublicKey::Rsa {
                key: public_key, ..
            },
        ) => {
            let n = section.mpint().ok_or(KeyError::Invalid)?;
            let e = section.mpint().ok_or(KeyError::Invalid)?;
            let d = section.mpint().ok_or(KeyError::Invalid)?;
            let _iqmp = section.mpint().ok_or(KeyError::Invalid)?;
            let _p = section.mpint().ok_or(KeyError::Invalid)?;
            let _q = section.mpint().ok_or(KeyError::Invalid)?;
            let key = rsa::PrivateKey::new(n, e, d).ok_or(KeyError::Invalid)?;
            if key.public.modulus.to_be() != public_key.modulus.to_be()
                || key.public.e != public_key.e
            {
                return Err(KeyError::Invalid);
            }
            PrivateKey::Rsa {
                blob: public_blob.to_vec(),
                key,
            }
        }
        (b"ssh-ed25519" | b"ssh-rsa", _) => return Err(KeyError::Invalid),
        _ => return Err(KeyError::Unsupported),
    };
    let _comment = section.string().ok_or(KeyError::Invalid)?;
    check_padding(section.0)?;
    Ok(key)
}

/// Minimal DER reader for the PKCS#1 `RSAPrivateKey` structure.
fn der_item<'a>(r: &mut Reader<'a>, tag: u8) -> Option<&'a [u8]> {
    if r.take(1)? != [tag] {
        return None;
    }
    let first = r.take(1)?[0];
    let len = if first < 0x80 {
        usize::from(first)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 {
            return None;
        }
        let bytes = r.take(count)?;
        if bytes[0] == 0 {
            return None;
        }
        let len = bytes
            .iter()
            .fold(0_usize, |acc, &b| (acc << 8) | usize::from(b));
        if len < 0x80 {
            return None;
        }
        len
    };
    r.take(len)
}

fn der_uint<'a>(r: &mut Reader<'a>) -> Option<&'a [u8]> {
    let bytes = der_item(r, 0x02)?;
    // Same minimal non-negative rule as SSH mpints, but zero is a single 0x00 byte.
    if bytes == [0] {
        return Some(&bytes[1..]);
    }
    let mut wire = Vec::with_capacity(bytes.len() + 4);
    write_string(&mut wire, bytes);
    let magnitude_len = Reader(&wire).mpint()?.len();
    let out = &bytes[bytes.len() - magnitude_len..];
    wipe(&mut wire);
    Some(out)
}

fn parse_pkcs1(der: &[u8]) -> Result<PrivateKey, KeyError> {
    let mut outer = Reader(der);
    let body = der_item(&mut outer, 0x30).ok_or(KeyError::Invalid)?;
    if !outer.0.is_empty() {
        return Err(KeyError::Invalid);
    }
    let mut r = Reader(body);
    let version = der_uint(&mut r).ok_or(KeyError::Invalid)?;
    if !version.is_empty() {
        // Multi-prime keys (version 1) are not supported, as in age.
        return Err(KeyError::Unsupported);
    }
    let n = der_uint(&mut r).ok_or(KeyError::Invalid)?;
    let e = der_uint(&mut r).ok_or(KeyError::Invalid)?;
    let d = der_uint(&mut r).ok_or(KeyError::Invalid)?;
    for _ in 0..5 {
        der_uint(&mut r).ok_or(KeyError::Invalid)?;
    }
    if !r.0.is_empty() {
        return Err(KeyError::Invalid);
    }
    let key = rsa::PrivateKey::new(n, e, d).ok_or(KeyError::Invalid)?;
    let mut blob = Vec::new();
    write_string(&mut blob, RSA.as_bytes());
    write_mpint(&mut blob, e);
    write_mpint(&mut blob, n);
    Ok(PrivateKey::Rsa { blob, key })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519_PUB: &str = include_str!("../../tests/vectors/ssh/ed25519.pub.txt");
    const ED25519_KEY: &str = include_str!("../../tests/vectors/ssh/ed25519.key");
    const RSA_PUB: &str = include_str!("../../tests/vectors/ssh/rsa2048.pub.txt");
    const RSA_KEY: &str = include_str!("../../tests/vectors/ssh/rsa2048.key");
    const PKCS1_PUB: &str = include_str!("../../tests/vectors/ssh/rsa3072-pkcs1.pub.txt");
    const PKCS1_KEY: &str = include_str!("../../tests/vectors/ssh/rsa3072-pkcs1.key");
    const ENCRYPTED_KEY: &str = include_str!("../../tests/vectors/ssh/ed25519-encrypted.key");
    const ECDSA_PUB: &str = include_str!("../../tests/vectors/ssh/ecdsa.pub.txt");
    const ECDSA_KEY: &str = include_str!("../../tests/vectors/ssh/ecdsa.key");

    #[test]
    fn ssh_keygen_fixtures_parse_and_match_their_public_keys() {
        for (public, private) in [
            (ED25519_PUB, ED25519_KEY),
            (RSA_PUB, RSA_KEY),
            (PKCS1_PUB, PKCS1_KEY),
        ] {
            let public = PublicKey::from_line(public).unwrap();
            let private = PrivateKey::from_pem(private).unwrap();
            assert_eq!(public.blob(), private.blob());
            // The canonical line is the key file's line without its comment.
            assert!(
                [ED25519_PUB, RSA_PUB, PKCS1_PUB]
                    .iter()
                    .any(|line| line.starts_with(&public.to_line()))
            );
        }
        if let PrivateKey::Ed25519 { scalar, .. } = PrivateKey::from_pem(ED25519_KEY).unwrap() {
            let PublicKey::Ed25519 {
                x25519: expected, ..
            } = PublicKey::from_line(ED25519_PUB).unwrap()
            else {
                unreachable!()
            };
            assert_eq!(x25519::x25519(&scalar.0, &x25519::BASEPOINT), expected);
        } else {
            panic!("expected an Ed25519 key");
        }
    }

    #[test]
    fn refuses_encrypted_unsupported_and_damaged_keys() {
        assert_eq!(
            PrivateKey::from_pem(ENCRYPTED_KEY).err(),
            Some(KeyError::Encrypted)
        );
        assert_eq!(
            PrivateKey::from_pem(ECDSA_KEY).err(),
            Some(KeyError::Unsupported)
        );
        assert_eq!(
            PublicKey::from_line(ECDSA_PUB).err(),
            Some(KeyError::Unsupported)
        );
        assert_eq!(
            PublicKey::from_line(&ED25519_PUB.replacen("ssh-ed25519", "ssh-rsa", 1)).err(),
            Some(KeyError::Invalid)
        );
        assert!(PublicKey::from_line("ssh-ed25519").is_err());
        assert!(PublicKey::from_line("").is_err());
        // Any change to a base64 character of the private key body is caught (by base64,
        // structure, check bytes, padding, or key consistency) or yields a different key.
        let scalar_of = |key: &PrivateKey| match key {
            PrivateKey::Ed25519 { scalar, .. } => scalar.0,
            PrivateKey::Rsa { .. } => unreachable!(),
        };
        let original = scalar_of(&PrivateKey::from_pem(ED25519_KEY).unwrap());
        let lines: Vec<&str> = ED25519_KEY.lines().collect();
        let mut accepted = 0;
        for line in &lines[1..lines.len() - 1] {
            for i in 0..line.len() {
                let mut damaged_line = line.as_bytes().to_vec();
                damaged_line[i] = if damaged_line[i] == b'A' { b'B' } else { b'A' };
                let damaged =
                    ED25519_KEY.replacen(line, std::str::from_utf8(&damaged_line).unwrap(), 1);
                if let Ok(key) = PrivateKey::from_pem(&damaged) {
                    // Only the comment can change without being caught; the key is unchanged.
                    assert_eq!(scalar_of(&key), original);
                    accepted += 1;
                }
            }
        }
        assert!(accepted < 40, "{accepted} damaged encodings accepted");
    }

    #[test]
    fn mpint_rules() {
        let parse = |bytes: &[u8]| {
            let mut wire = Vec::new();
            write_string(&mut wire, bytes);
            Reader(&wire).mpint().map(<[u8]>::to_vec)
        };
        assert_eq!(parse(&[]), Some(vec![]));
        assert_eq!(parse(&[0x7f]), Some(vec![0x7f]));
        assert_eq!(parse(&[0x00, 0x80]), Some(vec![0x80]));
        assert_eq!(parse(&[0x80]), None);
        assert_eq!(parse(&[0x00]), None);
        assert_eq!(parse(&[0x00, 0x7f]), None);
        assert_eq!(parse(&[0x00, 0x00, 0x80]), None);
    }
}
