//! The relay's files: its key (so the address hosts are configured with
//! survives restarts) and its blocklist.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use switchy_p2p::{PeerId, SecretKey};

/// The relay's key from `path` (64 hex digits, surrounding whitespace
/// ignored), created there (readable by this user alone, on Unix) when
/// there is none.
///
/// # Errors
///
/// * [`io::ErrorKind::InvalidData`]: the file holds no key
/// * The file can't be read, or created, or no secure randomness is
///   available for a new key
pub fn load_or_create_key(path: &Path) -> io::Result<SecretKey> {
    if let Ok(text) = std::fs::read_to_string(path) {
        let text = text.trim();
        let bytes: Vec<u8> = (0..text.len())
            .step_by(2)
            .filter_map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
            .collect();
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} holds no relay key", path.display()),
            )
        })?;
        return Ok(SecretKey::from_bytes(&bytes));
    }
    let key = SecretKey::generate();
    let hex: String = key.to_bytes().iter().fold(String::new(), |mut hex, byte| {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| {
        io::Error::new(error.kind(), format!("create {}: {error}", path.display()))
    })?;
    io::Write::write_all(&mut file, hex.as_bytes())?;
    Ok(key)
}

/// The hosts a blocklist's text names: one key per line (hex or base32),
/// `#` starting a comment; lines that hold no key are skipped.
#[must_use]
pub fn parse_blocked(text: &str) -> BTreeSet<PeerId> {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .filter(|line| !line.is_empty())
        .filter_map(|line| line.parse().ok())
        .collect()
}

/// The hosts the blocklist at `path` names ([`parse_blocked`]).
///
/// # Errors
///
/// * The file can't be read
pub fn read_blocklist(path: &Path) -> io::Result<BTreeSet<PeerId>> {
    std::fs::read_to_string(path).map(|text| parse_blocked(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_file_is_its_key_in_hex() {
        let root = std::env::temp_dir().join(format!(
            "switchy-share-relay-key-{}",
            switchy_p2p::SecretKey::generate().public()
        ));
        let path = root.join("relay.key");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&path, format!("{}\n", "01".repeat(32))).unwrap();
        assert_eq!(load_or_create_key(&path).unwrap().to_bytes(), [1; 32]);
        std::fs::write(&path, "not a key").unwrap();
        let error = load_or_create_key(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().ends_with("holds no relay key"), "{error}");

        let fresh = root.join("keys").join("new.key");
        let key = load_or_create_key(&fresh).unwrap();
        assert_eq!(std::fs::read_to_string(&fresh).unwrap().len(), 64);
        assert_eq!(
            load_or_create_key(&fresh).unwrap().to_bytes(),
            key.to_bytes()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_blocklist_names_keys_with_comments() {
        let one = SecretKey::from_bytes(&[1; 32]).public();
        let two = SecretKey::from_bytes(&[2; 32]).public();
        let blocked = parse_blocked(&format!(
            "# reports\n{one}  # phishing\n\n   {two}\nnot-a-key\n"
        ));
        assert_eq!(blocked, [one, two].into_iter().collect());
        assert!(read_blocklist(Path::new("/nonexistent/blocklist")).is_err());
    }
}
