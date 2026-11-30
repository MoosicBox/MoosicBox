//! A runtime's clock: the system's monotonic clock, or a paused one that only moves when told
//! to (or, with nothing else to do, to the next timer; see `Driver::turn`).

use std::{
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct Clock {
    paused: AtomicBool,
    /// While paused: the time it shows.
    frozen: Mutex<Instant>,
}

impl Clock {
    pub fn new(paused: bool) -> Self {
        Self {
            paused: AtomicBool::new(paused),
            frozen: Mutex::new(Instant::now()),
        }
    }

    pub fn now(&self) -> Instant {
        if self.paused.load(Ordering::Acquire) {
            *self.frozen.lock().unwrap_or_else(PoisonError::into_inner)
        } else {
            Instant::now()
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Pauses the clock at the current time.
    #[cfg_attr(not(feature = "time"), allow(dead_code))]
    pub fn pause(&self) {
        let mut frozen = self.frozen.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.paused.load(Ordering::Acquire) {
            *frozen = Instant::now();
            self.paused.store(true, Ordering::Release);
        }
    }

    /// Lets the clock run again (from the real time).
    pub fn resume(&self) {
        self.paused.store(false, Ordering::Release);
    }

    /// Moves a paused clock forward.
    ///
    /// # Panics
    ///
    /// * If the clock is not paused
    pub fn advance(&self, duration: Duration) {
        assert!(self.is_paused(), "time is not paused");
        let mut frozen = self.frozen.lock().unwrap_or_else(PoisonError::into_inner);
        *frozen += duration;
    }
}
