//! Reading a release's `SHA2-256SUMS` and hashing what is downloaded.

use std::{
    collections::BTreeMap,
    io::{self, Read as _, Write},
    path::Path,
};

use sha2::{Digest as _, Sha256};
use thiserror::Error;

/// A `SHA2-256SUMS` file that doesn't parse.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("line {line} of SHA2-256SUMS isn't '<sha256>  <file>'")]
pub struct ChecksumsError {
    /// The 1-based line number
    pub line: usize,
}

/// The files `text` (a `sha256sum`-style list: `<hex>  <file>`, or
/// `<hex> *<file>` in binary mode) lists, with their hashes in lowercase
/// hex.
///
/// # Errors
///
/// * [`ChecksumsError`] if a non-empty line has no 64-digit hex hash
///   followed by a file name
pub fn parse(text: &str) -> Result<BTreeMap<String, String>, ChecksumsError> {
    let mut sums = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let error = ChecksumsError { line: index + 1 };
        let (hash, name) = line
            .split_once(char::is_whitespace)
            .ok_or_else(|| error.clone())?;
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name);
        if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) || name.is_empty()
        {
            return Err(error);
        }
        sums.insert(name.to_string(), hash.to_ascii_lowercase());
    }
    Ok(sums)
}

/// A writer that hashes what passes through it and refuses to write more
/// than a limit.
#[derive(Debug)]
pub struct HashingWriter<W> {
    inner: W,
    hasher: Sha256,
    written: u64,
    limit: u64,
    exceeded: bool,
}

impl<W: Write> HashingWriter<W> {
    /// Wraps `inner`, accepting at most `limit` bytes.
    #[must_use]
    pub fn new(inner: W, limit: u64) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            written: 0,
            limit,
            exceeded: false,
        }
    }

    /// How many bytes were written.
    #[must_use]
    pub const fn written(&self) -> u64 {
        self.written
    }

    /// Whether a write was refused for going over the limit.
    #[must_use]
    pub const fn exceeded(&self) -> bool {
        self.exceeded
    }

    /// The writer, and the SHA-256 of everything written in lowercase hex.
    #[must_use]
    pub fn finish(self) -> (W, String) {
        (self.inner, hex::encode(self.hasher.finalize()))
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        if self.written.saturating_add(len) > self.limit {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("more than {} bytes", self.limit),
            ));
        }
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        self.written += u64::try_from(written).unwrap_or(u64::MAX);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The SHA-256 of the file at `path` in lowercase hex.
///
/// # Errors
///
/// * If the file can't be read
pub fn file_sha256(path: &Path) -> io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// The SHA-256 of `bytes` in lowercase hex.
#[must_use]
pub fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn sums_parse_in_text_and_binary_mode() {
        let text = format!(
            "{EMPTY}  yt-dlp\n{}  yt-dlp_linux\n\n{} *yt-dlp.exe\n",
            "AB".repeat(32),
            "cd".repeat(32)
        );
        let sums = parse(&text).unwrap();
        assert_eq!(sums.len(), 3);
        assert_eq!(sums["yt-dlp"], EMPTY);
        assert_eq!(sums["yt-dlp_linux"], "ab".repeat(32));
        assert_eq!(sums["yt-dlp.exe"], "cd".repeat(32));
        assert_eq!(parse("").unwrap(), BTreeMap::new());
    }

    #[test]
    fn malformed_sums_name_the_line() {
        for (text, line) in [
            ("nothex  yt-dlp", 1),
            (&format!("{EMPTY}  yt-dlp\n{EMPTY}"), 2),
            (&format!("{EMPTY}0  yt-dlp"), 1),
            (&format!("{}  yt-dlp", "g".repeat(64)), 1),
            (&format!("\n\n{EMPTY} *"), 3),
        ] {
            assert_eq!(parse(text), Err(ChecksumsError { line }), "{text}");
        }
        assert_eq!(
            ChecksumsError { line: 4 }.to_string(),
            "line 4 of SHA2-256SUMS isn't '<sha256>  <file>'"
        );
    }

    #[test]
    fn the_writer_hashes_and_bounds_what_it_writes() {
        let mut writer = HashingWriter::new(Vec::new(), 5);
        writer.write_all(b"abc").unwrap();
        writer.write_all(b"de").unwrap();
        writer.flush().unwrap();
        assert_eq!(writer.written(), 5);
        assert!(!writer.exceeded());
        let error = writer.write_all(b"f").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert!(writer.exceeded());
        let (bytes, hash) = writer.finish();
        assert_eq!(bytes, b"abcde");
        assert_eq!(hash, sha256(b"abcde"));
        assert_eq!(sha256(b""), EMPTY);
    }

    #[test]
    fn files_hash_like_their_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let bytes = vec![7_u8; 200_000];
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(file_sha256(&path).unwrap(), sha256(&bytes));
        assert_eq!(
            file_sha256(&dir.path().join("missing")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
