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

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, PoisonError},
};

use moosicbox_files::files::remote::ContentIdentity;
use serde::{Deserialize, Serialize};
use switchy_async::sync::{Mutex, OwnedMutexGuard};
use switchy_fs::unsync as fs;

use crate::db::models::DownloadOutcome;

/// The longest target name (in bytes) a temporary file is named after as it is: file
/// systems take names of up to 255.
const MAX_NAME_LEN: usize = 200;

/// The targets being downloaded to, by any queue: profiles can share a download folder.
static TARGETS: LazyLock<std::sync::Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| std::sync::Mutex::new(BTreeMap::new()));

fn target_lock(target: &Path) -> Arc<Mutex<()>> {
    let mut targets = TARGETS.lock().unwrap_or_else(PoisonError::into_inner);
    // Those nobody holds or waits for are done with
    targets.retain(|_, lock| Arc::strong_count(lock) > 1);
    targets.entry(target.to_path_buf()).or_default().clone()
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
    fn held(target: &Path, held: OwnedMutexGuard<()>) -> Self {
        Self {
            bytes: target.with_file_name(temporary_name(target)),
            target: target.to_path_buf(),
            _held: held,
        }
    }

    /// The temporary files of a download to `target`, once no other download to it is
    /// running. Creates the target's folder.
    ///
    /// # Errors
    ///
    /// * If the folder can't be created
    pub async fn acquire(target: &Path) -> Result<Self, std::io::Error> {
        let held = target_lock(target).lock_owned().await;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).await?;
        }
        Ok(Self::held(target, held))
    }

    /// Removes what's kept of a stopped download to `target`, unless another download to
    /// it is running. The target itself stays.
    pub async fn discard_stopped(target: &Path) {
        match target_lock(target).try_lock_owned() {
            Ok(held) => Self::held(target, held).discard().await,
            Err(_) => log::debug!("{} is still being downloaded", target.display()),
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
    /// # Errors
    ///
    /// * If the file can't be written out or renamed; the target is as it was then
    pub async fn publish(self, file: &Path) -> Result<DownloadOutcome, std::io::Error> {
        let outcome = if fs::is_file(&self.target).await {
            DownloadOutcome::Replaced
        } else {
            DownloadOutcome::Downloaded
        };
        fs::OpenOptions::new()
            .write(true)
            .open(file)
            .await?
            .sync_all()
            .await?;
        fs::rename(file, &self.target).await?;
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

#[cfg(test)]
mod tests {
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
