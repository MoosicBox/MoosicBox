//! Installing and updating a managed yt-dlp: [`ManagedInstaller`].
//!
//! Each release channel has its own directory, `<root>/<channel>/`, holding
//! the binary (`yt-dlp`, or `yt-dlp.exe`) and `install.json` (a
//! [`ManagedInstall`]). An update check:
//!
//! 1. fetches the release's `SHA2-256SUMS` and finds the platform's asset
//! 2. hashes the installed binary: the same hash means it is up to date
//! 3. otherwise downloads the asset into a temporary file in the same
//!    directory, hashing it on the way, and rejects it unless the hash
//!    matches (and it is under the size limit)
//! 4. makes it executable and runs `--version` on it, rejecting a binary
//!    that doesn't run
//! 5. renames it over the binary: an atomic swap, so a failure at any step
//!    (an interrupted download included) leaves the old binary as it was
//!
//! Temporary files a killed process left behind are removed on the next
//! check.

use std::{
    ffi::OsString,
    io::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use moosicbox_youtube_models::ytdlp::{ManagedInstall, ReleaseChannel, UpdateOutcome};
use switchy_async::sync::Mutex;

use super::{
    ProvisionError,
    asset::{CHECKSUMS_FILE, Platform, release_url},
    checksum::{self, HashingWriter},
    fetch::ReleaseFetcher,
};
use crate::extract::ytdlp::{ProcessYtDlpRunner, RunError, VERSION_TIMEOUT, YtDlpRunner};

/// The largest binary a download may be (the standalone builds are about
/// 35 MiB).
pub const DEFAULT_MAX_BINARY_SIZE: u64 = 256 * 1024 * 1024;

/// The name of a channel directory's install record.
pub const STATE_FILE: &str = "install.json";

/// The prefix of a download in progress.
const PART_PREFIX: &str = ".yt-dlp-";

/// The marker in a download in progress's name.
const PART_MARKER: &str = ".part";

/// Builds the runner that probes a binary at a path.
pub type RunnerFactory = Arc<dyn Fn(&Path) -> Arc<dyn YtDlpRunner> + Send + Sync>;

/// Installs and updates managed yt-dlp binaries under a root directory.
pub struct ManagedInstaller {
    root: PathBuf,
    fetcher: Arc<dyn ReleaseFetcher>,
    platform: Platform,
    runner_factory: RunnerFactory,
    max_binary_size: u64,
    lock: Mutex<()>,
}

impl std::fmt::Debug for ManagedInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedInstaller")
            .field("root", &self.root)
            .field("platform", &self.platform)
            .field("max_binary_size", &self.max_binary_size)
            .finish_non_exhaustive()
    }
}

impl ManagedInstaller {
    /// An installer keeping binaries under `root`, fetching releases with
    /// `fetcher`, for this platform.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, fetcher: Arc<dyn ReleaseFetcher>) -> Self {
        Self {
            root: root.into(),
            fetcher,
            platform: Platform::current(),
            runner_factory: Arc::new(|path: &Path| {
                Arc::new(ProcessYtDlpRunner::new(path)) as Arc<dyn YtDlpRunner>
            }),
            max_binary_size: DEFAULT_MAX_BINARY_SIZE,
            lock: Mutex::new(()),
        }
    }

    /// This installer for `platform`'s release asset.
    #[must_use]
    pub const fn with_platform(mut self, platform: Platform) -> Self {
        self.platform = platform;
        self
    }

    /// This installer, probing binaries with runners from `factory`.
    #[must_use]
    pub fn with_runner_factory(mut self, factory: RunnerFactory) -> Self {
        self.runner_factory = factory;
        self
    }

    /// This installer, refusing downloads larger than `max` bytes.
    #[must_use]
    pub const fn with_max_binary_size(mut self, max: u64) -> Self {
        self.max_binary_size = max;
        self
    }

    /// The root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The platform whose asset is installed.
    #[must_use]
    pub const fn platform(&self) -> Platform {
        self.platform
    }

    /// `channel`'s directory.
    #[must_use]
    pub fn dir(&self, channel: ReleaseChannel) -> PathBuf {
        self.root.join(channel.as_str().to_ascii_lowercase())
    }

    /// Where `channel`'s binary is installed.
    #[must_use]
    pub fn binary_path(&self, channel: ReleaseChannel) -> PathBuf {
        self.dir(channel).join(self.platform.binary_name())
    }

    fn state_path(&self, channel: ReleaseChannel) -> PathBuf {
        self.dir(channel).join(STATE_FILE)
    }

    /// The release asset this platform installs.
    ///
    /// # Errors
    ///
    /// * [`ProvisionError::UnsupportedPlatform`] if yt-dlp publishes none
    ///   for it
    pub fn asset(&self) -> Result<&'static str, ProvisionError> {
        self.platform
            .asset()
            .ok_or_else(|| ProvisionError::UnsupportedPlatform {
                platform: self.platform.to_string(),
            })
    }

    /// `channel`'s install, when its binary and record are both there.
    #[must_use]
    pub fn installed(&self, channel: ReleaseChannel) -> Option<ManagedInstall> {
        if !self.binary_path(channel).is_file() {
            return None;
        }
        let state = std::fs::read(self.state_path(channel)).ok()?;
        match serde_json::from_slice::<ManagedInstall>(&state) {
            Ok(install) if install.channel == channel => Some(install),
            Ok(_) => None,
            Err(error) => {
                log::warn!("installed: unreadable {STATE_FILE} for {channel}: {error}");
                None
            }
        }
    }

    /// `channel`'s install, installing the release when there is none. An
    /// existing install isn't checked for an update.
    ///
    /// # Errors
    ///
    /// * Whatever [`Self::update`] fails with, when there is no install
    pub async fn ensure(&self, channel: ReleaseChannel) -> Result<UpdateOutcome, ProvisionError> {
        if let Some(install) = self.installed(channel) {
            return Ok(UpdateOutcome::UpToDate { install });
        }
        self.update(channel).await
    }

    /// Checks `channel`'s release and installs it unless the installed
    /// binary already is it.
    ///
    /// # Errors
    ///
    /// * [`ProvisionError::UnsupportedPlatform`] if there is no asset for
    ///   this platform
    /// * [`ProvisionError::Fetch`] if the checksums or the binary can't be
    ///   fetched (an interrupted download included)
    /// * [`ProvisionError::InvalidChecksums`] or
    ///   [`ProvisionError::MissingChecksum`] if `SHA2-256SUMS` doesn't
    ///   parse or doesn't list the asset
    /// * [`ProvisionError::ChecksumMismatch`] if the download's hash isn't
    ///   the listed one
    /// * [`ProvisionError::TooLarge`] if the download is over the size limit
    /// * [`ProvisionError::BrokenBinary`] if the downloaded binary doesn't
    ///   run `--version`
    /// * [`ProvisionError::Io`] if a file can't be read, written, or renamed
    ///
    /// The installed binary is untouched whenever this fails.
    pub async fn update(&self, channel: ReleaseChannel) -> Result<UpdateOutcome, ProvisionError> {
        let _guard = self.lock.lock().await;
        let asset = self.asset()?;
        let dir = self.dir(channel);
        std::fs::create_dir_all(&dir).map_err(|e| ProvisionError::io("create", &dir, e))?;
        remove_stale_parts(&dir);

        let sums = self
            .fetcher
            .fetch_text(&release_url(channel, CHECKSUMS_FILE))
            .await?;
        let expected = checksum::parse(&sums)?.remove(asset).ok_or_else(|| {
            ProvisionError::MissingChecksum {
                asset: asset.to_string(),
            }
        })?;

        let binary = self.binary_path(channel);
        let previous = self.installed(channel);
        let current = if binary.is_file() {
            Some(
                checksum::file_sha256(&binary)
                    .map_err(|e| ProvisionError::io("read", &binary, e))?,
            )
        } else {
            None
        };
        let now = unix_now();

        if current.as_deref() == Some(expected.as_str()) {
            let install = match previous {
                Some(install) if install.sha256 == expected && install.asset == asset => {
                    ManagedInstall {
                        last_checked: now,
                        ..install
                    }
                }
                // The binary is right but its record is missing or stale.
                _ => ManagedInstall {
                    channel,
                    asset: asset.to_string(),
                    sha256: expected,
                    version: Some(self.probe(&binary).await?),
                    installed_at: now,
                    last_checked: now,
                },
            };
            self.write_state(channel, &install)?;
            log::debug!("update: yt-dlp {channel} is up to date");
            return Ok(UpdateOutcome::UpToDate { install });
        }

        let version = self.download(channel, asset, &expected, &binary).await?;
        let install = ManagedInstall {
            channel,
            asset: asset.to_string(),
            sha256: expected,
            version: Some(version),
            installed_at: now,
            last_checked: now,
        };
        self.write_state(channel, &install)?;
        log::info!(
            "update: installed yt-dlp {} ({channel}) at {}",
            install.version.as_deref().unwrap_or("?"),
            binary.display()
        );

        Ok(if current.is_some() {
            UpdateOutcome::Updated {
                previous: previous.and_then(|install| install.version),
                install,
            }
        } else {
            UpdateOutcome::Installed { install }
        })
    }

    /// Downloads `asset` into a temporary file next to `binary`, verifies
    /// it, and renames it over `binary`. Returns its version.
    async fn download(
        &self,
        channel: ReleaseChannel,
        asset: &str,
        expected: &str,
        binary: &Path,
    ) -> Result<String, ProvisionError> {
        let dir = self.dir(channel);
        let suffix = format!(
            "{PART_MARKER}{}",
            if self.platform.is_windows() {
                ".exe"
            } else {
                ""
            }
        );
        let part = tempfile::Builder::new()
            .prefix(PART_PREFIX)
            .suffix(&suffix)
            .tempfile_in(&dir)
            .map_err(|e| ProvisionError::io("create a file in", &dir, e))?;
        let part_path = part.path().to_path_buf();

        let url = release_url(channel, asset);
        let mut writer = HashingWriter::new(part, self.max_binary_size);
        let fetched = self.fetcher.download(&url, &mut writer).await;
        if writer.exceeded() {
            return Err(ProvisionError::TooLarge {
                limit: self.max_binary_size,
            });
        }
        fetched?;
        let (mut part, actual) = writer.finish();
        if actual != expected {
            return Err(ProvisionError::ChecksumMismatch {
                asset: asset.to_string(),
                expected: expected.to_string(),
                actual,
            });
        }

        part.flush()
            .and_then(|()| part.as_file().sync_all())
            .map_err(|e| ProvisionError::io("write", &part_path, e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&part_path, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| ProvisionError::io("make executable", &part_path, e))?;
        }
        // Closed before it runs: Linux won't run a file open for writing.
        let part = part.into_temp_path();
        let version = self.probe(&part).await?;
        part.persist(binary)
            .map_err(|e| ProvisionError::io("replace", binary, e.error))?;
        Ok(version)
    }

    /// Runs `--version` on the binary at `path`.
    async fn probe(&self, path: &Path) -> Result<String, ProvisionError> {
        let runner = (self.runner_factory)(path);
        let args = [OsString::from("--version")];
        let mut attempts = 0;
        let output = loop {
            attempts += 1;
            match runner.run(&args, VERSION_TIMEOUT).await {
                // Another thread's fork can briefly hold a just-written file
                // open (ETXTBSY); it clears once that child execs.
                Err(RunError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::ExecutableFileBusy && attempts < 20 =>
                {
                    switchy_async::time::sleep(Duration::from_millis(50)).await;
                }
                result => break result,
            }
        };
        let broken = |message: String| ProvisionError::BrokenBinary {
            path: path.to_path_buf(),
            message,
        };
        let output = output.map_err(|error| broken(error.to_string()))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let version = stdout.lines().next().unwrap_or_default().trim();
        if !output.success() || version.is_empty() {
            return Err(broken(format!(
                "'--version' exited with {:?}: {}",
                output.exit_code,
                output.stderr.trim()
            )));
        }
        Ok(version.to_string())
    }

    fn write_state(
        &self,
        channel: ReleaseChannel,
        install: &ManagedInstall,
    ) -> Result<(), ProvisionError> {
        let dir = self.dir(channel);
        let path = self.state_path(channel);
        let json = serde_json::to_vec_pretty(install).map_err(|e| {
            ProvisionError::io("serialize", &path, std::io::Error::other(e.to_string()))
        })?;
        let mut file = tempfile::Builder::new()
            .prefix(PART_PREFIX)
            .suffix(PART_MARKER)
            .tempfile_in(&dir)
            .map_err(|e| ProvisionError::io("create a file in", &dir, e))?;
        file.write_all(&json)
            .and_then(|()| file.as_file().sync_all())
            .map_err(|e| ProvisionError::io("write", &path, e))?;
        file.persist(&path)
            .map_err(|e| ProvisionError::io("replace", &path, e.error))?;
        Ok(())
    }
}

/// Removes downloads a killed process left in `dir`.
fn remove_stale_parts(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(PART_PREFIX) && name.contains(PART_MARKER) {
            let path = entry.path();
            if let Err(error) = std::fs::remove_file(&path) {
                log::warn!(
                    "remove_stale_parts: couldn't remove {}: {error}",
                    path.display()
                );
            } else {
                log::debug!("remove_stale_parts: removed {}", path.display());
            }
        }
    }
}

/// `switchy_time`'s now in seconds since the Unix epoch.
#[must_use]
pub fn unix_now() -> u64 {
    switchy_time::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
