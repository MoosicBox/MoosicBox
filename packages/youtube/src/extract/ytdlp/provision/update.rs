//! Keeping a managed yt-dlp current.
//!
//! [`AutoUpdater`] checks the release every update interval (counted from
//! the last check, which survives restarts in `install.json`), retries
//! failed checks sooner with backoff, and tells [`UpdateListeners`] when a
//! new binary is in.

use std::{
    sync::{Arc, RwLock},
    time::Duration,
};

use moosicbox_youtube_models::ytdlp::{ReleaseChannel, UpdateOutcome};
use switchy_async::sync::Notify;

use super::{ProvisionError, install::ManagedInstaller, install::unix_now};
use crate::innertube::pacing::Sleeper;

/// The first retry after a failed check.
pub const RETRY_BASE: Duration = Duration::from_mins(1);

/// The longest wait between retries of failed checks (or the update
/// interval, when that is shorter).
pub const RETRY_MAX: Duration = Duration::from_hours(1);

/// How long until a check is due at `now`.
///
/// It is due `interval` after `last_checked` (both in seconds since the Unix
/// epoch), or right away when there has been no check. A last check in the
/// future (the clock went back) counts as now.
#[must_use]
pub fn update_due_in(last_checked: Option<u64>, now: u64, interval: Duration) -> Duration {
    last_checked.map_or(Duration::ZERO, |last_checked| {
        interval.saturating_sub(Duration::from_secs(now.saturating_sub(last_checked)))
    })
}

/// How long to wait after `failures` failed checks in a row: [`RETRY_BASE`],
/// doubling each time, at most [`RETRY_MAX`] and at most `interval`.
#[must_use]
pub fn retry_delay(failures: u32, interval: Duration) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    RETRY_BASE
        .saturating_mul(1 << doublings)
        .min(RETRY_MAX)
        .min(interval)
}

/// Called with what an install or update did.
pub type UpdateListener = Arc<dyn Fn(&UpdateOutcome) + Send + Sync>;

/// The listeners told when a new binary is installed (for instance to reset
/// `StreamCache::reset_outdated`).
#[derive(Clone, Default)]
pub struct UpdateListeners(Arc<RwLock<Vec<UpdateListener>>>);

impl std::fmt::Debug for UpdateListeners {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateListeners")
            .field("len", &self.len())
            .finish()
    }
}

impl UpdateListeners {
    /// Adds `listener`.
    pub fn add(&self, listener: UpdateListener) {
        self.0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(listener);
    }

    /// How many listeners there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Tells every listener about `outcome` when it installed a binary.
    pub fn notify(&self, outcome: &UpdateOutcome) {
        if !outcome.changed() {
            return;
        }
        let listeners = self
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for listener in listeners {
            listener(outcome);
        }
    }
}

/// Checks one channel's release on a schedule.
pub struct AutoUpdater {
    installer: Arc<ManagedInstaller>,
    channel: ReleaseChannel,
    interval: Duration,
    sleeper: Arc<dyn Sleeper>,
    listeners: UpdateListeners,
    failures: u32,
}

impl std::fmt::Debug for AutoUpdater {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoUpdater")
            .field("channel", &self.channel)
            .field("interval", &self.interval)
            .field("failures", &self.failures)
            .finish_non_exhaustive()
    }
}

impl AutoUpdater {
    /// An updater checking `channel` every `interval`, waiting with
    /// `sleeper`.
    #[must_use]
    pub fn new(
        installer: Arc<ManagedInstaller>,
        channel: ReleaseChannel,
        interval: Duration,
        sleeper: Arc<dyn Sleeper>,
    ) -> Self {
        Self {
            installer,
            channel,
            interval,
            sleeper,
            listeners: UpdateListeners::default(),
            failures: 0,
        }
    }

    /// This updater, telling `listeners` about new binaries.
    #[must_use]
    pub fn with_listeners(mut self, listeners: UpdateListeners) -> Self {
        self.listeners = listeners;
        self
    }

    /// How many checks in a row have failed.
    #[must_use]
    pub const fn failures(&self) -> u32 {
        self.failures
    }

    /// How long until the next check: the retry backoff after a failure,
    /// else until `interval` after the last check (now, without one).
    #[must_use]
    pub fn next_wait(&self) -> Duration {
        if self.failures > 0 {
            return retry_delay(self.failures, self.interval);
        }
        update_due_in(
            self.installer
                .installed(self.channel)
                .map(|install| install.last_checked),
            unix_now(),
            self.interval,
        )
    }

    /// Checks for and installs an update now, telling the listeners about a
    /// new binary.
    ///
    /// # Errors
    ///
    /// * Whatever [`ManagedInstaller::update`] fails with (counted for the
    ///   retry backoff)
    pub async fn check(&mut self) -> Result<UpdateOutcome, ProvisionError> {
        match self.installer.update(self.channel).await {
            Ok(outcome) => {
                self.failures = 0;
                self.listeners.notify(&outcome);
                Ok(outcome)
            }
            Err(error) => {
                self.failures = self.failures.saturating_add(1);
                Err(error)
            }
        }
    }

    /// Checks whenever one is due, or `wake` is notified, forever.
    pub async fn run(mut self, wake: Arc<Notify>) {
        loop {
            let wait = self.next_wait();
            log::debug!(
                "run: next yt-dlp {} check in {}s",
                self.channel,
                wait.as_secs()
            );
            if !wait.is_zero() {
                let sleep = self.sleeper.sleep(wait);
                let woken = wake.notified();
                switchy_async::futures::future::select(Box::pin(sleep), Box::pin(woken)).await;
            }
            match self.check().await {
                Ok(outcome) if outcome.changed() => log::info!(
                    "run: yt-dlp {} updated to {}",
                    self.channel,
                    outcome.install().version.as_deref().unwrap_or("?")
                ),
                Ok(_) => {}
                Err(error) => log::warn!(
                    "run: yt-dlp {} update check failed ({} in a row): {error}",
                    self.channel,
                    self.failures
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn checks_are_due_an_interval_after_the_last() {
        let day = Duration::from_hours(24);
        assert_eq!(update_due_in(None, 1_000, day), Duration::ZERO);
        assert_eq!(update_due_in(Some(1_000), 1_000, day), day);
        assert_eq!(
            update_due_in(Some(1_000), 1_000 + 3_600, day),
            Duration::from_hours(23)
        );
        assert_eq!(
            update_due_in(Some(1_000), 1_000 + 86_400, day),
            Duration::ZERO
        );
        assert_eq!(update_due_in(Some(1_000), 999_999, day), Duration::ZERO);
        // The clock went back.
        assert_eq!(update_due_in(Some(5_000), 1_000, day), day);
    }

    #[test]
    fn failed_checks_back_off_up_to_an_hour_or_the_interval() {
        let day = Duration::from_hours(24);
        assert_eq!(retry_delay(1, day), Duration::from_mins(1));
        assert_eq!(retry_delay(2, day), Duration::from_mins(2));
        assert_eq!(retry_delay(3, day), Duration::from_mins(4));
        assert_eq!(retry_delay(7, day), Duration::from_mins(60));
        assert_eq!(retry_delay(8, day), RETRY_MAX);
        assert_eq!(retry_delay(u32::MAX, day), RETRY_MAX);
        assert_eq!(
            retry_delay(5, Duration::from_mins(5)),
            Duration::from_mins(5)
        );
        assert_eq!(retry_delay(0, day), RETRY_BASE);
    }

    #[test]
    fn listeners_hear_only_about_new_binaries() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use moosicbox_youtube_models::ytdlp::ManagedInstall;

        let listeners = UpdateListeners::default();
        assert!(listeners.is_empty());
        let heard = Arc::new(AtomicUsize::new(0));
        let counter = heard.clone();
        listeners.add(Arc::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(listeners.len(), 1);

        let install = ManagedInstall {
            channel: ReleaseChannel::Stable,
            asset: "yt-dlp_linux".into(),
            sha256: String::new(),
            version: None,
            installed_at: 0,
            last_checked: 0,
        };
        listeners.notify(&UpdateOutcome::UpToDate {
            install: install.clone(),
        });
        assert_eq!(heard.load(Ordering::SeqCst), 0);
        listeners.notify(&UpdateOutcome::Installed { install });
        assert_eq!(heard.load(Ordering::SeqCst), 1);
        assert_eq!(format!("{listeners:?}"), "UpdateListeners { len: 1 }");
    }
}
