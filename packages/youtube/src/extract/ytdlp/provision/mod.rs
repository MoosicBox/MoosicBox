//! Where the yt-dlp binary comes from ([`YtDlpProvisioning`]):
//!
//! * `System`: `yt-dlp` on the `PATH` (the Nix flake's devShell and server
//!   package put a current one there)
//! * `Path`: an explicit binary
//! * `Managed`: the standalone release binary for this platform
//!   ([`asset`]), downloaded into a directory of the `MoosicBox` data
//!   directory, verified against the release's `SHA2-256SUMS`
//!   ([`checksum`]), probed with `--version`, and swapped in atomically
//!   ([`install::ManagedInstaller`]); with auto-update, a background
//!   [`update::AutoUpdater`] checks for a new release every update interval
//!
//! [`YtDlpProvisioner`] ties them together: it turns a provisioning into the
//! program to run, applies a provisioning (installing a managed binary and
//! starting or stopping its updater), and tells listeners about new binaries.
//!
//! yt-dlp also needs a JavaScript runtime (Deno) for `YouTube`'s challenges.
//! The release binaries don't include one: [`YtDlpProvisioner::apply`] checks
//! that a managed binary finds one (see [`super::runtime`]) and warns when it
//! doesn't, and the extractor's status reports it.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use moosicbox_youtube_models::ytdlp::{
    ManagedInstall, ReleaseChannel, UpdateOutcome, YtDlpProvisioning,
};
use switchy_async::sync::Notify;
use thiserror::Error;

use super::{ProcessYtDlpRunner, SYSTEM_PROGRAM, YtDlpRunner, runtime};
use crate::innertube::pacing::{RuntimeSleeper, Sleeper};

pub mod asset;
pub mod checksum;
pub mod fetch;
pub mod install;
pub mod update;

pub use asset::Platform;
pub use fetch::{FetchError, HttpReleaseFetcher, ReleaseFetcher};
pub use install::ManagedInstaller;
pub use update::{AutoUpdater, UpdateListener, UpdateListeners};

/// The directory under the `MoosicBox` data directory that managed binaries
/// go in (`<data dir>/youtube/yt-dlp/<channel>/`).
pub const DATA_SUBDIR: &str = "youtube/yt-dlp";

/// Why yt-dlp couldn't be installed or updated.
#[derive(Debug, Error)]
pub enum ProvisionError {
    /// yt-dlp publishes no binary for this platform
    #[error("yt-dlp publishes no binary for {platform}")]
    UnsupportedPlatform {
        /// The platform (`os-arch`)
        platform: String,
    },
    /// A release file couldn't be fetched
    #[error(transparent)]
    Fetch(#[from] FetchError),
    /// The release's `SHA2-256SUMS` doesn't parse
    #[error(transparent)]
    InvalidChecksums(#[from] checksum::ChecksumsError),
    /// The release's `SHA2-256SUMS` doesn't list the platform's asset
    #[error("The yt-dlp release's SHA2-256SUMS doesn't list {asset}")]
    MissingChecksum {
        /// The asset
        asset: String,
    },
    /// The download isn't what `SHA2-256SUMS` lists
    #[error("The downloaded {asset} has SHA-256 {actual}, but the release lists {expected}")]
    ChecksumMismatch {
        /// The asset
        asset: String,
        /// The listed hash
        expected: String,
        /// The download's hash
        actual: String,
    },
    /// The download was larger than allowed
    #[error("The yt-dlp download is larger than {limit} bytes")]
    TooLarge {
        /// The limit in bytes
        limit: u64,
    },
    /// The binary doesn't run `--version`
    #[error("The yt-dlp binary {} doesn't run: {message}", path.display())]
    BrokenBinary {
        /// The binary
        path: PathBuf,
        /// What happened
        message: String,
    },
    /// A file couldn't be read, written, or renamed
    #[error("Failed to {action} {}: {source}", path.display())]
    Io {
        /// What was being done
        action: &'static str,
        /// The file or directory
        path: PathBuf,
        /// The error
        #[source]
        source: std::io::Error,
    },
}

impl ProvisionError {
    fn io(action: &'static str, path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            action,
            path: path.to_path_buf(),
            source,
        }
    }
}

/// A running background updater.
struct RunningUpdater {
    interval: Duration,
    wake: Arc<Notify>,
    task: switchy_async::task::JoinHandle<()>,
}

impl Drop for RunningUpdater {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Finds, installs, and updates yt-dlp.
pub struct YtDlpProvisioner {
    installer: Arc<ManagedInstaller>,
    sleeper: Arc<dyn Sleeper>,
    listeners: UpdateListeners,
    updaters: Mutex<BTreeMap<ReleaseChannel, RunningUpdater>>,
}

impl std::fmt::Debug for YtDlpProvisioner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YtDlpProvisioner")
            .field("installer", &self.installer)
            .field("auto_updating", &self.auto_updating_channels())
            .finish_non_exhaustive()
    }
}

impl YtDlpProvisioner {
    /// A provisioner keeping managed binaries under `root` (normally
    /// [`DATA_SUBDIR`] in the data directory), downloading over HTTP.
    ///
    /// # Errors
    ///
    /// * If the HTTP client can't be built
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, ProvisionError> {
        let fetcher = HttpReleaseFetcher::new(HttpReleaseFetcher::DEFAULT_TIMEOUT)?;
        Ok(Self::with_installer(ManagedInstaller::new(
            root,
            Arc::new(fetcher),
        )))
    }

    /// A provisioner managing binaries with `installer`.
    #[must_use]
    pub fn with_installer(installer: ManagedInstaller) -> Self {
        Self {
            installer: Arc::new(installer),
            sleeper: Arc::new(RuntimeSleeper),
            listeners: UpdateListeners::default(),
            updaters: Mutex::new(BTreeMap::new()),
        }
    }

    /// This provisioner, with background updaters waiting on `sleeper`.
    #[must_use]
    pub fn with_sleeper(mut self, sleeper: Arc<dyn Sleeper>) -> Self {
        self.sleeper = sleeper;
        self
    }

    /// The managed installer.
    #[must_use]
    pub const fn installer(&self) -> &Arc<ManagedInstaller> {
        &self.installer
    }

    /// Tells `listener` whenever a managed binary is installed or updated
    /// (by [`Self::apply`], [`Self::update`], or a background updater).
    pub fn on_update(&self, listener: UpdateListener) {
        self.listeners.add(listener);
    }

    /// The program `provisioning` runs: `yt-dlp` (looked up on the `PATH`),
    /// the explicit path, or the managed binary's path.
    #[must_use]
    pub fn program(&self, provisioning: &YtDlpProvisioning) -> PathBuf {
        match provisioning {
            YtDlpProvisioning::System => PathBuf::from(SYSTEM_PROGRAM),
            YtDlpProvisioning::Path { path } => path.clone(),
            YtDlpProvisioning::Managed { channel, .. } => self.installer.binary_path(*channel),
        }
    }

    /// A runner for [`Self::program`].
    #[must_use]
    pub fn runner(&self, provisioning: &YtDlpProvisioning) -> Arc<dyn YtDlpRunner> {
        Arc::new(ProcessYtDlpRunner::new(self.program(provisioning)))
    }

    /// The managed install `provisioning` uses, when it is managed and
    /// installed.
    #[must_use]
    pub fn managed_install(&self, provisioning: &YtDlpProvisioning) -> Option<ManagedInstall> {
        match provisioning {
            YtDlpProvisioning::Managed { channel, .. } => self.installer.installed(*channel),
            YtDlpProvisioning::System | YtDlpProvisioning::Path { .. } => None,
        }
    }

    /// Puts `provisioning` in place. For a managed one: installs the
    /// release when nothing is installed, checks that the binary finds a
    /// JavaScript runtime (warning when it doesn't), and starts the
    /// channel's background updater (or stops it, without auto-update).
    /// Nothing happens for the others.
    ///
    /// # Errors
    ///
    /// * Whatever [`ManagedInstaller::ensure`] fails with
    pub async fn apply(
        &self,
        provisioning: &YtDlpProvisioning,
    ) -> Result<Option<UpdateOutcome>, ProvisionError> {
        let YtDlpProvisioning::Managed {
            channel,
            auto_update,
            update_interval,
        } = provisioning
        else {
            return Ok(None);
        };

        let outcome = self.installer.ensure(*channel).await?;
        self.listeners.notify(&outcome);
        if outcome.changed() {
            let runner = self.runner(provisioning);
            if runtime::probe(runner.as_ref())
                .await
                .is_some_and(|runtimes| runtimes.is_empty())
            {
                log::warn!("apply: {}", runtime::MISSING_MESSAGE);
            }
        }

        if *auto_update {
            self.start_auto_update(*channel, *update_interval);
        } else {
            self.stop_auto_update(*channel);
        }
        Ok(Some(outcome))
    }

    /// Checks `channel`'s release now and installs it if it is new.
    ///
    /// # Errors
    ///
    /// * Whatever [`ManagedInstaller::update`] fails with
    pub async fn update(&self, channel: ReleaseChannel) -> Result<UpdateOutcome, ProvisionError> {
        let outcome = self.installer.update(channel).await?;
        self.listeners.notify(&outcome);
        Ok(outcome)
    }

    /// Starts checking `channel` for updates every `interval` in the
    /// background (restarting the check schedule when the interval
    /// changed). Needs a `switchy_async` runtime.
    pub fn start_auto_update(&self, channel: ReleaseChannel, interval: Duration) {
        let mut updaters = self.updaters.lock().unwrap_or_else(PoisonError::into_inner);
        if updaters
            .get(&channel)
            .is_some_and(|running| running.interval == interval && !running.task.is_finished())
        {
            return;
        }
        let wake = Arc::new(Notify::new());
        let updater = AutoUpdater::new(
            self.installer.clone(),
            channel,
            interval,
            self.sleeper.clone(),
        )
        .with_listeners(self.listeners.clone());
        let task = switchy_async::task::spawn(updater.run(wake.clone()));
        log::debug!(
            "start_auto_update: checking yt-dlp {channel} every {}s",
            interval.as_secs()
        );
        // Replacing a running updater drops (aborts) it.
        updaters.insert(
            channel,
            RunningUpdater {
                interval,
                wake,
                task,
            },
        );
    }

    /// Stops `channel`'s background updater. Returns whether one ran.
    pub fn stop_auto_update(&self, channel: ReleaseChannel) -> bool {
        self.updaters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&channel)
            .is_some()
    }

    /// Makes `channel`'s background updater check now. Returns whether one
    /// runs.
    pub fn check_now(&self, channel: ReleaseChannel) -> bool {
        self.updaters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&channel)
            .is_some_and(|running| {
                running.wake.notify_one();
                true
            })
    }

    /// Whether `channel` has a background updater.
    #[must_use]
    pub fn is_auto_updating(&self, channel: ReleaseChannel) -> bool {
        self.updaters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&channel)
    }

    /// The channels with a background updater.
    #[must_use]
    pub fn auto_updating_channels(&self) -> Vec<ReleaseChannel> {
        self.updaters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .copied()
            .collect()
    }
}
