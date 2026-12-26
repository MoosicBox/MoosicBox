//! Files being downloaded, kept apart from the finished ones.
//!
//! A download is written to a temporary file beside its target and renamed into place once
//! it is complete, so the target is only ever a whole file: the one that was there before,
//! or the new one. The temporary files are hidden, and named so that neither a library scan
//! nor a search for cover images takes them for media.
//!
//! What's fetched is kept when a download stops, with a record of what it is part of (which
//! item, and its length and validators at the source), so a later attempt, even after a
//! restart, continues it only with the same content.
//!
//! One download at a time writes them: a lock in this process, and one on a file beside
//! them for another server with the same download folder, where the file system has locks.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{File, TryLockError},
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, PoisonError},
    time::Duration,
};

use moosicbox_files::files::remote::ContentIdentity;
use serde::{Deserialize, Serialize};
use switchy_async::sync::{Mutex, OwnedMutexGuard};
use switchy_fs::unsync as fs;

use crate::db::models::DownloadOutcome;

/// The longest target name (in bytes) a temporary file is named after as it is: file
/// systems take names of up to 255.
const MAX_NAME_LEN: usize = 200;

/// How often another server's lock is looked at again.
const LOCK_POLL: Duration = Duration::from_millis(500);

/// How long to wait before each further try to rename a file another program has open.
const RENAME_DELAYS: [Duration; 6] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(1600),
    Duration::from_millis(2000),
];

/// The targets being downloaded to, by any queue: profiles can share a download folder.
/// Lowercased, since a disk may take names that differ in case only for the same file.
static TARGETS: LazyLock<std::sync::Mutex<BTreeMap<String, Arc<Mutex<()>>>>> =
    LazyLock::new(|| std::sync::Mutex::new(BTreeMap::new()));

fn target_lock(target: &Path) -> Arc<Mutex<()>> {
    let mut targets = TARGETS.lock().unwrap_or_else(PoisonError::into_inner);
    // Those nobody holds or waits for are done with
    targets.retain(|_, lock| Arc::strong_count(lock) > 1);
    let target = target.to_string_lossy().to_lowercase();
    targets.entry(target).or_default().clone()
}

/// A lock no other process has, or `None` where files can't be locked.
type FileLock = Option<File>;

/// Whether `file` is still what's at `path`: whoever had the lock before may have removed
/// it since it was opened.
#[cfg(unix)]
fn is_at(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let (Ok(file), Ok(there)) = (file.metadata(), std::fs::metadata(path)) else {
        return false;
    };
    (file.dev(), file.ino()) == (there.dev(), there.ino())
}

/// Whether `file` is still what's at `path`, as far as can be told: there is a file.
#[cfg(not(unix))]
fn is_at(_file: &File, path: &Path) -> bool {
    path.exists()
}

/// Locks the file at `path`, creating it. `Err` when another process has it.
///
/// Not every file system has locks: without one, the download goes on. So it does where a file
/// that's open never looks like the one at its path, as on some network file systems.
fn try_lock_file(path: &Path) -> Result<FileLock, ()> {
    /// How often another process may remove the file while it's being locked.
    const ATTEMPTS: usize = 16;

    for _ in 0..ATTEMPTS {
        let file = match File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
        {
            Ok(file) => file,
            Err(e) => {
                log::debug!("Can't create the lock {}: {e}", path.display());
                return Ok(None);
            }
        };
        match file.try_lock() {
            Ok(()) if is_at(&file, path) => return Ok(Some(file)),
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(()),
            Err(TryLockError::Error(e)) => {
                log::debug!("Can't lock {}: {e}", path.display());
                return Ok(None);
            }
        }
    }
    log::debug!("Can't tell whether {} is locked", path.display());
    Ok(None)
}

/// Whether `error`, of writing a file out to its disk, says that its file system can't,
/// rather than that it failed. Network file systems (SMB, NFS) may not take the request
/// Apple's systems need for it.
fn cannot_sync(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;

    /// `ENOTTY`, `ENOTSUP` and `EOPNOTSUPP`, which not all have a kind of their own.
    const UNSUPPORTED: &[i32] = if cfg!(target_vendor = "apple") {
        &[25, 45, 102]
    } else if cfg!(target_os = "linux") {
        &[25, 95]
    } else {
        &[]
    };

    matches!(
        error.kind(),
        ErrorKind::Unsupported | ErrorKind::InvalidInput
    ) || error
        .raw_os_error()
        .is_some_and(|code| UNSUPPORTED.contains(&code))
}

/// Whether `error`, of renaming a file, says that another program has it or the one it
/// replaces open (a player, or a virus scanner looking at what's new), as Windows does.
fn is_in_use(error: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION
    cfg!(windows)
        && (error.kind() == std::io::ErrorKind::PermissionDenied
            || matches!(error.raw_os_error(), Some(32 | 33)))
}

/// Does `operation`, again after each of `delays` while it fails as `passes` says will pass.
async fn retrying<T, F: Future<Output = Result<T, std::io::Error>> + Send>(
    delays: &[Duration],
    passes: impl Fn(&std::io::Error) -> bool + Send + Sync,
    mut operation: impl FnMut() -> F + Send,
) -> Result<T, std::io::Error> {
    for delay in delays {
        match operation().await {
            Err(e) if passes(&e) => {
                log::debug!("Trying again in {delay:?}: {e}");
                switchy_async::time::sleep(*delay).await;
            }
            result => return result,
        }
    }
    operation().await
}

/// What the bytes fetched so far are part of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    /// Which item at which quality, in the words of who downloads it.
    content: String,
    /// The version of it the source had.
    identity: ContentIdentity,
}

/// The temporary files of a download to a target, held by one download at a time.
#[derive(Debug)]
pub struct PartialDownload {
    target: PathBuf,
    /// The path of [`Self::bytes`], which the others are named after.
    bytes: PathBuf,
    lock: FileLock,
    _held: OwnedMutexGuard<()>,
}

/// The name of `target`'s temporary files, without its dots: a scan takes any name with
/// `.flac` in it for music, and any starting with `cover.` for a cover.
fn temporary_name(target: &Path) -> String {
    let name = target
        .file_name()
        .unwrap_or_else(|| OsStr::new("download"))
        .to_string_lossy();
    let name = if name.len() > MAX_NAME_LEN {
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        let start = name.chars().take(MAX_NAME_LEN / 5).collect::<String>();
        format!("{start}_{:016x}", hasher.finish())
    } else {
        name.into_owned()
    };
    format!(".{}.part", name.replace('.', "_"))
}

/// The file locked for the temporary files at `bytes`.
fn lock_path(bytes: &Path) -> PathBuf {
    with_suffix(bytes, ".lock")
}

/// `path` with `suffix` added to its name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut path = path.as_os_str().to_os_string();
    path.push(suffix);
    path.into()
}

async fn remove(path: &Path) {
    if let Err(e) = fs::remove_file(path).await
        && e.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("Failed to remove {}: {e}", path.display());
    }
}

/// Whether there is a file at `path` with anything in it.
pub async fn has_content(path: &Path) -> bool {
    fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_file() && !metadata.is_empty())
}

impl PartialDownload {
    /// The temporary files of `target`, whose lock in this process is `held`. Gives that
    /// back when another process has them.
    fn try_held(target: &Path, held: OwnedMutexGuard<()>) -> Result<Self, OwnedMutexGuard<()>> {
        let bytes = target.with_file_name(temporary_name(target));
        let Ok(lock) = try_lock_file(&lock_path(&bytes)) else {
            return Err(held);
        };
        Ok(Self {
            bytes,
            target: target.to_path_buf(),
            lock,
            _held: held,
        })
    }

    /// The temporary files of a download to `target`, once no other download to it is
    /// running. Creates the target's folder.
    ///
    /// # Errors
    ///
    /// * If the folder can't be created
    pub async fn acquire(target: &Path) -> Result<Self, std::io::Error> {
        let mut held = target_lock(target).lock_owned().await;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).await?;
        }
        let mut waiting = false;
        loop {
            held = match Self::try_held(target, held) {
                Ok(partial) => return Ok(partial),
                Err(held) => held,
            };
            if !waiting {
                waiting = true;
                log::info!("Another server is downloading {}", target.display());
            }
            switchy_async::time::sleep(LOCK_POLL).await;
        }
    }

    /// Removes what's kept of a stopped download to `target`, unless another download to
    /// it is running. The target itself stays.
    pub async fn discard_stopped(target: &Path) {
        let partial = target_lock(target)
            .try_lock_owned()
            .ok()
            .and_then(|held| Self::try_held(target, held).ok());
        if let Some(partial) = partial {
            partial.discard().await;
        } else {
            log::debug!("{} is still being downloaded", target.display());
        }
    }

    /// Where the bytes are fetched to.
    #[must_use]
    pub fn bytes(&self) -> &Path {
        &self.bytes
    }

    /// Where the finished file is made, when it isn't the bytes as they're fetched.
    #[must_use]
    pub fn work(&self) -> PathBuf {
        with_suffix(&self.bytes, ".work")
    }

    fn record(&self) -> PathBuf {
        with_suffix(&self.bytes, ".json")
    }

    /// How many bytes of `content` are kept, and the version they are of. `None` when
    /// there are none, or it isn't known what they are.
    pub async fn resumable(&self, content: &str) -> Option<(u64, ContentIdentity)> {
        let record = fs::read(self.record()).await.ok()?;
        let record = serde_json::from_slice::<Record>(&record)
            .inspect_err(|e| log::debug!("Unreadable record of {}: {e}", self.bytes.display()))
            .ok()?;
        let len = fs::metadata(&self.bytes).await.ok()?.len();
        let fits = record.identity.len.is_none_or(|total| len <= total);
        (record.content == content && !record.identity.is_empty() && len > 0 && fits)
            .then_some((len, record.identity))
    }

    /// Forgets the bytes kept, for `content` to be fetched from its start. With its
    /// `identity`, the bytes fetched from now on can be resumed.
    ///
    /// # Errors
    ///
    /// * If the files can't be written
    pub async fn restart(
        &self,
        content: &str,
        identity: Option<ContentIdentity>,
    ) -> Result<(), std::io::Error> {
        // In this order, a record is never beside the bytes of something else
        self.forget_record().await;
        fs::write(&self.bytes, b"").await?;
        if let Some(identity) = identity.filter(|identity| !identity.is_empty()) {
            let record = Record {
                content: content.to_string(),
                identity,
            };
            let record = serde_json::to_vec(&record).map_err(std::io::Error::other)?;
            fs::write(self.record(), &record).await?;
        }
        Ok(())
    }

    /// Forgets what the bytes kept are, before they're changed (tagged): from then on
    /// they can't be resumed.
    pub async fn forget_record(&self) {
        remove(&self.record()).await;
    }

    /// Makes `file` (one of the temporary files), now complete, the target, replacing any
    /// file there at once, and removes the other temporary files.
    ///
    /// The file is written out to its disk first, where its file system can do so. One that
    /// another program has open is waited for a few seconds.
    ///
    /// # Errors
    ///
    /// * If the file can't be written out or renamed; the target is as it was then
    pub async fn publish(self, file: &Path) -> Result<DownloadOutcome, std::io::Error> {
        let outcome = if fs::is_file(&self.target).await {
            DownloadOutcome::Replaced
        } else {
            DownloadOutcome::Downloaded
        };
        let synced = fs::OpenOptions::new()
            .write(true)
            .open(file)
            .await?
            .sync_all()
            .await;
        match synced {
            Err(e) if cannot_sync(&e) => log::warn!(
                "{} can't be written out to its disk, which may not have all of it yet: {e}",
                file.display()
            ),
            synced => synced?,
        }
        retrying(&RENAME_DELAYS, is_in_use, || fs::rename(file, &self.target)).await?;
        if let Some(parent) = self.target.parent()
            && let Err(e) = fs::sync_directory(parent).await
        {
            log::debug!("Failed to sync {}: {e}", parent.display());
        }
        self.discard().await;
        Ok(outcome)
    }

    /// Removes the temporary files. The target stays.
    pub async fn discard(self) {
        self.forget_record().await;
        remove(&self.bytes).await;
        remove(&self.work()).await;
    }
}

impl Drop for PartialDownload {
    fn drop(&mut self) {
        // While it's still locked: whoever waits for it makes a new one
        if self.lock.is_some() {
            let _ = std::fs::remove_file(lock_path(&self.bytes));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Error, ErrorKind},
        sync::atomic::{AtomicUsize, Ordering},
    };

    use pretty_assertions::assert_eq;

    use super::*;

    fn identity(len: u64) -> ContentIdentity {
        ContentIdentity {
            len: Some(len),
            ..ContentIdentity::default()
        }
    }

    #[test_log::test]
    fn temporary_files_are_not_named_like_media() {
        assert_eq!(
            temporary_name(Path::new("/music/1_Song.flac")),
            ".1_Song_flac.part"
        );
        assert_eq!(
            temporary_name(Path::new("/music/cover.jpg")),
            ".cover_jpg.part"
        );
        // One too long to add to is shortened, and still its own
        let long = |end: char| format!("/music/{}{end}.flac", "a".repeat(240));
        let name = temporary_name(Path::new(&long('b')));
        assert!(name.len() < 100, "{name}");
        assert_ne!(name, temporary_name(Path::new(&long('c'))));
    }

    #[test_log::test]
    fn only_a_file_system_that_cant_sync_is_forgiven() {
        assert!(cannot_sync(&ErrorKind::Unsupported.into()));
        assert!(cannot_sync(&ErrorKind::InvalidInput.into()));
        assert!(!cannot_sync(&ErrorKind::StorageFull.into()));
        #[cfg(target_os = "linux")]
        for (code, unsupported) in [(22, true), (25, true), (95, true), (5, false), (28, false)] {
            let error = Error::from_raw_os_error(code);
            assert_eq!(cannot_sync(&error), unsupported, "{error}");
        }
        #[cfg(target_vendor = "apple")]
        for (code, unsupported) in [(22, true), (25, true), (45, true), (102, true), (5, false)] {
            let error = Error::from_raw_os_error(code);
            assert_eq!(cannot_sync(&error), unsupported, "{error}");
        }
        assert!(!cannot_sync(&Error::other("something else")));
    }

    /// `/dev/null` can't be written out to a disk (`EINVAL`), like a file on some network
    /// file systems.
    #[cfg(target_os = "linux")]
    #[test_log::test(switchy_async::test(no_simulator))]
    // The partial download is used up by what's tested
    #[allow(clippy::significant_drop_tightening)]
    async fn a_file_that_cant_be_synced_is_published_anyway() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("1.mp3");
        let partial = PartialDownload::acquire(&target).await.unwrap();
        let file = partial.bytes().to_path_buf();
        std::os::unix::fs::symlink("/dev/null", &file).unwrap();
        let sync = std::fs::File::options().write(true).open(&file).unwrap();
        assert!(cannot_sync(&sync.sync_all().unwrap_err()));

        let outcome = partial.publish(&file).await.unwrap();

        assert_eq!(outcome, DownloadOutcome::Downloaded);
        assert_eq!(std::fs::read_link(&target).unwrap(), Path::new("/dev/null"));
        assert!(!file.exists());
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    // The partial download is used up by what's tested
    #[allow(clippy::significant_drop_tightening)]
    async fn a_file_that_cant_be_put_in_place_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("1.mp3");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("inside"), b"mine").unwrap();
        let partial = PartialDownload::acquire(&target).await.unwrap();
        let file = partial.bytes().to_path_buf();
        std::fs::write(&file, b"bytes").unwrap();

        partial.publish(&file).await.unwrap_err();

        assert_eq!(std::fs::read(&file).unwrap(), b"bytes");
        assert_eq!(std::fs::read(target.join("inside")).unwrap(), b"mine");
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn what_passes_is_tried_again_a_few_times() {
        let delays = [Duration::from_millis(1); 3];
        let busy = |error: &Error| error.kind() == ErrorKind::ResourceBusy;
        for (failures, kind, tries, done) in [
            (0, ErrorKind::ResourceBusy, 1, true),
            (3, ErrorKind::ResourceBusy, 4, true),
            (4, ErrorKind::ResourceBusy, 4, false),
            (1, ErrorKind::StorageFull, 1, false),
        ] {
            let tried = AtomicUsize::new(0);
            let result = retrying(&delays, busy, || {
                let failed = tried.fetch_add(1, Ordering::SeqCst) < failures;
                async move { if failed { Err(kind.into()) } else { Ok(()) } }
            })
            .await;
            assert_eq!(result.is_ok(), done, "{failures} {kind:?}");
            assert_eq!(tried.into_inner(), tries, "{failures} {kind:?}");
        }
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn another_server_with_the_folder_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("1.mp3");
        let path = lock_path(&target.with_file_name(temporary_name(&target)));
        let other = File::create(&path).unwrap();
        other.try_lock().unwrap();

        // Nor does cancelling a download here touch the other's
        std::fs::write(dir.path().join(temporary_name(&target)), b"its bytes").unwrap();
        PartialDownload::discard_stopped(&target).await;
        assert!(dir.path().join(temporary_name(&target)).exists());

        let acquire = PartialDownload::acquire(&target);
        let mut acquire = std::pin::pin!(acquire);
        let wait = Duration::from_millis(100);
        assert!(
            switchy_async::time::timeout(wait, &mut acquire)
                .await
                .is_err()
        );

        // It's done, and removes its lock
        std::fs::remove_file(&path).unwrap();
        drop(other);
        let partial = switchy_async::time::timeout(Duration::from_secs(10), acquire)
            .await
            .unwrap()
            .unwrap();
        assert!(path.exists());
        drop(partial);
        assert!(!path.exists());
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn names_that_differ_in_case_only_are_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let held = PartialDownload::acquire(&dir.path().join("1_Song.mp3"))
            .await
            .unwrap();
        let other = dir.path().join("1_SONG.mp3");
        let wait = Duration::from_millis(50);
        assert!(
            switchy_async::time::timeout(wait, PartialDownload::acquire(&other))
                .await
                .is_err()
        );
        drop(held);
        PartialDownload::acquire(&other).await.unwrap();
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn only_bytes_of_the_same_content_are_resumed() {
        let dir = tempfile::tempdir().unwrap();
        let partial = PartialDownload::acquire(&dir.path().join("a").join("1.mp3"))
            .await
            .unwrap();
        assert_eq!(partial.resumable("one").await, None);

        partial.restart("one", Some(identity(10))).await.unwrap();
        assert_eq!(partial.resumable("one").await, None, "nothing is kept yet");
        std::fs::write(partial.bytes(), b"abc").unwrap();
        assert_eq!(partial.resumable("one").await, Some((3, identity(10))));
        assert_eq!(partial.resumable("two").await, None);

        // More than there is isn't part of it
        std::fs::write(partial.bytes(), [0; 11]).unwrap();
        assert_eq!(partial.resumable("one").await, None);

        // Nor is anything resumed that nothing is known of
        partial.restart("one", None).await.unwrap();
        std::fs::write(partial.bytes(), b"abc").unwrap();
        assert_eq!(partial.resumable("one").await, None);
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_target_is_replaced_at_once_and_nothing_is_left_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("1.mp3");
        for (content, outcome) in [
            ("first", DownloadOutcome::Downloaded),
            ("second", DownloadOutcome::Replaced),
        ] {
            let partial = PartialDownload::acquire(&target).await.unwrap();
            partial.restart(content, Some(identity(6))).await.unwrap();
            std::fs::write(partial.bytes(), content).unwrap();
            let bytes = partial.bytes().to_path_buf();
            assert_eq!(partial.publish(&bytes).await.unwrap(), outcome);
            assert_eq!(std::fs::read_to_string(&target).unwrap(), content);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn what_another_download_is_writing_is_not_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("1.mp3");
        let partial = PartialDownload::acquire(&target).await.unwrap();
        partial.restart("one", None).await.unwrap();
        let bytes = partial.bytes().to_path_buf();

        PartialDownload::discard_stopped(&target).await;
        assert!(bytes.exists());

        drop(partial);
        PartialDownload::discard_stopped(&target).await;
        assert!(!bytes.exists());
    }
}
