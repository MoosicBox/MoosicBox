//! Time on the native runtime: instants, sleeps, timeouts and intervals.
//!
//! Timers belong to the runtime current when they are created (or first polled) and fire from
//! its driver. A runtime built with `start_paused` has a paused clock: [`Instant::now`] stands
//! still there until [`advance`], or until the runtime has nothing else to do and moves it to
//! the next timer.

// Not `const` where Tokio's are not: code written for either backend must compile on both
// (and would be told to make its own functions `const` on this one only).
#![allow(clippy::missing_const_for_fn)]

use std::{
    fmt,
    future::{Future, IntoFuture},
    ops::{Add, AddAssign, Sub, SubAssign},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

pub use std::time::Duration;

use super::{
    driver::TimerEntry,
    scheduler::{Shared, current},
};

/// Runtimes with a paused clock: while none exists, [`Instant::now`] reads the system clock
/// without looking for the current runtime.
static PAUSED_RUNTIMES: AtomicUsize = AtomicUsize::new(0);

#[allow(clippy::redundant_pub_crate)] // crate-internal, in a module that is public with `time`
pub(crate) fn note_paused(paused: bool) {
    if paused {
        PAUSED_RUNTIMES.fetch_add(1, Ordering::SeqCst);
    } else {
        PAUSED_RUNTIMES.fetch_sub(1, Ordering::SeqCst);
    }
}

fn clock_now(shared: Option<&Shared>) -> std::time::Instant {
    shared.map_or_else(std::time::Instant::now, |shared| shared.driver.clock.now())
}

/// A monotonic instant, read from the current runtime's clock (paused or not).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(std::time::Instant);

impl Instant {
    /// The current time: the current runtime's clock if it is paused, else the system's.
    #[must_use]
    pub fn now() -> Self {
        if PAUSED_RUNTIMES.load(Ordering::Relaxed) == 0 {
            return Self(std::time::Instant::now());
        }
        Self(clock_now(current().as_deref()))
    }

    /// Wraps a `std` instant.
    #[must_use]
    pub fn from_std(instant: std::time::Instant) -> Self {
        Self(instant)
    }

    /// The `std` instant.
    #[must_use]
    pub fn into_std(self) -> std::time::Instant {
        self.0
    }

    /// Time since `earlier` (zero if `earlier` is later).
    #[must_use]
    pub fn duration_since(&self, earlier: Self) -> Duration {
        self.0.saturating_duration_since(earlier.0)
    }

    /// Time since `earlier`, or `None` if `earlier` is later.
    #[must_use]
    pub fn checked_duration_since(&self, earlier: Self) -> Option<Duration> {
        self.0.checked_duration_since(earlier.0)
    }

    /// Time since `earlier` (zero if `earlier` is later).
    #[must_use]
    pub fn saturating_duration_since(&self, earlier: Self) -> Duration {
        self.0.saturating_duration_since(earlier.0)
    }

    /// Time elapsed since this instant.
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        Self::now().saturating_duration_since(*self)
    }

    /// Time left until this instant (zero if it passed).
    #[must_use]
    pub fn remaining(self) -> Duration {
        self.saturating_duration_since(Self::now())
    }

    /// This instant plus `duration`, if representable.
    #[must_use]
    pub fn checked_add(&self, duration: Duration) -> Option<Self> {
        self.0.checked_add(duration).map(Self)
    }

    /// This instant minus `duration`, if representable.
    #[must_use]
    pub fn checked_sub(&self, duration: Duration) -> Option<Self> {
        self.0.checked_sub(duration).map(Self)
    }
}

impl From<std::time::Instant> for Instant {
    fn from(instant: std::time::Instant) -> Self {
        Self(instant)
    }
}

impl From<Instant> for std::time::Instant {
    fn from(instant: Instant) -> Self {
        instant.0
    }
}

impl fmt::Debug for Instant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Add<Duration> for Instant {
    type Output = Self;

    fn add(self, rhs: Duration) -> Self {
        Self(self.0 + rhs)
    }
}

impl AddAssign<Duration> for Instant {
    fn add_assign(&mut self, rhs: Duration) {
        self.0 += rhs;
    }
}

impl Sub<Duration> for Instant {
    type Output = Self;

    fn sub(self, rhs: Duration) -> Self {
        Self(self.0.checked_sub(rhs).unwrap())
    }
}

impl SubAssign<Duration> for Instant {
    fn sub_assign(&mut self, rhs: Duration) {
        self.0 -= rhs;
    }
}

impl Sub<Self> for Instant {
    type Output = Duration;

    fn sub(self, rhs: Self) -> Duration {
        self.saturating_duration_since(rhs)
    }
}

/// Completes at a deadline ([`sleep`], [`sleep_until`]).
#[must_use = "futures do nothing unless awaited"]
pub struct Sleep {
    deadline: Instant,
    entry: Arc<TimerEntry>,
    shared: Option<Arc<Shared>>,
    elapsed: bool,
}

impl fmt::Debug for Sleep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sleep")
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

impl Sleep {
    fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            entry: TimerEntry::new(deadline.0),
            shared: current(),
            elapsed: false,
        }
    }

    /// The deadline.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Whether the deadline has passed.
    #[must_use]
    pub fn is_elapsed(&self) -> bool {
        self.elapsed || self.entry.is_fired() || Instant::now() >= self.deadline
    }

    /// Moves the deadline (the sleep can complete again).
    pub fn reset(self: Pin<&mut Self>, deadline: Instant) {
        let this = self.get_mut();
        if let Some(shared) = &this.shared {
            shared.driver.remove_timer(&this.entry);
        }
        this.deadline = deadline;
        this.elapsed = false;
        this.entry.set_deadline(deadline.0);
    }

    fn shared(&mut self) -> &Arc<Shared> {
        if self.shared.is_none() {
            self.shared = current();
        }
        self.shared.as_ref().expect(
            "A timer was polled outside a runtime: there is no reactor running, must be called \
             from the context of a native runtime",
        )
    }
}

impl Future for Sleep {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        if this.elapsed || this.entry.is_fired() {
            this.elapsed = true;
            return Poll::Ready(());
        }
        let deadline = this.deadline.0;
        let shared = Arc::clone(this.shared());
        if shared.driver.clock.now() >= deadline || shared.driver.is_shut_down() {
            shared.driver.remove_timer(&this.entry);
            this.elapsed = true;
            return Poll::Ready(());
        }
        if !this.entry.is_registered() {
            shared.driver.add_timer(&this.entry);
        }
        if this.entry.set_waker(cx.waker()) {
            this.elapsed = true;
            return Poll::Ready(());
        }
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if self.entry.is_registered()
            && let Some(shared) = &self.shared
        {
            shared.driver.remove_timer(&self.entry);
        }
    }
}

/// Waits for `duration`.
pub fn sleep(duration: Duration) -> Sleep {
    let now = Instant::now();
    let deadline = now.checked_add(duration).unwrap_or_else(|| far_future(now));
    Sleep::new(deadline)
}

/// Waits until `deadline`.
pub fn sleep_until(deadline: Instant) -> Sleep {
    Sleep::new(deadline)
}

fn far_future(now: Instant) -> Instant {
    // About 30 years, as Tokio.
    now + Duration::from_hours(262_800)
}

/// Errors of [`timeout`].
pub mod error {
    use std::fmt;

    /// The deadline passed before the future completed.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Elapsed(pub(super) ());

    impl fmt::Display for Elapsed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("deadline has elapsed")
        }
    }

    impl std::error::Error for Elapsed {}

    impl From<Elapsed> for std::io::Error {
        fn from(_: Elapsed) -> Self {
            Self::from(std::io::ErrorKind::TimedOut)
        }
    }
}

pub use error::Elapsed;

/// A future limited by a deadline ([`timeout`], [`timeout_at`]).
#[must_use = "futures do nothing unless awaited"]
#[derive(Debug)]
pub struct Timeout<F> {
    future: F,
    sleep: Sleep,
}

impl<F> Timeout<F> {
    /// The wrapped future.
    pub fn get_ref(&self) -> &F {
        &self.future
    }

    /// The wrapped future.
    pub fn get_mut(&mut self) -> &mut F {
        &mut self.future
    }

    /// The wrapped future.
    pub fn into_inner(self) -> F {
        self.future
    }
}

impl<F: Future> Future for Timeout<F> {
    type Output = Result<F::Output, Elapsed>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: `future` is structurally pinned (never moved while pinned: `into_inner` takes
        // `self` by value, and `Timeout` has no `Drop`); `sleep` is `Unpin`.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: see above.
        if let Poll::Ready(output) = unsafe { Pin::new_unchecked(&mut this.future) }.poll(cx) {
            return Poll::Ready(Ok(output));
        }
        match Pin::new(&mut this.sleep).poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(Elapsed(()))),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Requires `future` to complete within `duration`.
pub fn timeout<F: IntoFuture>(duration: Duration, future: F) -> Timeout<F::IntoFuture> {
    Timeout {
        future: future.into_future(),
        sleep: sleep(duration),
    }
}

/// Requires `future` to complete before `deadline`.
pub fn timeout_at<F: IntoFuture>(deadline: Instant, future: F) -> Timeout<F::IntoFuture> {
    Timeout {
        future: future.into_future(),
        sleep: sleep_until(deadline),
    }
}

/// What an [`Interval`] does about ticks it missed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum MissedTickBehavior {
    /// Fire the missed ticks as fast as possible, then keep the schedule.
    #[default]
    Burst,
    /// Schedule the next tick one period after the late one.
    Delay,
    /// Skip the missed ticks, keeping the schedule's phase.
    Skip,
}

impl MissedTickBehavior {
    fn next_timeout(self, timeout: Instant, now: Instant, period: Duration) -> Instant {
        match self {
            Self::Burst => timeout + period,
            Self::Delay => now + period,
            Self::Skip => {
                let late = now.saturating_duration_since(timeout).as_nanos();
                let period_nanos = period.as_nanos().max(1);
                let rem = u64::try_from(late % period_nanos).unwrap_or(0);
                now + period - Duration::from_nanos(rem)
            }
        }
    }
}

/// Ticks at a fixed period ([`interval`], [`interval_at`]); the first tick completes at once.
#[derive(Debug)]
pub struct Interval {
    sleep: Pin<Box<Sleep>>,
    period: Duration,
    missed_tick_behavior: MissedTickBehavior,
}

/// Ticks every `period`, the first tick at once.
///
/// # Panics
///
/// * If `period` is zero
#[must_use]
pub fn interval(period: Duration) -> Interval {
    interval_at(Instant::now(), period)
}

/// Ticks every `period` from `start`.
///
/// # Panics
///
/// * If `period` is zero
#[must_use]
pub fn interval_at(start: Instant, period: Duration) -> Interval {
    assert!(period > Duration::ZERO, "`period` must be non-zero.");
    Interval {
        sleep: Box::pin(sleep_until(start)),
        period,
        missed_tick_behavior: MissedTickBehavior::default(),
    }
}

impl Interval {
    /// Waits for the next tick, returning its scheduled time.
    pub async fn tick(&mut self) -> Instant {
        std::future::poll_fn(|cx| self.poll_tick(cx)).await
    }

    /// Polls for the next tick.
    pub fn poll_tick(&mut self, cx: &mut Context<'_>) -> Poll<Instant> {
        if self.sleep.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        let timeout = self.sleep.deadline();
        let now = Instant::now();
        // A tick more than 5ms late counts as missed.
        let next = if now > timeout + Duration::from_millis(5) {
            self.missed_tick_behavior
                .next_timeout(timeout, now, self.period)
        } else {
            timeout + self.period
        };
        self.sleep.as_mut().reset(next);
        Poll::Ready(timeout)
    }

    /// Restarts the schedule: the next tick is one period from now.
    pub fn reset(&mut self) {
        let next = Instant::now() + self.period;
        self.sleep.as_mut().reset(next);
    }

    /// Restarts the schedule with the next tick at once.
    pub fn reset_immediately(&mut self) {
        self.sleep.as_mut().reset(Instant::now());
    }

    /// Restarts the schedule with the next tick at `deadline`.
    pub fn reset_at(&mut self, deadline: Instant) {
        self.sleep.as_mut().reset(deadline);
    }

    /// The period.
    #[must_use]
    pub fn period(&self) -> Duration {
        self.period
    }

    /// What happens to missed ticks.
    #[must_use]
    pub fn missed_tick_behavior(&self) -> MissedTickBehavior {
        self.missed_tick_behavior
    }

    /// Sets what happens to missed ticks.
    pub fn set_missed_tick_behavior(&mut self, behavior: MissedTickBehavior) {
        self.missed_tick_behavior = behavior;
    }
}

fn current_runtime() -> Arc<Shared> {
    current().expect("time control needs a runtime: there is no reactor running")
}

/// Moves the current runtime's paused clock forward by `duration`, firing what becomes due,
/// then yields.
///
/// # Panics
///
/// * Outside a runtime, or if its clock is not paused
pub async fn advance(duration: Duration) {
    current_runtime().driver.advance(duration);
    crate::shared::task::yield_now().await;
}

/// Pauses the current runtime's clock.
///
/// # Panics
///
/// * Outside a runtime
pub fn pause() {
    let shared = current_runtime();
    if !shared.driver.clock.is_paused() {
        shared.driver.clock.pause();
        note_paused(true);
    }
}

/// Lets the current runtime's paused clock run again.
///
/// # Panics
///
/// * Outside a runtime
pub fn resume() {
    let shared = current_runtime();
    if shared.driver.clock.is_paused() {
        shared.driver.clock.resume();
        note_paused(false);
    }
}
