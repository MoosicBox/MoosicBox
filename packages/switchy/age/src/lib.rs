//! Feature-selected SSH recipient wrapping. Simulator envelopes are not encryption.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(not(any(feature = "native", feature = "owned", feature = "simulator")))]
compile_error!("select native, owned or simulator");

/// The owned age implementation (non-default `owned` feature).
///
/// It becomes the `wrap`/`unwrap` backend only when neither `native` nor `simulator` is enabled.
#[cfg(feature = "owned")]
pub mod owned;

/// Secret-safe wrapping failure.
#[derive(Debug, thiserror::Error)]
#[error("recipient wrapping or identity verification failed")]
pub struct Error;

/// Wrap bytes for an SSH public key (a synthetic identity in simulator builds).
///
/// # Errors
/// Returns an error for invalid recipients or encryption failures.
pub fn wrap(recipient: &str, plaintext: &[u8]) -> Result<Vec<u8>, Error> {
    backend::wrap(recipient, plaintext)
}

/// Unwrap bytes using an SSH private key (the same synthetic identity in simulation).
///
/// # Errors
/// Returns an error for invalid keys, wrong identities, or damaged envelopes.
pub fn unwrap(identity: &str, ciphertext: &[u8]) -> Result<Vec<u8>, Error> {
    backend::unwrap(identity, ciphertext)
}

#[cfg(all(feature = "native", not(feature = "simulator")))]
mod backend {
    use super::Error;
    use std::io::{Read as _, Write as _};

    pub fn wrap(recipient: &str, plaintext: &[u8]) -> Result<Vec<u8>, Error> {
        let recipient: age::ssh::Recipient = recipient.parse().map_err(|_| Error)?;
        let encryptor =
            age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
                .map_err(|_| Error)?;
        let mut result = Vec::new();
        let mut writer = encryptor.wrap_output(&mut result).map_err(|_| Error)?;
        writer.write_all(plaintext).map_err(|_| Error)?;
        writer.finish().map_err(|_| Error)?;
        Ok(result)
    }

    pub fn unwrap(identity: &str, ciphertext: &[u8]) -> Result<Vec<u8>, Error> {
        let identity =
            age::ssh::Identity::from_buffer(std::io::Cursor::new(identity.as_bytes()), None)
                .map_err(|_| Error)?;
        let decryptor = age::Decryptor::new(ciphertext).map_err(|_| Error)?;
        let mut reader = decryptor
            .decrypt(std::iter::once(&identity as &dyn age::Identity))
            .map_err(|_| Error)?;
        let mut result = Vec::new();
        reader.read_to_end(&mut result).map_err(|_| Error)?;
        Ok(result)
    }
}

#[cfg(all(feature = "owned", not(feature = "native"), not(feature = "simulator")))]
mod backend {
    use super::Error;
    use super::owned::{Identity, Recipient, decrypt, encrypt};

    pub fn wrap(recipient: &str, plaintext: &[u8]) -> Result<Vec<u8>, Error> {
        let recipient = Recipient::from_ssh_line(recipient).map_err(|_| Error)?;
        encrypt(&[recipient], plaintext).map_err(|_| Error)
    }

    pub fn unwrap(identity: &str, ciphertext: &[u8]) -> Result<Vec<u8>, Error> {
        let identity = Identity::from_ssh_pem(identity).map_err(|_| Error)?;
        decrypt(&[identity], ciphertext)
            .map(super::owned::SecretBytes::into_vec)
            .map_err(|_| Error)
    }
}

#[cfg(feature = "simulator")]
mod backend {
    use super::Error;
    use sha2::{Digest as _, Sha256};
    const MAGIC: &[u8] = b"switchy-age-simulation-v1\0";

    fn identity_digest(identity: &str) -> Result<[u8; 32], Error> {
        let name = identity
            .strip_prefix("sim-age:")
            .filter(|name| !name.is_empty())
            .ok_or(Error)?;
        Ok(Sha256::digest(name.as_bytes()).into())
    }

    pub fn wrap(recipient: &str, plaintext: &[u8]) -> Result<Vec<u8>, Error> {
        let mut result = MAGIC.to_vec();
        result.extend_from_slice(&identity_digest(recipient)?);
        result.extend_from_slice(plaintext);
        let checksum = Sha256::digest(&result);
        result.extend_from_slice(&checksum);
        Ok(result)
    }

    pub fn unwrap(identity: &str, ciphertext: &[u8]) -> Result<Vec<u8>, Error> {
        if !ciphertext.starts_with(MAGIC) || ciphertext.len() < MAGIC.len() + 64 {
            return Err(Error);
        }
        let end = ciphertext.len() - 32;
        if ciphertext[MAGIC.len()..MAGIC.len() + 32] != identity_digest(identity)?
            || ciphertext[end..] != Sha256::digest(&ciphertext[..end])[..]
        {
            return Err(Error);
        }
        Ok(ciphertext[MAGIC.len() + 32..end].to_vec())
    }
}

#[cfg(all(test, feature = "simulator"))]
mod tests {
    #[test]
    fn deterministic_identity_bound_envelopes_reject_damage_and_native_inputs() {
        let first = super::wrap("sim-age:alice", b"synthetic").unwrap();
        assert_eq!(first, super::wrap("sim-age:alice", b"synthetic").unwrap());
        assert_eq!(
            super::unwrap("sim-age:alice", &first).unwrap(),
            b"synthetic"
        );
        assert!(super::unwrap("sim-age:bob", &first).is_err());
        let mut damaged = first;
        *damaged.last_mut().unwrap() ^= 1;
        assert!(super::unwrap("sim-age:alice", &damaged).is_err());
        assert!(super::wrap("ssh-ed25519 real", b"secret").is_err());
        assert!(super::unwrap("sim-age:alice", b"age-encryption.org/v1").is_err());
    }
}

#[cfg(all(
    test,
    feature = "owned",
    not(feature = "native"),
    not(feature = "simulator")
))]
mod owned_backend_tests {
    const ED25519_PUB: &str = include_str!("../tests/vectors/ssh/ed25519.pub.txt");
    const ED25519_KEY: &str = include_str!("../tests/vectors/ssh/ed25519.key");
    const RSA_PUB: &str = include_str!("../tests/vectors/ssh/rsa2048.pub.txt");
    const RSA_KEY: &str = include_str!("../tests/vectors/ssh/rsa2048.key");
    const ENCRYPTED_KEY: &str = include_str!("../tests/vectors/ssh/ed25519-encrypted.key");

    /// The owned backend serves the same API as the `age` backend, and its output opens with
    /// the `age` crate (dev-dependency oracle) and vice versa.
    #[test]
    fn wrap_and_unwrap_interoperate_with_age() {
        use std::io::{Read as _, Write as _};
        let key = b"32-byte data key for the vault!!";
        for (public, private) in [(ED25519_PUB, ED25519_KEY), (RSA_PUB, RSA_KEY)] {
            let wrapped = super::wrap(public.trim(), key).unwrap();
            assert_eq!(super::unwrap(private, &wrapped).unwrap(), key);
            let identity =
                age::ssh::Identity::from_buffer(std::io::Cursor::new(private.as_bytes()), None)
                    .unwrap();
            let mut reader = age::Decryptor::new(&wrapped[..])
                .unwrap()
                .decrypt(std::iter::once(&identity as &dyn age::Identity))
                .unwrap();
            let mut plain = Vec::new();
            reader.read_to_end(&mut plain).unwrap();
            assert_eq!(plain, key);

            let recipient: age::ssh::Recipient = public.trim().parse().unwrap();
            let encryptor =
                age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
                    .unwrap();
            let mut from_age = Vec::new();
            let mut writer = encryptor.wrap_output(&mut from_age).unwrap();
            writer.write_all(b"from age").unwrap();
            writer.finish().unwrap();
            assert_eq!(super::unwrap(private, &from_age).unwrap(), b"from age");
        }
        // Wrong identity, damaged envelope, encrypted key, non-SSH strings all fail.
        let wrapped = super::wrap(ED25519_PUB, b"secret").unwrap();
        assert!(super::unwrap(RSA_KEY, &wrapped).is_err());
        let mut damaged = wrapped.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(super::unwrap(ED25519_KEY, &damaged).is_err());
        assert!(super::unwrap(ENCRYPTED_KEY, &wrapped).is_err());
        assert!(super::wrap("sim-age:alice", b"secret").is_err());
        assert!(super::unwrap("sim-age:alice", &wrapped).is_err());
    }
}
