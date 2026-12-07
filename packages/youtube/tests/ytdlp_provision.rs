//! Managed yt-dlp provisioning against a fake release server: install,
//! checksum verification, the atomic swap (a mismatched, oversized, broken,
//! or interrupted download leaves the old binary as it was), update checks,
//! the auto-update schedule under simulated time, and the provisioner's
//! background updaters. The "binaries" are shell scripts, so this is Unix
//! only.

#![cfg(unix)]
#![allow(clippy::too_many_lines)]

use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use moosicbox_youtube::{
    extract::ytdlp::provision::{
        AutoUpdater, FetchError, ManagedInstaller, Platform, ProvisionError, ReleaseFetcher,
        YtDlpProvisioner, checksum::sha256, install::STATE_FILE,
    },
    innertube::pacing::Sleeper,
};
use moosicbox_youtube_models::ytdlp::{ReleaseChannel, UpdateOutcome, YtDlpProvisioning};
use pretty_assertions::assert_eq;

const STABLE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const NIGHTLY: &str = "https://github.com/yt-dlp/yt-dlp-nightly-builds/releases/latest/download";
const LINUX: Platform = Platform {
    os: "linux",
    arch: "x86_64",
    musl: false,
};
const DAY: Duration = Duration::from_hours(24);

/// A stand-in yt-dlp that prints `version`, and lists Deno when run
/// verbose.
fn script(version: &str) -> Vec<u8> {
    format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo {version}; exit 0; fi\n\
         echo '[debug] JS runtimes: deno-2.9.8' >&2\nexit 2\n"
    )
    .into_bytes()
}

/// How a download goes wrong.
#[derive(Debug, Clone, Copy)]
enum Fault {
    /// It breaks off after this many bytes
    InterruptAfter(usize),
}

/// A release server: files by URL, a fault per URL, and the requests made.
#[derive(Default)]
struct FakeReleases {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    faults: Mutex<BTreeMap<String, Fault>>,
    requests: Mutex<Vec<String>>,
}

impl FakeReleases {
    /// Publishes `binary` as `asset` in `base`, with a matching
    /// `SHA2-256SUMS` (that also lists another asset).
    fn publish(&self, base: &str, asset: &str, binary: &[u8]) {
        self.publish_with_sum(base, asset, binary, &sha256(binary));
    }

    fn publish_with_sum(&self, base: &str, asset: &str, binary: &[u8], sum: &str) {
        let mut files = self.files.lock().unwrap();
        files.insert(format!("{base}/{asset}"), binary.to_vec());
        files.insert(
            format!("{base}/SHA2-256SUMS"),
            format!("{}  yt-dlp.exe\n{sum}  {asset}\n", "0".repeat(64)).into_bytes(),
        );
    }

    fn set(&self, url: &str, body: &[u8]) {
        self.files
            .lock()
            .unwrap()
            .insert(url.to_string(), body.to_vec());
    }

    fn remove(&self, url: &str) {
        self.files.lock().unwrap().remove(url);
    }

    fn fault(&self, url: &str, fault: Option<Fault>) {
        let mut faults = self.faults.lock().unwrap();
        match fault {
            Some(fault) => faults.insert(url.to_string(), fault),
            None => faults.remove(url),
        };
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn downloads(&self) -> usize {
        self.requests()
            .iter()
            .filter(|url| !url.ends_with("SHA2-256SUMS"))
            .count()
    }

    fn get(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        self.requests.lock().unwrap().push(url.to_string());
        self.files
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(|| FetchError::Status {
                url: url.to_string(),
                status: 404,
            })
    }
}

#[async_trait]
impl ReleaseFetcher for FakeReleases {
    async fn fetch_text(&self, url: &str) -> Result<String, FetchError> {
        Ok(String::from_utf8(self.get(url)?).unwrap())
    }

    async fn download(&self, url: &str, sink: &mut (dyn Write + Send)) -> Result<u64, FetchError> {
        let body = self.get(url)?;
        let fault = self.faults.lock().unwrap().get(url).copied();
        let write = |sink: &mut (dyn Write + Send), bytes: &[u8]| {
            sink.write_all(bytes).map_err(|source| FetchError::Write {
                url: url.to_string(),
                source,
            })
        };
        match fault {
            Some(Fault::InterruptAfter(len)) => {
                write(sink, &body[..len])?;
                Err(FetchError::Request {
                    url: url.to_string(),
                    message: "connection reset".into(),
                })
            }
            None => {
                // In two chunks, like a stream.
                let (head, tail) = body.split_at(body.len() / 2);
                write(sink, head)?;
                write(sink, tail)?;
                Ok(body.len() as u64)
            }
        }
    }
}

/// One simulated millisecond per step from Unix time 1 700 000 000 s.
fn simulated_clock() {
    switchy_time::simulator::set_step_multiplier(1);
    switchy_time::simulator::set_epoch_offset(1_700_000_000_000);
    switchy_time::simulator::reset_step();
}

fn advance(duration: Duration) {
    let _ = switchy_time::simulator::advance_to(switchy_time::simulator::instant_now() + duration);
}

fn now_secs() -> u64 {
    switchy_time::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

struct Setup {
    dir: tempfile::TempDir,
    releases: Arc<FakeReleases>,
    installer: Arc<ManagedInstaller>,
}

impl Setup {
    fn new() -> Self {
        Self::with(|installer| installer)
    }

    fn with(configure: impl FnOnce(ManagedInstaller) -> ManagedInstaller) -> Self {
        simulated_clock();
        let dir = tempfile::tempdir().unwrap();
        let releases = Arc::new(FakeReleases::default());
        let installer = configure(
            ManagedInstaller::new(dir.path().join("yt-dlp"), releases.clone()).with_platform(LINUX),
        );
        Self {
            dir,
            releases,
            installer: Arc::new(installer),
        }
    }

    fn binary(&self) -> PathBuf {
        self.installer.binary_path(ReleaseChannel::Stable)
    }

    fn files_in_channel_dir(&self) -> Vec<String> {
        let mut files: Vec<String> = std::fs::read_dir(self.installer.dir(ReleaseChannel::Stable))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        files
    }

    /// Installs version `old` and returns its bytes.
    async fn install(&self, version: &str) -> Vec<u8> {
        let binary = script(version);
        self.releases.publish(STABLE, "yt-dlp_linux", &binary);
        self.installer.update(ReleaseChannel::Stable).await.unwrap();
        binary
    }

    /// Asserts the installed binary is still `binary`, with no leftovers.
    fn assert_intact(&self, binary: &[u8], version: &str) {
        assert_eq!(std::fs::read(self.binary()).unwrap(), binary);
        assert_eq!(self.files_in_channel_dir(), [STATE_FILE, "yt-dlp"]);
        assert_eq!(
            self.installer
                .installed(ReleaseChannel::Stable)
                .unwrap()
                .version
                .as_deref(),
            Some(version)
        );
    }
}

#[test_log::test(switchy_async::test)]
async fn a_release_is_installed_verified_and_recorded() {
    let setup = Setup::new();
    assert_eq!(setup.installer.installed(ReleaseChannel::Stable), None);
    let binary = script("2026.11.23");
    setup.releases.publish(STABLE, "yt-dlp_linux", &binary);

    let outcome = setup
        .installer
        .ensure(ReleaseChannel::Stable)
        .await
        .unwrap();

    let UpdateOutcome::Installed { install } = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(install.channel, ReleaseChannel::Stable);
    assert_eq!(install.asset, "yt-dlp_linux");
    assert_eq!(install.sha256, sha256(&binary));
    assert_eq!(install.version.as_deref(), Some("2026.11.23"));
    assert_eq!(install.installed_at, 1_700_000_000);
    assert_eq!(install.last_checked, 1_700_000_000);

    let path = setup.binary();
    assert_eq!(
        path,
        setup.dir.path().join("yt-dlp/stable/yt-dlp"),
        "a channel directory per channel"
    );
    assert_eq!(std::fs::read(&path).unwrap(), binary);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(setup.files_in_channel_dir(), [STATE_FILE, "yt-dlp"]);
    assert_eq!(
        setup.installer.installed(ReleaseChannel::Stable).as_ref(),
        Some(install)
    );
    assert_eq!(
        setup.releases.requests(),
        [
            format!("{STABLE}/SHA2-256SUMS"),
            format!("{STABLE}/yt-dlp_linux")
        ]
    );

    // `ensure` doesn't check an existing install.
    let again = setup
        .installer
        .ensure(ReleaseChannel::Stable)
        .await
        .unwrap();
    assert_eq!(
        again,
        UpdateOutcome::UpToDate {
            install: install.clone()
        }
    );
    assert_eq!(setup.releases.requests().len(), 2);

    // Nightly is a separate install from its own repository.
    setup
        .releases
        .publish(NIGHTLY, "yt-dlp_linux", &script("2026.12.05.232"));
    let nightly = setup
        .installer
        .ensure(ReleaseChannel::Nightly)
        .await
        .unwrap();
    assert_eq!(nightly.install().version.as_deref(), Some("2026.12.05.232"));
    assert_eq!(
        setup.installer.binary_path(ReleaseChannel::Nightly),
        setup.dir.path().join("yt-dlp/nightly/yt-dlp")
    );
    assert_eq!(std::fs::read(setup.binary()).unwrap(), binary);
}

#[test_log::test(switchy_async::test)]
async fn an_unchanged_release_is_only_recorded_as_checked() {
    let setup = Setup::new();
    let binary = setup.install("2026.11.23").await;
    let installed = setup.installer.installed(ReleaseChannel::Stable).unwrap();

    advance(Duration::from_hours(5));
    let outcome = setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap();

    let UpdateOutcome::UpToDate { install } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(install.installed_at, installed.installed_at);
    assert_eq!(install.last_checked, installed.last_checked + 5 * 3600);
    assert_eq!(setup.releases.downloads(), 1, "no second download");
    setup.assert_intact(&binary, "2026.11.23");
    assert_eq!(
        setup.installer.installed(ReleaseChannel::Stable).unwrap(),
        install
    );
}

#[test_log::test(switchy_async::test)]
async fn a_new_release_replaces_the_binary() {
    let setup = Setup::new();
    setup.install("2026.11.23").await;
    advance(Duration::from_hours(24));
    let new = script("2026.12.01");
    setup.releases.publish(STABLE, "yt-dlp_linux", &new);

    let outcome = setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap();

    let UpdateOutcome::Updated { previous, install } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(previous.as_deref(), Some("2026.11.23"));
    assert_eq!(install.version.as_deref(), Some("2026.12.01"));
    assert_eq!(install.installed_at, 1_700_000_000 + 86_400);
    setup.assert_intact(&new, "2026.12.01");
}

#[test_log::test(switchy_async::test)]
async fn a_checksum_mismatch_is_rejected_and_the_old_binary_kept() {
    let setup = Setup::new();
    let old = setup.install("2026.11.23").await;
    let tampered = script("2026.12.01");
    let listed = sha256(b"what the release really is");
    setup
        .releases
        .publish_with_sum(STABLE, "yt-dlp_linux", &tampered, &listed);

    let error = setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap_err();

    match &error {
        ProvisionError::ChecksumMismatch {
            asset,
            expected,
            actual,
        } => {
            assert_eq!(asset, "yt-dlp_linux");
            assert_eq!(expected, &listed);
            assert_eq!(actual, &sha256(&tampered));
        }
        other => panic!("{other:?}"),
    }
    assert!(
        error.to_string().contains("but the release lists"),
        "{error}"
    );
    setup.assert_intact(&old, "2026.11.23");

    // A first install is refused too: nothing is installed.
    let fresh = Setup::new();
    fresh
        .releases
        .publish_with_sum(STABLE, "yt-dlp_linux", &tampered, &listed);
    assert!(matches!(
        fresh.installer.ensure(ReleaseChannel::Stable).await,
        Err(ProvisionError::ChecksumMismatch { .. })
    ));
    assert!(!fresh.binary().exists());
    assert_eq!(fresh.installer.installed(ReleaseChannel::Stable), None);
    assert_eq!(fresh.files_in_channel_dir(), Vec::<String>::new());
}

#[test_log::test(switchy_async::test)]
async fn an_interrupted_download_leaves_the_old_binary_intact() {
    let setup = Setup::new();
    let old = setup.install("2026.11.23").await;
    let new = script("2026.12.01");
    setup.releases.publish(STABLE, "yt-dlp_linux", &new);
    let url = format!("{STABLE}/yt-dlp_linux");
    setup.releases.fault(&url, Some(Fault::InterruptAfter(10)));

    let error = setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap_err();

    assert!(
        matches!(&error, ProvisionError::Fetch(FetchError::Request { message, .. }) if message == "connection reset"),
        "{error:?}"
    );
    setup.assert_intact(&old, "2026.11.23");

    // The next check gets the whole file.
    setup.releases.fault(&url, None);
    let outcome = setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap();
    assert!(matches!(outcome, UpdateOutcome::Updated { .. }));
    setup.assert_intact(&new, "2026.12.01");
}

#[test_log::test(switchy_async::test)]
async fn a_download_over_the_size_limit_is_refused() {
    let setup = Setup::with(|installer| installer.with_max_binary_size(200));
    let small = setup.install("1").await;
    let mut big = script("2");
    big.extend(std::iter::repeat_n(b'#', 300));
    setup.releases.publish(STABLE, "yt-dlp_linux", &big);

    let error = setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap_err();

    assert!(
        matches!(error, ProvisionError::TooLarge { limit: 200 }),
        "{error:?}"
    );
    setup.assert_intact(&small, "1");
}

#[test_log::test(switchy_async::test)]
async fn a_binary_that_does_not_run_is_refused() {
    let setup = Setup::new();
    let old = setup.install("2026.11.23").await;
    for broken in [
        b"#!/bin/sh\necho 'ModuleNotFoundError' >&2\nexit 1\n".to_vec(),
        b"#!/bin/sh\nexit 0\n".to_vec(),
        b"\x7fELF not really".to_vec(),
    ] {
        setup.releases.publish(STABLE, "yt-dlp_linux", &broken);

        let error = setup
            .installer
            .update(ReleaseChannel::Stable)
            .await
            .unwrap_err();

        assert!(
            matches!(&error, ProvisionError::BrokenBinary { .. }),
            "{error:?}"
        );
        assert!(error.to_string().contains("doesn't run"), "{error}");
        setup.assert_intact(&old, "2026.11.23");
    }
}

#[test_log::test(switchy_async::test)]
async fn bad_or_missing_release_files_are_errors() {
    let setup = Setup::new();
    let sums = format!("{STABLE}/SHA2-256SUMS");

    let error = setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            ProvisionError::Fetch(FetchError::Status { status: 404, url }) if *url == sums
        ),
        "{error:?}"
    );

    setup.releases.set(&sums, b"not a checksum list\n");
    let error = setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ProvisionError::InvalidChecksums(e) if e.line == 1),
        "{error:?}"
    );

    setup.releases.set(
        &sums,
        format!("{}  yt-dlp_macos\n", "a".repeat(64)).as_bytes(),
    );
    let error = setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ProvisionError::MissingChecksum { asset } if asset == "yt-dlp_linux"),
        "{error:?}"
    );

    // Listed but not downloadable.
    setup.releases.publish(STABLE, "yt-dlp_linux", b"x");
    setup.releases.remove(&format!("{STABLE}/yt-dlp_linux"));
    let error = setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            ProvisionError::Fetch(FetchError::Status { status: 404, .. })
        ),
        "{error:?}"
    );
    assert_eq!(setup.files_in_channel_dir(), Vec::<String>::new());

    let unsupported = Setup::with(|installer| {
        installer.with_platform(Platform {
            os: "windows",
            arch: "arm",
            musl: false,
        })
    });
    let error = unsupported
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ProvisionError::UnsupportedPlatform { platform } if platform == "windows-arm"),
        "{error:?}"
    );
    assert_eq!(unsupported.releases.requests(), Vec::<String>::new());
}

#[test_log::test(switchy_async::test)]
async fn leftovers_and_lost_records_are_repaired() {
    let setup = Setup::new();
    let binary = setup.install("2026.11.23").await;
    let dir = setup.installer.dir(ReleaseChannel::Stable);

    // A download a killed process left behind is removed by the next check.
    std::fs::write(dir.join(".yt-dlp-AbC123.part"), b"half").unwrap();
    std::fs::write(dir.join("unrelated"), b"kept").unwrap();
    setup
        .installer
        .update(ReleaseChannel::Stable)
        .await
        .unwrap();
    assert_eq!(
        setup.files_in_channel_dir(),
        [STATE_FILE, "unrelated", "yt-dlp"]
    );
    std::fs::remove_file(dir.join("unrelated")).unwrap();

    // A corrupt record doesn't count as an install; the next check rebuilds
    // it from the binary, which is already the release.
    std::fs::write(dir.join(STATE_FILE), b"{not json").unwrap();
    assert_eq!(setup.installer.installed(ReleaseChannel::Stable), None);
    advance(Duration::from_hours(1));
    let outcome = setup
        .installer
        .ensure(ReleaseChannel::Stable)
        .await
        .unwrap();
    let UpdateOutcome::UpToDate { install } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(install.version.as_deref(), Some("2026.11.23"));
    assert_eq!(install.installed_at, 1_700_000_000 + 3600);
    assert_eq!(setup.releases.downloads(), 1, "no second download");
    setup.assert_intact(&binary, "2026.11.23");

    // A missing binary means no install, whatever the record says.
    std::fs::remove_file(setup.binary()).unwrap();
    assert_eq!(setup.installer.installed(ReleaseChannel::Stable), None);
    let outcome = setup
        .installer
        .ensure(ReleaseChannel::Stable)
        .await
        .unwrap();
    assert!(
        matches!(outcome, UpdateOutcome::Installed { .. }),
        "{outcome:?}"
    );
    setup.assert_intact(&binary, "2026.11.23");
}

/// Records sleeps and advances the simulated clock by them. After `limit`
/// sleeps it reports through `done` and never wakes again.
struct SimulatedSleeper {
    sleeps: Mutex<Vec<Duration>>,
    limit: usize,
    done: Mutex<Option<switchy_async::sync::oneshot::Sender<()>>>,
}

impl SimulatedSleeper {
    fn new(limit: usize) -> (Arc<Self>, switchy_async::sync::oneshot::Receiver<()>) {
        let (sender, receiver) = switchy_async::sync::oneshot::channel();
        (
            Arc::new(Self {
                sleeps: Mutex::new(vec![]),
                limit,
                done: Mutex::new(Some(sender)),
            }),
            receiver,
        )
    }

    fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

#[async_trait]
impl Sleeper for SimulatedSleeper {
    async fn sleep(&self, duration: Duration) {
        let count = {
            let mut sleeps = self.sleeps.lock().unwrap();
            sleeps.push(duration);
            sleeps.len()
        };
        if count >= self.limit {
            if let Some(done) = self.done.lock().unwrap().take() {
                let _ = done.send(());
            }
            std::future::pending::<()>().await;
        }
        advance(duration);
    }
}

#[test_log::test(switchy_async::test)]
async fn checks_follow_the_interval_and_back_off_after_failures() {
    let setup = Setup::new();
    let binary = script("2026.11.23");
    setup.releases.publish(STABLE, "yt-dlp_linux", &binary);
    let sums = format!("{STABLE}/SHA2-256SUMS");
    let (sleeper, _) = SimulatedSleeper::new(usize::MAX);
    let mut updater = AutoUpdater::new(
        setup.installer.clone(),
        ReleaseChannel::Stable,
        DAY,
        sleeper,
    );

    // Never checked: due now.
    assert_eq!(updater.next_wait(), Duration::ZERO);
    assert!(matches!(
        updater.check().await.unwrap(),
        UpdateOutcome::Installed { .. }
    ));
    assert_eq!(updater.next_wait(), DAY);
    advance(Duration::from_hours(10));
    assert_eq!(updater.next_wait(), Duration::from_hours(14));

    // Failed checks retry after 1, 2, 4 minutes...
    let listed = setup.releases.files.lock().unwrap()[&sums].clone();
    setup.releases.remove(&sums);
    for (failures, wait) in [(1, 1), (2, 2), (3, 4)] {
        assert!(updater.check().await.is_err());
        assert_eq!(updater.failures(), failures);
        assert_eq!(updater.next_wait(), Duration::from_mins(wait));
    }

    // ...until one succeeds, which restarts the interval from now.
    setup.releases.set(&sums, &listed);
    assert!(matches!(
        updater.check().await.unwrap(),
        UpdateOutcome::UpToDate { .. }
    ));
    assert_eq!(updater.failures(), 0);
    assert_eq!(updater.next_wait(), DAY);

    // The last check survives a restart.
    advance(Duration::from_hours(6));
    let (sleeper, _) = SimulatedSleeper::new(usize::MAX);
    let restarted = AutoUpdater::new(
        setup.installer.clone(),
        ReleaseChannel::Stable,
        DAY,
        sleeper,
    );
    assert_eq!(restarted.next_wait(), Duration::from_hours(18));
    assert_eq!(
        setup
            .installer
            .installed(ReleaseChannel::Stable)
            .unwrap()
            .last_checked,
        now_secs() - 6 * 3600
    );

    // A shorter interval caps the backoff.
    let (sleeper, _) = SimulatedSleeper::new(usize::MAX);
    let mut short = AutoUpdater::new(
        setup.installer.clone(),
        ReleaseChannel::Stable,
        Duration::from_secs(90),
        sleeper,
    );
    setup.releases.remove(&sums);
    assert!(short.check().await.is_err());
    assert!(short.check().await.is_err());
    assert_eq!(short.next_wait(), Duration::from_secs(90));
}

#[test_log::test(switchy_async::test)]
async fn the_update_loop_checks_once_per_interval() {
    let setup = Setup::new();
    setup
        .releases
        .publish(STABLE, "yt-dlp_linux", &script("2026.11.23"));
    let (sleeper, done) = SimulatedSleeper::new(4);
    let installs = Arc::new(AtomicUsize::new(0));
    let listeners = moosicbox_youtube::extract::ytdlp::provision::UpdateListeners::default();
    let counter = installs.clone();
    listeners.add(Arc::new(move |outcome| {
        assert!(outcome.changed());
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    let updater = AutoUpdater::new(
        setup.installer.clone(),
        ReleaseChannel::Stable,
        DAY,
        sleeper.clone(),
    )
    .with_listeners(listeners);

    let wake = Arc::new(switchy_async::sync::Notify::new());
    let task = switchy_async::task::spawn(updater.run(wake));
    done.await.unwrap();
    task.abort();

    // Installed at once, then checked after each day: three checks, the
    // fourth sleep never ends.
    assert_eq!(sleeper.sleeps(), [DAY, DAY, DAY, DAY]);
    let sums = setup
        .releases
        .requests()
        .iter()
        .filter(|url| url.ends_with("SHA2-256SUMS"))
        .count();
    assert_eq!(sums, 4);
    assert_eq!(setup.releases.downloads(), 1);
    assert_eq!(installs.load(Ordering::SeqCst), 1);
    assert_eq!(
        setup
            .installer
            .installed(ReleaseChannel::Stable)
            .unwrap()
            .last_checked,
        1_700_000_000 + 3 * 86_400
    );
}

/// Waits (in real time) until `condition` holds.
async fn eventually(what: &str, condition: impl Fn() -> bool) {
    for _ in 0..500 {
        if condition() {
            return;
        }
        switchy_async::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

#[test_log::test(switchy_async::test)]
async fn the_provisioner_applies_and_keeps_managed_installs_updated() {
    let setup = Setup::new();
    let (sleeper, _) = SimulatedSleeper::new(1);
    let provisioner = YtDlpProvisioner::with_installer(
        ManagedInstaller::new(setup.installer.root(), setup.releases.clone()).with_platform(LINUX),
    )
    .with_sleeper(sleeper);
    let outcomes = Arc::new(Mutex::new(vec![]));
    let heard = outcomes.clone();
    provisioner.on_update(Arc::new(move |outcome: &UpdateOutcome| {
        heard.lock().unwrap().push(outcome.clone());
    }));

    // The PATH and explicit paths need nothing.
    assert_eq!(
        provisioner.apply(&YtDlpProvisioning::System).await.unwrap(),
        None
    );
    assert_eq!(
        provisioner.program(&YtDlpProvisioning::System),
        Path::new("yt-dlp")
    );
    let explicit = YtDlpProvisioning::Path {
        path: PathBuf::from("/opt/yt-dlp"),
    };
    assert_eq!(provisioner.apply(&explicit).await.unwrap(), None);
    assert_eq!(provisioner.program(&explicit), Path::new("/opt/yt-dlp"));
    assert_eq!(provisioner.managed_install(&explicit), None);
    assert!(provisioner.auto_updating_channels().is_empty());

    // Managed: installed, then kept updated in the background.
    setup
        .releases
        .publish(STABLE, "yt-dlp_linux", &script("2026.11.23"));
    let managed = YtDlpProvisioning::managed(ReleaseChannel::Stable);
    let outcome = provisioner.apply(&managed).await.unwrap().unwrap();
    assert!(matches!(outcome, UpdateOutcome::Installed { .. }));
    assert_eq!(provisioner.program(&managed), setup.binary());
    assert_eq!(
        provisioner.managed_install(&managed).as_ref(),
        Some(outcome.install())
    );
    assert!(provisioner.is_auto_updating(ReleaseChannel::Stable));
    assert_eq!(outcomes.lock().unwrap().len(), 1);

    // The runner runs the managed binary.
    let runner = provisioner.runner(&managed);
    assert_eq!(runner.program(), setup.binary().display().to_string());
    let version = runner
        .run(&["--version".into()], Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(String::from_utf8(version.stdout).unwrap(), "2026.11.23\n");

    // The updater waits a day; `check_now` doesn't.
    setup
        .releases
        .publish(STABLE, "yt-dlp_linux", &script("2026.12.01"));
    assert!(provisioner.check_now(ReleaseChannel::Stable));
    eventually("the background update", || {
        outcomes.lock().unwrap().len() == 2
    })
    .await;
    let updated = outcomes.lock().unwrap()[1].clone();
    assert!(
        matches!(&updated, UpdateOutcome::Updated { previous, install }
            if previous.as_deref() == Some("2026.11.23")
                && install.version.as_deref() == Some("2026.12.01")),
        "{updated:?}"
    );

    // Applying it again installs nothing new and keeps the updater.
    let again = provisioner.apply(&managed).await.unwrap().unwrap();
    assert!(!again.changed());
    assert_eq!(outcomes.lock().unwrap().len(), 2);
    assert_eq!(
        provisioner.auto_updating_channels(),
        [ReleaseChannel::Stable]
    );

    // An explicit update notifies too.
    setup
        .releases
        .publish(STABLE, "yt-dlp_linux", &script("2026.12.02"));
    let explicit_update = provisioner.update(ReleaseChannel::Stable).await.unwrap();
    assert!(explicit_update.changed());
    assert_eq!(outcomes.lock().unwrap().len(), 3);

    // Without auto-update, the updater stops.
    let manual = YtDlpProvisioning::Managed {
        channel: ReleaseChannel::Stable,
        auto_update: false,
        update_interval: DAY,
    };
    provisioner.apply(&manual).await.unwrap();
    assert!(!provisioner.is_auto_updating(ReleaseChannel::Stable));
    assert!(!provisioner.check_now(ReleaseChannel::Stable));
    assert!(!provisioner.stop_auto_update(ReleaseChannel::Stable));

    // A failed install is an error and starts nothing.
    let nightly = YtDlpProvisioning::managed(ReleaseChannel::Nightly);
    assert!(matches!(
        provisioner.apply(&nightly).await,
        Err(ProvisionError::Fetch(FetchError::Status {
            status: 404,
            ..
        }))
    ));
    assert!(!provisioner.is_auto_updating(ReleaseChannel::Nightly));
    assert_eq!(provisioner.managed_install(&nightly), None);
}
