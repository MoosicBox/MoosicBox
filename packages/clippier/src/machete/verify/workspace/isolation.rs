//! Isolation directory for workspace capture: temporary, or persistent across runs.
//!
//! A persistent directory keeps the isolated Cargo home and target directory at
//! stable paths so Cargo's own freshness tracking can reuse dependency builds.
//! It lives in the system temporary directory, keyed by checkout, because the
//! scratch project must have no ancestor Cargo manifest or configuration.
//! Workspace members still recompile on every run (the capture wrapper path is
//! unique per run), so compiler evidence is never reused. An exclusive lock
//! serializes concurrent runs sharing the directory.
use super::super::BoxError;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Entries recreated on every run; everything else (Cargo home, target) persists.
const PER_RUN: [&str; 4] = ["project", "invocations", "home", "tmp"];

/// Create (0700) or accept `path` only if it is a non-symlink directory owned
/// by the current user and inaccessible to others.
fn private_directory(path: &Path) -> Result<bool, BoxError> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    if fs::symlink_metadata(path).is_err() {
        // Losing a creation race is fine: the checks below decide.
        let _ = fs::DirBuilder::new().mode(0o700).create(path);
    }
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(false);
    };
    // The owner of a file this process just created is its effective user.
    let probe = tempfile::NamedTempFile::new()?;
    let user = probe.as_file().metadata()?.uid();
    Ok(metadata.is_dir()
        && !metadata.file_type().is_symlink()
        && metadata.uid() == user
        // No group or other permission bits.
        && metadata.permissions().mode().trailing_zeros() >= 6)
}

pub(super) enum Isolation {
    Temporary(tempfile::TempDir),
    Persistent {
        path: PathBuf,
        // Held for the whole capture; released on drop.
        _lock: fs::File,
    },
}

impl Isolation {
    /// The reused directory, when persistent.
    pub(super) fn persistent(&self) -> Option<&Path> {
        match self {
            Self::Temporary(_) => None,
            Self::Persistent { path, .. } => Some(path),
        }
    }

    pub(super) fn path(&self) -> &Path {
        match self {
            Self::Temporary(directory) => directory.path(),
            Self::Persistent { path, .. } => path,
        }
    }

    /// Directory reused across runs for the checkout at `root`.
    pub(super) fn persistent_path(root: &Path) -> PathBuf {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;
        let digest = Sha256::digest(root.as_os_str().as_encoded_bytes());
        let key = digest.iter().take(8).fold(String::new(), |mut key, byte| {
            let _ = write!(key, "{byte:02x}");
            key
        });
        std::env::temp_dir().join(format!("clippier-machete-{key}"))
    }

    /// Open a fresh temporary directory, or lock and reset `persistent`.
    ///
    /// A persistent directory must be a real directory owned by the current
    /// user with no access for others; otherwise a temporary one is used.
    ///
    /// # Errors
    /// * Directory creation, locking or per-run cleanup failures.
    pub(super) fn open(
        persistent: Option<&Path>,
        progress: &mut dyn FnMut(super::super::super::MacheteProgress),
    ) -> Result<Self, BoxError> {
        let Some(path) = persistent else {
            return Ok(Self::Temporary(tempfile::tempdir()?));
        };
        if !private_directory(path)? {
            return Ok(Self::Temporary(tempfile::tempdir()?));
        }
        let path = path.to_owned();
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.join(".lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                progress(super::super::super::MacheteProgress::Compiler {
                    phase: format!("Waiting for another machete run using {}", path.display()),
                });
                lock.lock()?;
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        for name in PER_RUN {
            let entry = path.join(name);
            if entry.exists() {
                fs::remove_dir_all(&entry)?;
            }
        }
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("capture-rustc-"))
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(Self::Persistent { path, _lock: lock })
    }
}
