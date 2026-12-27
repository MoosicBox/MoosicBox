//! Resized images kept on disk.
//!
//! An image is written beside its place and renamed into it, so nobody reads half of one. One
//! that can't be read, or isn't whole, counts as missing. Each folder loses its old files as new
//! ones are written to it.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, SystemTime},
};

use bytes::Bytes;

/// How long an image is kept. One that is still asked for after that is made again.
const MAX_AGE: Duration = Duration::from_hours(30 * 24);

/// How often old images are looked for in a folder, at most.
const SWEEP_INTERVAL: Duration = Duration::from_hours(24);

/// How a cached image is encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageEncoding {
    Webp,
    Jpeg,
}

/// Every encoding a cached image can have, in the order they are looked for.
const ENCODINGS: [ImageEncoding; 2] = [ImageEncoding::Webp, ImageEncoding::Jpeg];

impl ImageEncoding {
    pub const fn content_type(self) -> &'static str {
        match self {
            Self::Webp => "image/webp",
            Self::Jpeg => "image/jpeg",
        }
    }

    const fn extension(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Jpeg => "jpeg",
        }
    }

    /// The cached image's path: `base` with this encoding's extension.
    pub fn path(self, base: &Path) -> PathBuf {
        base.with_extension(self.extension())
    }

    /// Whether `bytes` begin and end like a whole image of this encoding.
    fn is_whole(self, bytes: &[u8]) -> bool {
        match self {
            // The header has the length of what follows its first 8 bytes
            Self::Webp => {
                bytes.starts_with(b"RIFF")
                    && bytes.get(8..12) == Some(b"WEBP")
                    && bytes
                        .get(4..8)
                        .and_then(|x| x.try_into().ok())
                        .and_then(|x| usize::try_from(u32::from_le_bytes(x)).ok())
                        .is_some_and(|len| len == bytes.len() - 8)
            }
            Self::Jpeg => bytes.starts_with(&[0xff, 0xd8]) && bytes.ends_with(&[0xff, 0xd9]),
        }
    }
}

/// The image cached at `base` (in any encoding), if there is a whole one.
pub async fn read(base: &Path) -> Option<(Bytes, ImageEncoding)> {
    for encoding in ENCODINGS {
        let path = encoding.path(base);
        match tokio::fs::read(&path).await {
            Ok(bytes) if encoding.is_whole(&bytes) => {
                log::trace!("read: {}", path.display());
                return Some((bytes.into(), encoding));
            }
            Ok(_) => log::warn!("Cached image {} is broken", path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("Can't read cached image {}: {e}", path.display()),
        }
    }
    None
}

/// Caches `bytes` at `base`, and removes old images from its folder now and then.
///
/// # Errors
///
/// * If the image can't be written
pub async fn write(base: &Path, bytes: &[u8], encoding: ImageEncoding) -> std::io::Result<()> {
    let path = encoding.path(base);
    if let Some(folder) = path.parent() {
        tokio::fs::create_dir_all(folder).await?;
        sweep_if_due(folder);
    }
    let partial = crate::partial_path(&path);
    let written = async {
        tokio::fs::write(&partial, bytes).await?;
        tokio::fs::rename(&partial, &path).await
    }
    .await;
    if written.is_err() {
        let _ = tokio::fs::remove_file(&partial).await;
    }
    written
}

/// Removes old images from `folder` in the background, unless that was done lately.
fn sweep_if_due(folder: &Path) {
    static SWEPT: LazyLock<Mutex<BTreeMap<PathBuf, SystemTime>>> =
        LazyLock::new(|| Mutex::new(BTreeMap::new()));

    let now = switchy_time::now();
    {
        let mut swept = SWEPT.lock().unwrap();
        if swept.get(folder).is_some_and(|last| {
            now.duration_since(*last)
                .is_ok_and(|age| age < SWEEP_INTERVAL)
        }) {
            return;
        }
        swept.insert(folder.to_path_buf(), now);
    }

    let folder = folder.to_path_buf();
    switchy_async::runtime::Handle::current().spawn_blocking_with_name(
        "files: remove old cached images",
        move || {
            if let Err(e) = sweep(&folder, now) {
                log::warn!("Can't remove old images from {}: {e}", folder.display());
            }
        },
    );
}

/// Removes the files in `folder` that were written longer than [`MAX_AGE`] before `now`.
fn sweep(folder: &Path, now: SystemTime) -> std::io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_file()
            && now
                .duration_since(metadata.modified()?)
                .is_ok_and(|age| age > MAX_AGE)
        {
            log::debug!("Removing old cached image {}", entry.path().display());
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// `value` as part of a file name.
///
/// Letters, digits, `-`, and `_` stay as they are, every other byte becomes
/// `%XX`, so no id reaches outside its directory or takes an extension.
pub fn file_name_safe(value: &str) -> String {
    use std::fmt::Write as _;

    value
        .bytes()
        .fold(String::with_capacity(value.len()), |mut safe, byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
                safe.push(char::from(byte));
            } else {
                let _ = write!(safe, "%{byte:02X}");
            }
            safe
        })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const JPEG: &[u8] = &[0xff, 0xd8, 1, 2, 3, 0xff, 0xd9];

    #[test_log::test(switchy_async::test(real_time))]
    async fn only_whole_images_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("cover");
        assert_eq!(read(&base).await, None);

        write(&base, JPEG, ImageEncoding::Jpeg).await.unwrap();
        assert_eq!(
            read(&base).await,
            Some((Bytes::from_static(JPEG), ImageEncoding::Jpeg))
        );

        // Cut short, empty, and not even a file
        let path = ImageEncoding::Jpeg.path(&base);
        for broken in [&JPEG[..4], &[]] {
            std::fs::write(&path, broken).unwrap();
            assert_eq!(read(&base).await, None);
        }
        std::fs::create_dir(ImageEncoding::Webp.path(&base)).unwrap();
        assert_eq!(read(&base).await, None);

        write(&base, JPEG, ImageEncoding::Jpeg).await.unwrap();
        assert_eq!(read(&base).await.unwrap().0, JPEG);
    }

    #[test_log::test]
    fn a_webp_is_whole_when_it_is_as_long_as_it_says() {
        let webp = b"RIFF\x06\0\0\0WEBPab";
        assert!(ImageEncoding::Webp.is_whole(webp));
        for len in 0..webp.len() {
            assert!(!ImageEncoding::Webp.is_whole(&webp[..len]), "{len}");
        }
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn an_image_that_cannot_be_put_in_place_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("cover");
        std::fs::create_dir(ImageEncoding::Jpeg.path(&base)).unwrap();

        write(&base, JPEG, ImageEncoding::Jpeg).await.unwrap_err();

        let left = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|x| x.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(left, ["cover.jpeg"]);
    }

    #[test_log::test]
    fn old_files_are_removed_and_new_ones_stay() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        for (name, age) in [
            ("old.webp", MAX_AGE + Duration::from_secs(60)),
            (".old.webp.1-1.partial", MAX_AGE + Duration::from_secs(60)),
            ("new.webp", Duration::from_secs(60)),
        ] {
            std::fs::File::create(dir.path().join(name))
                .unwrap()
                .set_modified(now - age)
                .unwrap();
        }
        std::fs::create_dir(dir.path().join("folder")).unwrap();

        sweep(dir.path(), now).unwrap();

        let mut left = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|x| x.unwrap().file_name())
            .collect::<Vec<_>>();
        left.sort();
        assert_eq!(left, ["folder", "new.webp"]);
    }
}
