//! Encrypting stored credentials at rest.
//!
//! Cookie jars and OAuth tokens in `youtube_config` are sealed with the
//! server's [`SecretKey`] when it has one: XChaCha20-Poly1305 with a random
//! 24-byte nonce, and the column's name as associated data, so a sealed value
//! only opens in the column it was written to. A sealed value is stored as
//! text: [`SEALED_PREFIX`] followed by the base64 of the nonce and the
//! ciphertext.
//!
//! Without a key, values are stored as written. A plain value still reads
//! back once a key is configured (and [`crate::db::seal_youtube_credentials`]
//! seals it); a sealed value without the key, or with another key, is an
//! error that names the column, never the value.
//!
//! The key comes from [`SECRET_KEY_ENV`] (64 hex digits or the base64 of 32
//! bytes) or a key file ([`SecretKey::load_or_create`], which writes a new
//! random key readable by its owner only).

use std::{fmt, io::Write as _, path::Path, str::FromStr};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    KeyInit as _, XChaCha20Poly1305, XNonce,
    aead::{Aead as _, Payload},
};
use thiserror::Error;

/// The environment variable that holds the secret key.
pub const SECRET_KEY_ENV: &str = "YOUTUBE_SECRET_KEY";

/// What a sealed value starts with.
pub const SEALED_PREFIX: &str = "enc:v1:";

/// The key's length in bytes.
pub const KEY_LEN: usize = 32;

const NONCE_LEN: usize = 24;

/// A 256-bit key that seals stored credentials. `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretKey([u8; KEY_LEN]);

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(<redacted>)")
    }
}

/// Why a key couldn't be read, made, or used.
#[derive(Debug, Error)]
pub enum SecretKeyError {
    /// The text isn't 64 hex digits or the base64 of 32 bytes
    #[error("The secret key must be 64 hex digits or the base64 of 32 bytes")]
    Invalid,
    /// The operating system's random source failed
    #[error("Couldn't generate a secret key: {0}")]
    Random(std::io::Error),
    /// The key file couldn't be read or written
    #[error("Couldn't {action} the secret key file {path}: {source}")]
    Io {
        /// What was being done
        action: &'static str,
        /// The file
        path: String,
        /// The error
        source: std::io::Error,
    },
}

impl SecretKey {
    /// A key from its bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    /// A new random key from the operating system's random source.
    ///
    /// # Errors
    ///
    /// * [`SecretKeyError::Random`] if the random source fails
    pub fn generate() -> Result<Self, SecretKeyError> {
        let mut bytes = [0; KEY_LEN];
        switchy_random::os_fill_bytes(&mut bytes).map_err(SecretKeyError::Random)?;
        Ok(Self(bytes))
    }

    /// The key as 64 lowercase hex digits (the key file's contents).
    #[must_use]
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    /// The key in [`SECRET_KEY_ENV`], if it is set and not blank.
    ///
    /// # Errors
    ///
    /// * [`SecretKeyError::Invalid`] if the variable doesn't hold a key
    pub fn from_env() -> Result<Option<Self>, SecretKeyError> {
        switchy_env::var(SECRET_KEY_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|value| value.parse())
            .transpose()
    }

    /// The key in the file at `path`, or a new random key written there
    /// (readable and writable by its owner only, `0600` on Unix) when the
    /// file doesn't exist.
    ///
    /// # Errors
    ///
    /// * [`SecretKeyError::Io`] if the file can't be read or written
    /// * [`SecretKeyError::Invalid`] if the file doesn't hold a key
    /// * [`SecretKeyError::Random`] if a new key can't be generated
    pub fn load_or_create(path: &Path) -> Result<Self, SecretKeyError> {
        let io = |action, source| SecretKeyError::Io {
            action,
            path: path.display().to_string(),
            source,
        };
        match std::fs::read_to_string(path) {
            Ok(contents) => return contents.parse(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io("read", error)),
        }

        let key = Self::generate()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io("create the directory of", e))?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(path) {
            Ok(mut file) => {
                file.write_all(format!("{}\n", key.to_hex()).as_bytes())
                    .and_then(|()| file.sync_all())
                    .map_err(|e| io("write", e))?;
                log::info!(
                    "Created a secret key for stored credentials at {}",
                    path.display()
                );
                Ok(key)
            }
            // Another process created it first: use theirs
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                std::fs::read_to_string(path)
                    .map_err(|e| io("read", e))?
                    .parse()
            }
            Err(error) => Err(io("create", error)),
        }
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&self.0.into())
    }
}

impl FromStr for SecretKey {
    type Err = SecretKeyError;

    /// Parses 64 hex digits or the (standard or URL-safe, padded or not)
    /// base64 of 32 bytes. Surrounding whitespace is ignored.
    ///
    /// # Errors
    ///
    /// * [`SecretKeyError::Invalid`] if the text is neither
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        let bytes = if value.len() == KEY_LEN * 2 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
            hex::decode(value).map_err(|_| SecretKeyError::Invalid)?
        } else {
            let trimmed = value.trim_end_matches('=');
            base64::engine::general_purpose::STANDARD_NO_PAD
                .decode(trimmed)
                .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(trimmed))
                .map_err(|_| SecretKeyError::Invalid)?
        };
        let bytes: [u8; KEY_LEN] = bytes.try_into().map_err(|_| SecretKeyError::Invalid)?;
        Ok(Self(bytes))
    }
}

/// Why a value couldn't be sealed or opened. Messages name the column, never
/// the value.
#[derive(Debug, Error)]
pub enum SealError {
    /// The value is sealed and there is no key
    #[error(
        "youtube_config.{column} is encrypted, but the server has no secret key: \
         set it again (or sign out) to replace it"
    )]
    KeyMissing {
        /// The column
        column: &'static str,
    },
    /// The value doesn't open with the key: another key sealed it, or it was
    /// changed
    #[error(
        "youtube_config.{column} doesn't decrypt with the server's secret key: \
         set it again (or sign out) to replace it"
    )]
    Corrupt {
        /// The column
        column: &'static str,
    },
    /// The operating system's random source failed while making a nonce
    #[error("Couldn't encrypt youtube_config.{column}: {source}")]
    Random {
        /// The column
        column: &'static str,
        /// The error
        source: std::io::Error,
    },
}

/// Whether `stored` is a sealed value.
#[must_use]
pub fn is_sealed(stored: &str) -> bool {
    stored.starts_with(SEALED_PREFIX)
}

/// Seals `plain` for `column` with `key`, or returns it as is without a key.
///
/// # Errors
///
/// * [`SealError::Random`] if the random source fails
pub fn seal(
    key: Option<&SecretKey>,
    column: &'static str,
    plain: &str,
) -> Result<String, SealError> {
    let Some(key) = key else {
        return Ok(plain.to_string());
    };
    let mut nonce = [0; NONCE_LEN];
    switchy_random::os_fill_bytes(&mut nonce)
        .map_err(|source| SealError::Random { column, source })?;
    let ciphertext = key
        .cipher()
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plain.as_bytes(),
                aad: column.as_bytes(),
            },
        )
        // Encrypting into a `Vec` only fails for messages longer than
        // XChaCha20 can count (256 GiB)
        .map_err(|_| SealError::Corrupt { column })?;

    let mut sealed = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    sealed.extend_from_slice(&nonce);
    sealed.extend_from_slice(&ciphertext);
    Ok(format!("{SEALED_PREFIX}{}", STANDARD.encode(sealed)))
}

/// Opens a value of `column`: a sealed value with `key`, a plain one as is.
///
/// # Errors
///
/// * [`SealError::KeyMissing`] if the value is sealed and there is no key
/// * [`SealError::Corrupt`] if it doesn't open with the key
pub fn open(
    key: Option<&SecretKey>,
    column: &'static str,
    stored: &str,
) -> Result<String, SealError> {
    let Some(encoded) = stored.strip_prefix(SEALED_PREFIX) else {
        return Ok(stored.to_string());
    };
    let key = key.ok_or(SealError::KeyMissing { column })?;
    let corrupt = || SealError::Corrupt { column };

    let sealed = STANDARD.decode(encoded).map_err(|_| corrupt())?;
    if sealed.len() < NONCE_LEN {
        return Err(corrupt());
    }
    let (nonce, ciphertext) = sealed.split_at(NONCE_LEN);
    let nonce = XNonce::try_from(nonce).map_err(|_| corrupt())?;
    let plain = key
        .cipher()
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext,
                aad: column.as_bytes(),
            },
        )
        .map_err(|_| corrupt())?;
    String::from_utf8(plain).map_err(|_| corrupt())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn key(byte: u8) -> SecretKey {
        SecretKey::from_bytes([byte; KEY_LEN])
    }

    #[test]
    fn sealed_values_open_with_their_key_and_column() {
        let key = key(7);
        let sealed = seal(Some(&key), "cookies", "secret-jar").unwrap();

        assert!(is_sealed(&sealed));
        assert!(!sealed.contains("secret-jar"), "{sealed}");
        assert_eq!(open(Some(&key), "cookies", &sealed).unwrap(), "secret-jar");

        // A new nonce each time
        let again = seal(Some(&key), "cookies", "secret-jar").unwrap();
        assert_ne!(sealed, again);
        assert_eq!(open(Some(&key), "cookies", &again).unwrap(), "secret-jar");

        // Empty values too
        let empty = seal(Some(&key), "cookies", "").unwrap();
        assert_eq!(open(Some(&key), "cookies", &empty).unwrap(), "");
    }

    #[test]
    fn without_a_key_values_stay_plain() {
        assert_eq!(seal(None, "cookies", "jar").unwrap(), "jar");
        assert_eq!(open(None, "cookies", "jar").unwrap(), "jar");
        // A plain value opens with a key too (stored before the key existed)
        assert_eq!(open(Some(&key(1)), "cookies", "jar").unwrap(), "jar");
        assert!(!is_sealed("jar"));
    }

    #[test]
    fn sealed_values_refuse_the_wrong_key_column_or_damage() {
        let sealed = seal(Some(&key(1)), "cookies", "secret-jar").unwrap();

        let error = open(None, "cookies", &sealed).unwrap_err();
        assert!(matches!(error, SealError::KeyMissing { column: "cookies" }));
        assert!(error.to_string().contains("youtube_config.cookies"));

        for (key, column, stored) in [
            (key(2), "cookies", sealed.clone()),
            (key(1), "oauth_access_token", sealed.clone()),
            (key(1), "cookies", format!("{sealed}AA")),
            (key(1), "cookies", format!("{SEALED_PREFIX}not base64!")),
            (key(1), "cookies", format!("{SEALED_PREFIX}AAAA")),
            (key(1), "cookies", {
                let mut bytes = STANDARD
                    .decode(sealed.strip_prefix(SEALED_PREFIX).unwrap())
                    .unwrap();
                *bytes.last_mut().unwrap() ^= 1;
                format!("{SEALED_PREFIX}{}", STANDARD.encode(bytes))
            }),
        ] {
            let error = open(Some(&key), column, &stored).unwrap_err();
            assert!(matches!(error, SealError::Corrupt { .. }), "{error:?}");
            assert!(!error.to_string().contains("secret-jar"));
        }
    }

    #[test]
    fn keys_parse_from_hex_and_base64() {
        let key = key(0xab);
        assert_eq!(key.to_hex(), "ab".repeat(32));
        assert_eq!(key.to_hex().parse::<SecretKey>().unwrap(), key);
        assert_eq!(
            format!("  {}\n", key.to_hex().to_uppercase())
                .parse::<SecretKey>()
                .unwrap(),
            key
        );
        assert_eq!(
            STANDARD.encode([0xab; 32]).parse::<SecretKey>().unwrap(),
            key
        );
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode([0xfb; 32])
                .parse::<SecretKey>()
                .unwrap(),
            SecretKey::from_bytes([0xfb; 32])
        );

        for invalid in ["", "abc", &"ab".repeat(31), &STANDARD.encode([1; 31]), "zz"] {
            assert!(
                matches!(invalid.parse::<SecretKey>(), Err(SecretKeyError::Invalid)),
                "{invalid}"
            );
        }
        assert_eq!(format!("{key:?}"), "SecretKey(<redacted>)");
    }

    #[test]
    fn generated_keys_differ() {
        assert_ne!(
            SecretKey::generate().unwrap(),
            SecretKey::generate().unwrap()
        );
    }

    #[test]
    fn key_files_are_created_once_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("secret.key");

        let created = SecretKey::load_or_create(&path).unwrap();
        let contents = std::fs::read_to_string(&path).unwrap();
        assert_eq!(contents, format!("{}\n", created.to_hex()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Loaded again, not replaced
        assert_eq!(SecretKey::load_or_create(&path).unwrap(), created);

        std::fs::write(&path, "not a key").unwrap();
        assert!(matches!(
            SecretKey::load_or_create(&path),
            Err(SecretKeyError::Invalid)
        ));

        // A directory where the file should be
        let error = SecretKey::load_or_create(dir.path()).unwrap_err();
        assert!(
            matches!(error, SecretKeyError::Io { action: "read", .. }),
            "{error:?}"
        );
    }

    #[test]
    #[serial_test::serial(youtube_env)]
    fn the_key_comes_from_the_environment() {
        switchy_env::simulator::remove_var(SECRET_KEY_ENV);
        assert!(SecretKey::from_env().unwrap().is_none());

        switchy_env::simulator::set_var(SECRET_KEY_ENV, "  ");
        assert!(SecretKey::from_env().unwrap().is_none());

        switchy_env::simulator::set_var(SECRET_KEY_ENV, &"0f".repeat(32));
        assert_eq!(
            SecretKey::from_env().unwrap(),
            Some(SecretKey::from_bytes([0x0f; 32]))
        );

        switchy_env::simulator::set_var(SECRET_KEY_ENV, "short");
        assert!(matches!(
            SecretKey::from_env(),
            Err(SecretKeyError::Invalid)
        ));
        switchy_env::simulator::remove_var(SECRET_KEY_ENV);
    }
}
