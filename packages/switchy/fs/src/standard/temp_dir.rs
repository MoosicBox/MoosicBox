//! Native temporary files and directories, with explicit lifetimes.
//!
//! Every name is `prefix`, then random alphanumeric characters drawn from the operating
//! system's entropy source (`switchy_random::os_fill_bytes`), then `suffix`. Creation is
//! exclusive (`O_EXCL` / `CREATE_NEW`) and retried with a fresh name when one exists, so an
//! existing file is never opened or replaced. Files are created owner-only (`0600`) and
//! directories `0700` on Unix unless [`Builder::permissions`] says otherwise.
//!
//! Lifetimes are explicit: a [`TempDir`], [`NamedTempFile`] or [`TempPath`] removes what it
//! created when dropped, unless kept ([`TempDir::keep`], [`NamedTempFile::keep`],
//! [`Builder::disable_cleanup`]) or published ([`NamedTempFile::persist`]). Anonymous files
//! ([`tempfile`]) have no name once created and vanish with their last handle.

use std::{
    ffi::{OsStr, OsString},
    fmt,
    fs::{File, OpenOptions, Permissions},
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Deref,
    path::{Path, PathBuf},
};

/// Characters of a name's random part.
const NAME_CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Names tried before giving up when every candidate already exists.
const MAX_ATTEMPTS: u32 = 1 << 16;

/// The default name prefix.
const DEFAULT_PREFIX: &str = ".tmp";

/// The default number of random characters.
const DEFAULT_RAND: usize = 6;

/// `rand` random characters, unbiased (rejecting bytes past the largest multiple of 62).
fn random_chars(rand: usize) -> io::Result<String> {
    const LIMIT: u8 = 248; // 4 * 62
    let mut name = String::with_capacity(rand);
    let mut bytes = [0_u8; 32];
    while name.len() < rand {
        switchy_random::os_fill_bytes(&mut bytes)?;
        for &byte in &bytes {
            if name.len() == rand {
                break;
            }
            if byte < LIMIT {
                name.push(char::from(NAME_CHARS[usize::from(byte) % NAME_CHARS.len()]));
            }
        }
    }
    Ok(name)
}

fn temp_name(prefix: &OsStr, suffix: &OsStr, rand: usize) -> io::Result<OsString> {
    let mut name = OsString::with_capacity(prefix.len() + rand + suffix.len());
    name.push(prefix);
    name.push(random_chars(rand)?);
    name.push(suffix);
    Ok(name)
}

/// Absolute `dir`, so a temporary path stays valid if the working directory changes.
fn absolute(dir: &Path) -> io::Result<PathBuf> {
    if dir.is_absolute() {
        Ok(dir.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(dir))
    }
}

/// Calls `create` with fresh candidate paths in `dir` until one does not exist yet.
fn create_unique<R>(
    dir: &Path,
    prefix: &OsStr,
    suffix: &OsStr,
    rand: usize,
    mut create: impl FnMut(PathBuf) -> io::Result<R>,
) -> io::Result<R> {
    let dir = absolute(dir)?;
    let attempts = if rand == 0 { 1 } else { MAX_ATTEMPTS };
    for _ in 0..attempts {
        let path = dir.join(temp_name(prefix, suffix, rand)?);
        match create(path) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && rand > 0 => {}
            // Windows reports a name held by a directory, or pending deletion, as denied.
            #[cfg(windows)]
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied && rand > 0 => {}
            result => return result,
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many temporary files exist",
    ))
}

/// Options for a new exclusive, owner-only file.
fn exclusive_options(permissions: Option<&Permissions>, append: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create_new(true)
        .append(append);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        options.mode(permissions.map_or(0o600, Permissions::mode));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_WRITE: u32 = 0x2;
        const FILE_SHARE_DELETE: u32 = 0x4;
        const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
        // Shared for deletion, so the file can be renamed or removed while open.
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .attributes(FILE_ATTRIBUTE_TEMPORARY);
        let _ = permissions;
    }
    #[cfg(not(any(unix, windows)))]
    let _ = permissions;
    options
}

/// Creates the directory `path`, failing if it exists, owner-only unless `permissions` says
/// otherwise.
fn create_dir(path: &Path, permissions: Option<&Permissions>) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        std::fs::DirBuilder::new()
            .mode(permissions.map_or(0o700, Permissions::mode))
            .create(path)
    }
    #[cfg(not(unix))]
    {
        let _ = permissions;
        std::fs::DirBuilder::new().create(path)
    }
}

/// Builder for temporary files and directories: name parts, permissions and cleanup.
#[derive(Debug, Clone)]
pub struct Builder {
    prefix: OsString,
    suffix: OsString,
    rand_bytes: usize,
    permissions: Option<Permissions>,
    keep: bool,
    append: bool,
}

impl Default for Builder {
    fn default() -> Self {
        Self::new()
    }
}

impl Builder {
    /// A builder with the defaults: prefix `.tmp`, six random characters, no suffix,
    /// owner-only permissions, removed when dropped.
    #[must_use]
    pub fn new() -> Self {
        Self {
            prefix: OsString::from(DEFAULT_PREFIX),
            suffix: OsString::new(),
            rand_bytes: DEFAULT_RAND,
            permissions: None,
            keep: false,
            append: false,
        }
    }

    /// Sets the name prefix.
    pub fn prefix<S: AsRef<OsStr> + ?Sized>(&mut self, prefix: &S) -> &mut Self {
        prefix.as_ref().clone_into(&mut self.prefix);
        self
    }

    /// Sets the name suffix.
    pub fn suffix<S: AsRef<OsStr> + ?Sized>(&mut self, suffix: &S) -> &mut Self {
        suffix.as_ref().clone_into(&mut self.suffix);
        self
    }

    /// Sets the number of random characters (0: the name is exactly prefix and suffix, tried
    /// once).
    pub const fn rand_bytes(&mut self, rand: usize) -> &mut Self {
        self.rand_bytes = rand;
        self
    }

    /// Creates with these permissions instead of owner-only (Unix modes; ignored elsewhere).
    pub const fn permissions(&mut self, permissions: Permissions) -> &mut Self {
        self.permissions = Some(permissions);
        self
    }

    /// Opens files in append mode.
    pub const fn append(&mut self, append: bool) -> &mut Self {
        self.append = append;
        self
    }

    /// Keeps what is created instead of removing it when dropped.
    pub const fn disable_cleanup(&mut self, disable_cleanup: bool) -> &mut Self {
        self.keep = disable_cleanup;
        self
    }

    /// Alias of [`disable_cleanup`](Self::disable_cleanup).
    pub const fn keep(&mut self, keep: bool) -> &mut Self {
        self.disable_cleanup(keep)
    }

    /// Creates a named temporary file in the system temporary directory.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn tempfile(&self) -> io::Result<NamedTempFile> {
        self.tempfile_in(std::env::temp_dir())
    }

    /// Creates a named temporary file in `dir`.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn tempfile_in<P: AsRef<Path>>(&self, dir: P) -> io::Result<NamedTempFile> {
        let options = exclusive_options(self.permissions.as_ref(), self.append);
        self.make_in(dir, |path| options.open(path))
    }

    /// Creates a temporary directory in the system temporary directory.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn tempdir(&self) -> io::Result<TempDir> {
        self.tempdir_in(std::env::temp_dir())
    }

    /// Creates a temporary directory in `dir`.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn tempdir_in<P: AsRef<Path>>(&self, dir: P) -> io::Result<TempDir> {
        let path = create_unique(
            dir.as_ref(),
            &self.prefix,
            &self.suffix,
            self.rand_bytes,
            |path| create_dir(&path, self.permissions.as_ref()).map(|()| path),
        )?;
        Ok(TempDir {
            path: Some(path),
            keep: self.keep,
        })
    }

    /// Creates a named temporary file in the system temporary directory with `make`, which
    /// must create `path` exclusively (failing with `AlreadyExists` if it exists).
    ///
    /// # Errors
    ///
    /// * `make` failed, or entropy for its name was unavailable.
    pub fn make<F, M: FnMut(&Path) -> io::Result<F>>(
        &self,
        make: M,
    ) -> io::Result<NamedTempFile<F>> {
        self.make_in(std::env::temp_dir(), make)
    }

    /// Creates a named temporary file in `dir` with `make`, which must create `path`
    /// exclusively (failing with `AlreadyExists` if it exists).
    ///
    /// # Errors
    ///
    /// * `make` failed, or entropy for its name was unavailable.
    pub fn make_in<F, P: AsRef<Path>, M: FnMut(&Path) -> io::Result<F>>(
        &self,
        dir: P,
        mut make: M,
    ) -> io::Result<NamedTempFile<F>> {
        create_unique(
            dir.as_ref(),
            &self.prefix,
            &self.suffix,
            self.rand_bytes,
            |path| {
                let file = make(&path)?;
                Ok(NamedTempFile {
                    path: TempPath {
                        path: Some(path),
                        keep: self.keep,
                    },
                    file,
                })
            },
        )
    }
}

/// A directory removed (with its contents) when dropped, unless kept.
pub struct TempDir {
    /// `None` once kept or closed.
    path: Option<PathBuf>,
    keep: bool,
}

impl TempDir {
    /// Creates a temporary directory in the system temporary directory.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn new() -> io::Result<Self> {
        Builder::new().tempdir()
    }

    /// Creates a temporary directory in `dir`.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn new_in<P: AsRef<Path>>(dir: P) -> io::Result<Self> {
        Builder::new().tempdir_in(dir)
    }

    /// Creates a temporary directory whose name starts with `prefix`.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn with_prefix<S: AsRef<OsStr>>(prefix: S) -> io::Result<Self> {
        Builder::new().prefix(&prefix).tempdir()
    }

    /// Creates a temporary directory whose name ends with `suffix`.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn with_suffix<S: AsRef<OsStr>>(suffix: S) -> io::Result<Self> {
        Builder::new().suffix(&suffix).tempdir()
    }

    /// Creates a temporary directory in `dir` whose name starts with `prefix`.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn with_prefix_in<S: AsRef<OsStr>, P: AsRef<Path>>(prefix: S, dir: P) -> io::Result<Self> {
        Builder::new().prefix(&prefix).tempdir_in(dir)
    }

    /// Creates a temporary directory in `dir` whose name ends with `suffix`.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn with_suffix_in<S: AsRef<OsStr>, P: AsRef<Path>>(suffix: S, dir: P) -> io::Result<Self> {
        Builder::new().suffix(&suffix).tempdir_in(dir)
    }

    /// The directory's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or_else(|| Path::new(""))
    }

    /// Keeps the directory, returning its path; it is no longer removed.
    #[must_use]
    pub fn keep(mut self) -> PathBuf {
        self.path.take().unwrap_or_default()
    }

    /// Deprecated alias for [`keep`](Self::keep).
    #[deprecated(since = "0.2.0", note = "use TempDir::keep()")]
    #[must_use]
    pub fn into_path(self) -> PathBuf {
        self.keep()
    }

    /// Keeps (`true`) or again removes (`false`) the directory when dropped.
    pub const fn disable_cleanup(&mut self, disable_cleanup: bool) {
        self.keep = disable_cleanup;
    }

    /// Removes the directory and its contents now, reporting failure.
    ///
    /// # Errors
    ///
    /// * The directory could not be removed.
    pub fn close(mut self) -> io::Result<()> {
        match self.path.take() {
            Some(path) if !self.keep => std::fs::remove_dir_all(path),
            _ => Ok(()),
        }
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl fmt::Debug for TempDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TempDir")
            .field("path", &self.path())
            .finish_non_exhaustive()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Some(path) = self.path.take()
            && !self.keep
        {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// The path of a temporary file, removed when dropped unless kept or persisted.
pub struct TempPath {
    /// `None` once kept, persisted or closed.
    path: Option<PathBuf>,
    keep: bool,
}

impl TempPath {
    fn take(&mut self) -> PathBuf {
        self.path.take().unwrap_or_default()
    }

    /// Moves the file to `new_path`, replacing any file there.
    ///
    /// # Errors
    ///
    /// * The rename failed; the error returns this path, still temporary.
    pub fn persist<P: AsRef<Path>>(mut self, new_path: P) -> Result<(), PathPersistError> {
        match std::fs::rename(&*self, new_path.as_ref()) {
            Ok(()) => {
                self.take();
                Ok(())
            }
            Err(error) => Err(PathPersistError { error, path: self }),
        }
    }

    /// Moves the file to `new_path`, failing (`AlreadyExists`) if anything exists there.
    ///
    /// # Errors
    ///
    /// * The destination exists, or the move failed; the error returns this path.
    pub fn persist_noclobber<P: AsRef<Path>>(
        mut self,
        new_path: P,
    ) -> Result<(), PathPersistError> {
        match rename_noclobber(&self, new_path.as_ref()) {
            Ok(()) => {
                self.take();
                Ok(())
            }
            Err(error) => Err(PathPersistError { error, path: self }),
        }
    }

    /// Keeps the file at its temporary path, returning the path.
    ///
    /// # Errors
    ///
    /// * Never; kept fallible for callers written against fallible keeping.
    pub fn keep(mut self) -> Result<PathBuf, PathPersistError> {
        Ok(self.take())
    }

    /// Removes the file now, reporting failure.
    ///
    /// # Errors
    ///
    /// * The file could not be removed.
    pub fn close(mut self) -> io::Result<()> {
        let keep = self.keep;
        let path = self.take();
        if keep {
            Ok(())
        } else {
            std::fs::remove_file(path)
        }
    }

    /// Keeps (`true`) or again removes (`false`) the file when dropped.
    pub const fn disable_cleanup(&mut self, disable_cleanup: bool) {
        self.keep = disable_cleanup;
    }
}

impl Deref for TempPath {
    type Target = Path;

    fn deref(&self) -> &Path {
        self.path.as_deref().unwrap_or_else(|| Path::new(""))
    }
}

impl AsRef<Path> for TempPath {
    fn as_ref(&self) -> &Path {
        self
    }
}

impl AsRef<OsStr> for TempPath {
    fn as_ref(&self) -> &OsStr {
        self.as_os_str()
    }
}

impl fmt::Debug for TempPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        if let Some(path) = self.path.take()
            && !self.keep
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Moves `from` to `to` unless `to` exists.
fn rename_noclobber(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        crate::native::rename_noreplace(rustix::fs::CWD, from, rustix::fs::CWD, to)
    }
    #[cfg(not(unix))]
    {
        // A hard link fails if `to` exists; the temporary name is then removed.
        std::fs::hard_link(from, to)?;
        std::fs::remove_file(from)
    }
}

/// A named temporary file: its open handle and its [`TempPath`].
pub struct NamedTempFile<F = File> {
    path: TempPath,
    file: F,
}

impl NamedTempFile<File> {
    /// Creates a named temporary file in the system temporary directory.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn new() -> io::Result<Self> {
        Builder::new().tempfile()
    }

    /// Creates a named temporary file in `dir`.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn new_in<P: AsRef<Path>>(dir: P) -> io::Result<Self> {
        Builder::new().tempfile_in(dir)
    }

    /// Creates a named temporary file whose name starts with `prefix`.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn with_prefix<S: AsRef<OsStr>>(prefix: S) -> io::Result<Self> {
        Builder::new().prefix(&prefix).tempfile()
    }

    /// Creates a named temporary file in `dir` whose name starts with `prefix`.
    ///
    /// # Errors
    ///
    /// * Creation failed, or entropy for its name was unavailable.
    pub fn with_prefix_in<S: AsRef<OsStr>, P: AsRef<Path>>(prefix: S, dir: P) -> io::Result<Self> {
        Builder::new().prefix(&prefix).tempfile_in(dir)
    }

    /// Opens the file again, as a separate handle (read and write).
    ///
    /// # Errors
    ///
    /// * The file could not be opened.
    pub fn reopen(&self) -> io::Result<File> {
        OpenOptions::new().read(true).write(true).open(self.path())
    }
}

impl<F> NamedTempFile<F> {
    /// The file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The open file.
    #[must_use]
    pub const fn as_file(&self) -> &F {
        &self.file
    }

    /// The open file, mutably.
    pub const fn as_file_mut(&mut self) -> &mut F {
        &mut self.file
    }

    /// Removes the file now, reporting failure.
    ///
    /// # Errors
    ///
    /// * The file could not be removed.
    pub fn close(self) -> io::Result<()> {
        let Self { path, file } = self;
        drop(file);
        path.close()
    }

    /// Moves the file to `new_path`, replacing any file there, and returns the open file.
    ///
    /// # Errors
    ///
    /// * The rename failed; the error returns this temporary file intact.
    pub fn persist<P: AsRef<Path>>(self, new_path: P) -> Result<F, PersistError<F>> {
        let (file, path) = self.into_parts();
        match path.persist(new_path) {
            Ok(()) => Ok(file),
            Err(PathPersistError { error, path }) => Err(PersistError {
                error,
                file: Self { path, file },
            }),
        }
    }

    /// Moves the file to `new_path`, failing (`AlreadyExists`) if anything exists there, and
    /// returns the open file.
    ///
    /// # Errors
    ///
    /// * The destination exists, or the move failed; the error returns this temporary file.
    pub fn persist_noclobber<P: AsRef<Path>>(self, new_path: P) -> Result<F, PersistError<F>> {
        let (file, path) = self.into_parts();
        match path.persist_noclobber(new_path) {
            Ok(()) => Ok(file),
            Err(PathPersistError { error, path }) => Err(PersistError {
                error,
                file: Self { path, file },
            }),
        }
    }

    /// Keeps the file at its temporary path, returning the open file and the path.
    ///
    /// # Errors
    ///
    /// * Never; kept fallible for callers written against fallible keeping.
    pub fn keep(self) -> Result<(F, PathBuf), PersistError<F>> {
        let (file, mut path) = self.into_parts();
        Ok((file, path.take()))
    }

    /// Keeps (`true`) or again removes (`false`) the file when dropped.
    pub const fn disable_cleanup(&mut self, disable_cleanup: bool) {
        self.path.disable_cleanup(disable_cleanup);
    }

    /// Closes the file, keeping its [`TempPath`] (which still removes it when dropped).
    #[must_use]
    pub fn into_temp_path(self) -> TempPath {
        self.into_parts().1
    }

    /// The open file and its [`TempPath`], separately.
    #[must_use]
    pub fn into_parts(self) -> (F, TempPath) {
        let Self { path, file } = self;
        (file, path)
    }

    /// The open file; its path is removed now (the file lives on while open, on Unix).
    #[must_use]
    pub fn into_file(self) -> F {
        self.into_parts().0
    }
}

impl<F> fmt::Debug for NamedTempFile<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NamedTempFile({:?})", self.path())
    }
}

impl<F> AsRef<Path> for NamedTempFile<F> {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl<F> AsRef<OsStr> for NamedTempFile<F> {
    fn as_ref(&self) -> &OsStr {
        self.path().as_os_str()
    }
}

impl<F: Read> Read for NamedTempFile<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl<F: Write> Write for NamedTempFile<F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl<F: Seek> Seek for NamedTempFile<F> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

#[cfg(unix)]
impl<F: std::os::fd::AsFd> std::os::fd::AsFd for NamedTempFile<F> {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.file.as_fd()
    }
}

#[cfg(unix)]
impl<F: std::os::fd::AsRawFd> std::os::fd::AsRawFd for NamedTempFile<F> {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.file.as_raw_fd()
    }
}

/// A failed [`NamedTempFile::persist`]: the error, and the temporary file, still intact.
pub struct PersistError<F = File> {
    /// Why the move failed.
    pub error: io::Error,
    /// The temporary file, still temporary.
    pub file: NamedTempFile<F>,
}

impl<F> fmt::Debug for PersistError<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PersistError({:?})", self.error)
    }
}

impl<F> fmt::Display for PersistError<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "failed to persist temporary file: {}", self.error)
    }
}

impl<F> std::error::Error for PersistError<F> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

impl<F> From<PersistError<F>> for io::Error {
    fn from(error: PersistError<F>) -> Self {
        error.error
    }
}

/// A failed [`TempPath::persist`]: the error, and the path, still temporary.
pub struct PathPersistError {
    /// Why the move failed.
    pub error: io::Error,
    /// The path, still temporary.
    pub path: TempPath,
}

impl fmt::Debug for PathPersistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PathPersistError({:?})", self.error)
    }
}

impl fmt::Display for PathPersistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "failed to persist temporary file path: {}", self.error)
    }
}

impl std::error::Error for PathPersistError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

impl From<PathPersistError> for io::Error {
    fn from(error: PathPersistError) -> Self {
        error.error
    }
}

/// Creates an anonymous temporary file in the system temporary directory: it has no name
/// once this returns and is removed when its last handle closes.
///
/// # Errors
///
/// * Creation failed, or entropy for its name was unavailable.
pub fn tempfile() -> io::Result<File> {
    tempfile_in(std::env::temp_dir())
}

/// Creates an anonymous temporary file in `dir` (see [`tempfile`]).
///
/// # Errors
///
/// * Creation failed, or entropy for its name was unavailable.
pub fn tempfile_in<P: AsRef<Path>>(dir: P) -> io::Result<File> {
    let prefix = OsStr::new(DEFAULT_PREFIX);
    create_unique(dir.as_ref(), prefix, OsStr::new(""), DEFAULT_RAND, |path| {
        #[cfg(windows)]
        let options = {
            use std::os::windows::fs::OpenOptionsExt as _;
            const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
            let mut options = exclusive_options(None, false);
            options.custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
            options
        };
        #[cfg(not(windows))]
        let options = exclusive_options(None, false);
        let file = options.open(&path)?;
        #[cfg(not(windows))]
        {
            // Unlinked at once: only the handle remains.
            if let Err(error) = std::fs::remove_file(&path) {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
        }
        Ok(file)
    })
}

/// Creates a temporary directory in the system temporary directory.
///
/// # Errors
///
/// * Creation failed, or entropy for its name was unavailable.
pub fn tempdir() -> io::Result<TempDir> {
    TempDir::new()
}

/// Creates a temporary directory in `dir`.
///
/// # Errors
///
/// * Creation failed, or entropy for its name was unavailable.
pub fn tempdir_in<P: AsRef<Path>>(dir: P) -> io::Result<TempDir> {
    TempDir::new_in(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_have_the_parts_and_differ() {
        let a = temp_name(OsStr::new("pre-"), OsStr::new("-s"), 10).unwrap();
        let b = temp_name(OsStr::new("pre-"), OsStr::new("-s"), 10).unwrap();
        let a = a.to_str().unwrap();
        assert!(a.starts_with("pre-") && a.ends_with("-s") && a.len() == 16);
        assert!(a[4..14].bytes().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, b.to_str().unwrap());
    }

    #[test]
    fn tempdir_is_private_and_removed_on_drop() {
        let dir = tempdir().unwrap();
        let path = dir.path().to_path_buf();
        assert!(path.is_absolute() && path.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        std::fs::write(path.join("inner"), b"x").unwrap();
        drop(dir);
        assert!(!path.exists());
    }

    #[test]
    fn kept_and_disabled_directories_stay() {
        let parent = tempdir().unwrap();
        let kept = Builder::new()
            .prefix("k-")
            .tempdir_in(parent.path())
            .unwrap()
            .keep();
        assert!(kept.is_dir());
        assert!(
            kept.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("k-")
        );
        let mut disabled = TempDir::new_in(parent.path()).unwrap();
        disabled.disable_cleanup(true);
        let path = disabled.path().to_path_buf();
        drop(disabled);
        assert!(path.is_dir());
        let builder_kept = Builder::new()
            .disable_cleanup(true)
            .tempdir_in(parent.path())
            .unwrap();
        let path = builder_kept.path().to_path_buf();
        drop(builder_kept);
        assert!(path.is_dir());
        TempDir::new_in(parent.path()).unwrap().close().unwrap();
    }

    #[test]
    fn named_file_is_private_writable_and_removed() {
        let dir = tempdir().unwrap();
        let mut file = NamedTempFile::new_in(dir.path()).unwrap();
        let path = file.path().to_path_buf();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        file.write_all(b"hello").unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut text = String::new();
        file.reopen().unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "hello");
        drop(file);
        assert!(!path.exists());
    }

    #[test]
    fn persist_replaces_and_noclobber_refuses() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"old").unwrap();

        let mut file = NamedTempFile::new_in(dir.path()).unwrap();
        file.write_all(b"new").unwrap();
        let staged = file.path().to_path_buf();
        file.persist(&target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert!(!staged.exists());

        let file = NamedTempFile::new_in(dir.path()).unwrap();
        let staged = file.path().to_path_buf();
        let error = file.persist_noclobber(&target).unwrap_err();
        assert_eq!(error.error.kind(), io::ErrorKind::AlreadyExists);
        assert!(
            staged.exists(),
            "the failed persist returns the file intact"
        );
        drop(error);
        assert!(!staged.exists());

        let path = NamedTempFile::new_in(dir.path()).unwrap().into_temp_path();
        let fresh = dir.path().join("fresh");
        path.persist_noclobber(&fresh).unwrap();
        assert!(fresh.exists());
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
    }

    #[test]
    fn keep_leaves_the_file() {
        let dir = tempdir().unwrap();
        let (_file, path) = NamedTempFile::new_in(dir.path()).unwrap().keep().unwrap();
        assert!(path.exists());
    }

    #[test]
    fn make_in_creates_with_the_callback() {
        let dir = tempdir().unwrap();
        let made = Builder::new()
            .prefix("made-")
            .suffix("-bin")
            .make_in(dir.path(), |path| {
                std::fs::write(path, b"made")?;
                Ok(path.to_path_buf())
            })
            .unwrap();
        assert_eq!(std::fs::read(made.as_file()).unwrap(), b"made");
        let name = made
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(name.starts_with("made-") && name.ends_with("-bin"));
    }

    #[test]
    fn exact_name_is_tried_once() {
        let dir = tempdir().unwrap();
        let mut builder = Builder::new();
        builder.prefix("fixed").rand_bytes(0);
        let first = builder.tempfile_in(dir.path()).unwrap();
        assert_eq!(first.path(), dir.path().join("fixed"));
        let error = builder.tempfile_in(dir.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn anonymous_file_has_no_name() {
        let dir = tempdir().unwrap();
        let mut file = tempfile_in(dir.path()).unwrap();
        file.write_all(b"data").unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "data");
        #[cfg(not(windows))]
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
