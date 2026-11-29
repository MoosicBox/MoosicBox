//! age recipient types (X25519, `ssh-ed25519`, `ssh-rsa`) and whole-file encryption and
//! decryption.

use super::chacha20poly1305::{open_into, seal};
use super::encoding::{base64_decode_no_pad, base64_encode_no_pad};
use super::entropy;
use super::format::{
    FILE_KEY_LEN, PAYLOAD_NONCE_LEN, Stanza, decrypt_payload, encrypt_payload, parse_header,
    verify_mac, write_header,
};
use super::hmac::hkdf32;
use super::secret::{Secret, SecretVec, ct_is_zero_u8};
use super::ssh;
use super::x25519::{BASEPOINT, x25519};

const X25519_TAG: &str = "X25519";
const X25519_LABEL: &[u8] = b"age-encryption.org/v1/X25519";
const SSH_ED25519_LABEL: &[u8] = b"age-encryption.org/v1/ssh-ed25519";
const SSH_RSA_LABEL: &[u8] = b"age-encryption.org/v1/ssh-rsa";
const WRAPPED_KEY_LEN: usize = FILE_KEY_LEN + 16;

/// Why encryption failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncryptError {
    /// No recipients were given.
    NoRecipients,
    /// A recipient key is degenerate (a low-order X25519 or Ed25519 point).
    InvalidRecipient,
    /// The operating system's generator failed; nothing was produced.
    Entropy,
}

/// Why decryption failed. No plaintext is released in any of these cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecryptError {
    /// The header does not parse (including the rule that an `scrypt` stanza must be alone).
    Header,
    /// A stanza addressed to a supplied identity is malformed or does not decrypt.
    Stanza,
    /// No stanza could be unwrapped by any supplied identity.
    NoMatch,
    /// A file key was unwrapped but the header MAC does not verify.
    Mac,
    /// The payload is missing its nonce, or a chunk is damaged, truncated or reordered.
    Payload,
}

/// A recipient a file key can be wrapped to.
#[derive(Clone)]
pub enum Recipient {
    X25519([u8; 32]),
    Ssh(ssh::PublicKey),
}

/// An identity that can unwrap file keys.
pub enum Identity {
    X25519(Secret<32>),
    Ssh(ssh::PrivateKey),
}

type FileKey = Secret<FILE_KEY_LEN>;

enum Unwrapped {
    NotMine,
    Key(FileKey),
    Failed,
}

fn random<const N: usize>() -> Result<Secret<N>, EncryptError> {
    let mut out = Secret::<N>::zero();
    entropy::fill(&mut out.0).map_err(|_| EncryptError::Entropy)?;
    Ok(out)
}

fn is_all_zero(bytes: &[u8; 32]) -> bool {
    let mut acc = 0_u8;
    for &b in bytes {
        acc |= b;
    }
    ct_is_zero_u8(acc) == 0xff
}

fn salt(epk: &[u8; 32], pk: &[u8; 32]) -> [u8; 64] {
    let mut salt = [0_u8; 64];
    salt[..32].copy_from_slice(epk);
    salt[32..].copy_from_slice(pk);
    salt
}

/// Decode an unpadded canonical base64 argument of exactly `N` bytes.
fn arg_bytes<const N: usize>(arg: &str) -> Option<[u8; N]> {
    base64_decode_no_pad(arg.as_bytes())?
        .as_slice()
        .try_into()
        .ok()
}

fn open_file_key(key: &Secret<32>, body: &[u8]) -> Option<FileKey> {
    let mut file_key = FileKey::zero();
    open_into(&key.0, &[0; 12], &[], body, &mut file_key.0)
        .ok()
        .map(|()| file_key)
}

impl Recipient {
    fn wrap(&self, file_key: &FileKey) -> Result<Stanza, EncryptError> {
        match self {
            Self::X25519(pk) => {
                let esk = random::<32>()?;
                let epk = x25519(&esk.0, &BASEPOINT);
                let shared = Secret(x25519(&esk.0, pk));
                if is_all_zero(&shared.0) {
                    return Err(EncryptError::InvalidRecipient);
                }
                let key = hkdf32(&salt(&epk, pk), X25519_LABEL, &shared.0);
                Ok(Stanza {
                    args: vec![X25519_TAG.to_owned(), base64_encode_no_pad(&epk)],
                    body: seal(&key.0, &[0; 12], &[], &file_key.0),
                })
            }
            Self::Ssh(ssh::PublicKey::Ed25519 { blob, x25519: pk }) => {
                let esk = random::<32>()?;
                let epk = x25519(&esk.0, &BASEPOINT);
                let tweak = hkdf32(blob, SSH_ED25519_LABEL, &[]);
                let inner = Secret(x25519(&esk.0, pk));
                let shared = Secret(x25519(&tweak.0, &inner.0));
                // age does not check this, but a low-order recipient key makes the wrapping key
                // public; refusing to encrypt to it only rejects broken keys.
                if is_all_zero(&shared.0) {
                    return Err(EncryptError::InvalidRecipient);
                }
                let key = hkdf32(&salt(&epk, pk), SSH_ED25519_LABEL, &shared.0);
                Ok(Stanza {
                    args: vec![
                        ssh::ED25519.to_owned(),
                        base64_encode_no_pad(&ssh::tag(blob)),
                        base64_encode_no_pad(&epk),
                    ],
                    body: seal(&key.0, &[0; 12], &[], &file_key.0),
                })
            }
            Self::Ssh(ssh::PublicKey::Rsa { blob, key }) => Ok(Stanza {
                args: vec![ssh::RSA.to_owned(), base64_encode_no_pad(&ssh::tag(blob))],
                body: key
                    .encrypt_oaep(SSH_RSA_LABEL, &file_key.0)
                    .map_err(|()| EncryptError::Entropy)?,
            }),
        }
    }
}

impl Identity {
    fn unwrap(&self, stanza: &Stanza) -> Unwrapped {
        match self {
            Self::X25519(sk) => {
                if stanza.tag() != X25519_TAG {
                    return Unwrapped::NotMine;
                }
                let [_, share] = &stanza.args[..] else {
                    return Unwrapped::Failed;
                };
                let Some(epk) = arg_bytes::<32>(share) else {
                    return Unwrapped::Failed;
                };
                if stanza.body.len() != WRAPPED_KEY_LEN {
                    return Unwrapped::Failed;
                }
                let shared = Secret(x25519(&sk.0, &epk));
                if is_all_zero(&shared.0) {
                    return Unwrapped::Failed;
                }
                let pk = x25519(&sk.0, &BASEPOINT);
                let key = hkdf32(&salt(&epk, &pk), X25519_LABEL, &shared.0);
                // A wrong key is "not mine": X25519 stanzas carry no recipient hint.
                open_file_key(&key, &stanza.body).map_or(Unwrapped::NotMine, Unwrapped::Key)
            }
            Self::Ssh(private) => {
                let kind = match private {
                    ssh::PrivateKey::Ed25519 { .. } => ssh::ED25519,
                    ssh::PrivateKey::Rsa { .. } => ssh::RSA,
                };
                if stanza.tag() != kind {
                    return Unwrapped::NotMine;
                }
                let Some(tag) = stanza.args.get(1).and_then(|t| arg_bytes::<4>(t)) else {
                    return Unwrapped::Failed;
                };
                if tag != ssh::tag(private.blob()) {
                    return Unwrapped::NotMine;
                }
                match private {
                    ssh::PrivateKey::Ed25519 { blob, scalar } => {
                        let [_, _, share] = &stanza.args[..] else {
                            return Unwrapped::Failed;
                        };
                        let Some(epk) = arg_bytes::<32>(share) else {
                            return Unwrapped::Failed;
                        };
                        if stanza.body.len() != WRAPPED_KEY_LEN {
                            return Unwrapped::Failed;
                        }
                        let pk = x25519(&scalar.0, &BASEPOINT);
                        let tweak = hkdf32(blob, SSH_ED25519_LABEL, &[]);
                        let inner = Secret(x25519(&scalar.0, &epk));
                        let shared = Secret(x25519(&tweak.0, &inner.0));
                        let key = hkdf32(&salt(&epk, &pk), SSH_ED25519_LABEL, &shared.0);
                        // The tag matched, so a failure here is an error, as in age.
                        open_file_key(&key, &stanza.body).map_or(Unwrapped::Failed, Unwrapped::Key)
                    }
                    ssh::PrivateKey::Rsa { key, .. } => {
                        if stanza.args.len() != 2 {
                            return Unwrapped::Failed;
                        }
                        match key.decrypt_oaep(SSH_RSA_LABEL, &stanza.body) {
                            Ok(plain) => {
                                let mut file_key = FileKey::zero();
                                if plain.len() != FILE_KEY_LEN {
                                    return Unwrapped::Failed;
                                }
                                file_key.0.copy_from_slice(plain.as_slice());
                                Unwrapped::Key(file_key)
                            }
                            Err(()) => Unwrapped::Failed,
                        }
                    }
                }
            }
        }
    }
}

/// Encrypt `plaintext` to every recipient.
///
/// # Errors
/// See [`EncryptError`].
pub fn encrypt(recipients: &[Recipient], plaintext: &[u8]) -> Result<Vec<u8>, EncryptError> {
    if recipients.is_empty() {
        return Err(EncryptError::NoRecipients);
    }
    let file_key = random::<FILE_KEY_LEN>()?;
    let stanzas = recipients
        .iter()
        .map(|r| r.wrap(&file_key))
        .collect::<Result<Vec<_>, _>>()?;
    let nonce = random::<PAYLOAD_NONCE_LEN>()?;
    let mut out = write_header(&stanzas, &file_key.0);
    encrypt_payload(&file_key.0, &nonce.0, plaintext, &mut out);
    Ok(out)
}

/// Find the file key and check the header MAC; returns the key and the payload offset.
///
/// # Errors
/// See [`DecryptError`].
pub fn unwrap_file_key(
    identities: &[&Identity],
    ciphertext: &[u8],
) -> Result<(Secret<FILE_KEY_LEN>, usize), DecryptError> {
    let header = parse_header(ciphertext).map_err(|_| DecryptError::Header)?;
    if header.stanzas.len() > 1 && header.stanzas.iter().any(|s| s.tag() == "scrypt") {
        return Err(DecryptError::Header);
    }
    let mut found = None;
    'search: for identity in identities {
        for stanza in &header.stanzas {
            match identity.unwrap(stanza) {
                Unwrapped::NotMine => {}
                Unwrapped::Failed => return Err(DecryptError::Stanza),
                Unwrapped::Key(key) => {
                    found = Some(key);
                    break 'search;
                }
            }
        }
    }
    let file_key = found.ok_or(DecryptError::NoMatch)?;
    if !verify_mac(&file_key.0, ciphertext, &header) {
        return Err(DecryptError::Mac);
    }
    if ciphertext.len() - header.payload_offset < PAYLOAD_NONCE_LEN {
        return Err(DecryptError::Header);
    }
    Ok((file_key, header.payload_offset))
}

/// Decrypt a whole age file. The plaintext is returned only if every byte authenticated.
///
/// # Errors
/// See [`DecryptError`].
pub fn decrypt_refs(
    identities: &[&Identity],
    ciphertext: &[u8],
) -> Result<SecretVec, DecryptError> {
    let (file_key, offset) = unwrap_file_key(identities, ciphertext)?;
    decrypt_payload(&file_key.0, &ciphertext[offset..]).map_err(|_| DecryptError::Payload)
}
