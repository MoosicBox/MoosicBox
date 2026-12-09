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
    future::Future,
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

/// The current time: the current runtime's clock if it is paused, else the system's.
fn now_std() -> std::time::Instant {
    if PAUSED_RUNTIMES.load(Ordering::Relaxed) == 0 {
        return std::time::Instant::now();
    }
    clock_now(current().as_deref())
}

/// [`Instant`]: the native and injected backends share it.
#[path = "../shared/time_instant.rs"]
mod instant;

pub use instant::Instant;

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

/// Sleeps, timeouts and intervals: the native and injected backends share them.
#[path = "../shared/time_timers.rs"]
mod timers;

#[cfg(feature = "time")]
pub use timers::{
    Elapsed, Interval, MissedTickBehavior, Timeout, error, interval, interval_at, sleep,
    sleep_until, timeout, timeout_at,
};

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
