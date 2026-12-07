//! Request pacing: a minimum interval between `InnerTube` requests, and
//! retries with backoff when `YouTube` answers `429 Too Many Requests`.
//!
//! Time comes from `switchy_time` (so a simulation controls it) and waiting
//! goes through a [`Sleeper`], which tests replace with one that advances the
//! simulated clock.

use std::{
    sync::{Mutex, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use moosicbox_youtube_models::config::PacingConfig;
use switchy_time::Instant;

/// Waits.
#[async_trait]
pub trait Sleeper: Send + Sync {
    /// Returns after `duration`.
    async fn sleep(&self, duration: Duration);
}

/// [`Sleeper`] on the `switchy_async` runtime's timer.
#[derive(Debug, Clone, Copy, Default)]
pub struct RuntimeSleeper;

#[async_trait]
impl Sleeper for RuntimeSleeper {
    async fn sleep(&self, duration: Duration) {
        switchy_async::time::sleep(duration).await;
    }
}

/// Spaces requests at least an interval apart.
///
/// Each request reserves the next free slot (now, or one interval after the
/// previous slot, whichever is later) and waits for it, so concurrent requests
/// queue up instead of bursting.
#[derive(Debug)]
pub struct Pacer {
    interval: Duration,
    next_slot: Mutex<Option<Instant>>,
}

impl Pacer {
    /// A pacer that spaces requests `interval` apart (no spacing for zero).
    #[must_use]
    pub const fn new(interval: Duration) -> Self {
        Self {
            interval,
            next_slot: Mutex::new(None),
        }
    }

    /// The spacing between requests.
    #[must_use]
    pub const fn interval(&self) -> Duration {
        self.interval
    }

    /// Reserves the next slot and returns how long to wait for it.
    #[must_use]
    pub fn reserve(&self) -> Duration {
        let now = Instant::now();
        let mut next_slot = self
            .next_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // A slot that has passed (or belongs to another clock, as a simulated
        // run's instants do on another thread) leaves the request free to go.
        let (slot, delay) = next_slot
            .and_then(|slot| Some((slot, slot.checked_duration_since(now)?)))
            .unwrap_or((now, Duration::ZERO));
        *next_slot = slot.checked_add(self.interval);
        drop(next_slot);
        delay
    }

    /// Waits for the next slot.
    pub async fn wait(&self, sleeper: &dyn Sleeper) {
        let delay = self.reserve();
        if !delay.is_zero() {
            log::trace!("InnerTube pacing: waiting {delay:?}");
            sleeper.sleep(delay).await;
        }
    }
}

/// How rate-limited requests are retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// How many times a `429` is retried before giving up.
    pub max_retries: u32,
    /// The wait before the first retry; each later retry waits twice as long.
    pub base_delay: Duration,
    /// The longest wait, also capping a server's `Retry-After`.
    pub max_delay: Duration,
}

impl RetryPolicy {
    /// The default first retry delay.
    pub const DEFAULT_BASE_DELAY: Duration = Duration::from_secs(1);
    /// The default longest delay.
    pub const DEFAULT_MAX_DELAY: Duration = Duration::from_secs(60);

    /// A policy retrying `max_retries` times with the default delays.
    #[must_use]
    pub const fn new(max_retries: u32) -> Self {
        Self {
            max_retries,
            base_delay: Self::DEFAULT_BASE_DELAY,
            max_delay: Self::DEFAULT_MAX_DELAY,
        }
    }

    /// How long to wait before retry number `attempt` (0 for the first):
    /// the server's `Retry-After` seconds when given, else exponential
    /// backoff, capped at [`Self::max_delay`].
    #[must_use]
    pub fn delay(&self, attempt: u32, retry_after: Option<&str>) -> Duration {
        let delay = retry_after
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map_or_else(
                || {
                    self.base_delay
                        .saturating_mul(2_u32.saturating_pow(attempt.min(31)))
                },
                Duration::from_secs,
            );
        delay.min(self.max_delay)
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::new(moosicbox_youtube_models::config::DEFAULT_MAX_RETRIES)
    }
}

impl From<PacingConfig> for RetryPolicy {
    fn from(value: PacingConfig) -> Self {
        Self::new(value.max_retries)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use pretty_assertions::assert_eq;

    use super::*;

    /// A [`Sleeper`] that advances the simulated clock instead of waiting, and
    /// records every wait.
    #[derive(Debug, Default, Clone)]
    pub struct SimulatedSleeper {
        pub sleeps: Arc<Mutex<Vec<Duration>>>,
    }

    impl SimulatedSleeper {
        pub fn sleeps(&self) -> Vec<Duration> {
            self.sleeps.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Sleeper for SimulatedSleeper {
        async fn sleep(&self, duration: Duration) {
            self.sleeps.lock().unwrap().push(duration);
            let _ = switchy_time::simulator::advance_to(
                switchy_time::simulator::instant_now() + duration,
            );
        }
    }

    /// One simulated millisecond per step, so waits are exact.
    pub fn millisecond_steps() {
        switchy_time::simulator::set_step_multiplier(1);
        switchy_time::simulator::reset_step();
    }

    #[test]
    fn requests_are_spaced_by_the_interval() {
        millisecond_steps();
        let pacer = Pacer::new(Duration::from_millis(100));

        assert_eq!(pacer.reserve(), Duration::ZERO);
        assert_eq!(pacer.reserve(), Duration::from_millis(100));
        assert_eq!(pacer.reserve(), Duration::from_millis(200));

        // Once the reserved slots have passed, the next request goes at once.
        let _ = switchy_time::simulator::advance_to(
            switchy_time::simulator::instant_now() + Duration::from_secs(1),
        );
        assert_eq!(pacer.reserve(), Duration::ZERO);
        assert_eq!(pacer.interval(), Duration::from_millis(100));
    }

    #[test]
    fn a_partly_elapsed_interval_is_waited_out() {
        millisecond_steps();
        let pacer = Pacer::new(Duration::from_millis(100));

        assert_eq!(pacer.reserve(), Duration::ZERO);
        let _ = switchy_time::simulator::advance_to(
            switchy_time::simulator::instant_now() + Duration::from_millis(30),
        );
        assert_eq!(pacer.reserve(), Duration::from_millis(70));
    }

    #[test]
    fn a_slot_from_a_reset_clock_is_ignored() {
        millisecond_steps();
        let pacer = Pacer::new(Duration::from_millis(100));
        assert_eq!(pacer.reserve(), Duration::ZERO);
        assert_eq!(pacer.reserve(), Duration::from_millis(100));

        // A reset clock starts a new generation: the old slot isn't comparable.
        millisecond_steps();
        assert_eq!(pacer.reserve(), Duration::ZERO);
    }

    #[test]
    fn a_zero_interval_never_waits() {
        millisecond_steps();
        let pacer = Pacer::new(Duration::ZERO);
        for _ in 0..3 {
            assert_eq!(pacer.reserve(), Duration::ZERO);
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn waiting_sleeps_only_when_a_slot_is_taken() {
        millisecond_steps();
        let pacer = Pacer::new(Duration::from_millis(250));
        let sleeper = SimulatedSleeper::default();

        let start = Instant::now();
        pacer.wait(&sleeper).await;
        pacer.wait(&sleeper).await;
        pacer.wait(&sleeper).await;

        assert_eq!(
            sleeper.sleeps(),
            vec![Duration::from_millis(250), Duration::from_millis(250)]
        );
        assert_eq!(start.elapsed(), Duration::from_millis(500));
    }

    #[test]
    fn backoff_doubles_and_is_capped() {
        let policy = RetryPolicy {
            max_retries: 10,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(10),
        };
        let delays = (0..6).map(|n| policy.delay(n, None)).collect::<Vec<_>>();
        assert_eq!(
            delays,
            [1, 2, 4, 8, 10, 10].map(Duration::from_secs).to_vec()
        );
        assert_eq!(policy.delay(u32::MAX, None), Duration::from_secs(10));
    }

    #[test]
    fn retry_after_seconds_win_but_are_capped() {
        let policy = RetryPolicy::new(3);
        assert_eq!(policy.delay(0, Some("7")), Duration::from_secs(7));
        assert_eq!(policy.delay(2, Some(" 2 ")), Duration::from_secs(2));
        assert_eq!(
            policy.delay(0, Some("3600")),
            RetryPolicy::DEFAULT_MAX_DELAY
        );
        // An HTTP date (or garbage) falls back to backoff.
        assert_eq!(
            policy.delay(1, Some("Wed, 21 Oct 2026 07:28:00 GMT")),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn the_policy_follows_the_pacing_config() {
        let policy = RetryPolicy::from(PacingConfig {
            min_request_interval: Duration::from_millis(5),
            max_retries: 9,
        });
        assert_eq!(policy.max_retries, 9);
        assert_eq!(policy.base_delay, RetryPolicy::DEFAULT_BASE_DELAY);
        assert_eq!(
            RetryPolicy::default().max_retries,
            moosicbox_youtube_models::config::DEFAULT_MAX_RETRIES
        );
    }
}
