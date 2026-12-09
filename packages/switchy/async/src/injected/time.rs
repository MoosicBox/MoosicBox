//! Time on the installed executor: instants read from its clock ([`super::Executor::now`]),
//! and sleeps, timeouts and intervals over its timers ([`super::Executor::timer`]).
//!
//! A [`Sleep`] makes its timer when first polled, so creating one only reads the clock.

// Not `const` where Tokio's are not: code written for either backend must compile on both
// (and would be told to make its own functions `const` on this one only).
#![allow(clippy::missing_const_for_fn)]

use std::{
    fmt,
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

pub use std::time::Duration;

use super::{Timer, executor};

/// The current time on the installed executor's clock.
///
/// # Panics
///
/// * If no executor is installed
fn now_std() -> std::time::Instant {
    executor().now()
}

/// [`Instant`]: the native and injected backends share it.
#[path = "../shared/time_instant.rs"]
// Also the native backend's when `native` is built: one source over each backend's clock.
#[allow(clippy::duplicate_mod)]
mod instant;

pub use instant::Instant;

/// Completes at a deadline ([`sleep`], [`sleep_until`]).
#[must_use = "futures do nothing unless awaited"]
pub struct Sleep {
    deadline: Instant,
    timer: Option<Box<dyn Timer>>,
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
            timer: None,
            elapsed: false,
        }
    }

    /// The deadline.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Whether the deadline has passed.
    ///
    /// # Panics
    ///
    /// * If no executor is installed
    #[must_use]
    pub fn is_elapsed(&self) -> bool {
        self.elapsed || Instant::now() >= self.deadline
    }

    /// Moves the deadline (the sleep can complete again).
    pub fn reset(self: Pin<&mut Self>, deadline: Instant) {
        let this = self.get_mut();
        this.deadline = deadline;
        this.elapsed = false;
        if let Some(timer) = &mut this.timer {
            timer.reset(deadline.0);
        }
    }
}

impl Future for Sleep {
    type Output = ();

    /// # Panics
    ///
    /// * If no executor is installed
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        if this.elapsed {
            return Poll::Ready(());
        }
        let deadline = this.deadline.0;
        let timer = this.timer.get_or_insert_with(|| executor().timer(deadline));
        if timer.poll_elapsed(cx).is_ready() {
            this.elapsed = true;
            return Poll::Ready(());
        }
        Poll::Pending
    }
}

/// Sleeps, timeouts and intervals: the native and injected backends share them.
#[path = "../shared/time_timers.rs"]
// Also the native backend's when `native` is built: one source over each backend's `Sleep`.
#[allow(clippy::duplicate_mod)]
mod timers;

pub use timers::{
    Elapsed, Interval, MissedTickBehavior, Timeout, error, interval, interval_at, sleep,
    sleep_until, timeout, timeout_at,
};
