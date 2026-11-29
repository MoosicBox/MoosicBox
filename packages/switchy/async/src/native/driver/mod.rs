//! The native driver: the OS readiness queue, the timers and the clock of one runtime.
//!
//! One thread at a time "turns" the driver (the scheduler decides which): it waits in the OS
//! poller until an I/O event, the next timer deadline or an unpark, then wakes the tasks
//! waiting on what became ready, I/O first, then timers in deadline order (ties in the order
//! they were registered).

mod clock;
mod io;
mod timer;

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub use clock::Clock;
#[cfg(all(unix, any(feature = "net", feature = "process")))]
pub use io::Direction;
pub use io::ScheduledIo;
pub use timer::TimerEntry;

#[cfg(unix)]
use super::sys::Interest;
use super::sys::{self, Event};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether, and until when, a thread is blocked in the poller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parked {
    No,
    /// Until woken.
    Indefinitely,
    /// Until this deadline (or woken).
    Until(Instant),
}

// Only Unix registers readiness sources, and only with sockets or processes.
#[cfg_attr(
    not(all(unix, any(feature = "net", feature = "process"))),
    allow(dead_code)
)]
#[derive(Debug)]
pub struct Driver {
    poller: sys::Poller,
    sources: Mutex<BTreeMap<u64, Arc<ScheduledIo>>>,
    next_token: AtomicU64,
    timers: Mutex<timer::Timers>,
    parked: Mutex<Parked>,
    pub clock: Clock,
    shut_down: AtomicBool,
    /// Event scratch space for the thread turning the driver.
    events: Mutex<Vec<Event>>,
}

#[cfg_attr(
    not(all(unix, any(feature = "net", feature = "process"))),
    allow(dead_code)
)]
impl Driver {
    pub fn new(paused: bool) -> std::io::Result<Self> {
        Ok(Self {
            poller: sys::Poller::new()?,
            sources: Mutex::new(BTreeMap::new()),
            next_token: AtomicU64::new(0),
            timers: Mutex::new(timer::Timers::default()),
            parked: Mutex::new(Parked::No),
            clock: Clock::new(paused),
            shut_down: AtomicBool::new(false),
            events: Mutex::new(Vec::with_capacity(256)),
        })
    }

    /// Registers `fd` for `interest`, returning its readiness state.
    #[cfg(unix)]
    pub fn register(
        &self,
        fd: std::os::fd::RawFd,
        interest: Interest,
    ) -> std::io::Result<Arc<ScheduledIo>> {
        let io = self.new_source();
        if let Err(e) = self.poller.register(fd, io.token, interest) {
            lock(&self.sources).remove(&io.token);
            return Err(e);
        }
        Ok(io)
    }

    /// A new readiness state, known to the driver, not yet tied to a source.
    pub fn new_source(&self) -> Arc<ScheduledIo> {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let io = Arc::new(ScheduledIo::new(token));
        if self.shut_down.load(Ordering::SeqCst) {
            io.shutdown();
        }
        lock(&self.sources).insert(token, Arc::clone(&io));
        io
    }

    /// Stops reporting events for `fd`.
    #[cfg(unix)]
    pub fn deregister(&self, fd: std::os::fd::RawFd, interest: Interest, io: &ScheduledIo) {
        let _ = self.poller.deregister(fd, interest);
        self.forget(io);
    }

    /// Forgets `io` (its source is gone).
    pub fn forget(&self, io: &ScheduledIo) {
        lock(&self.sources).remove(&io.token);
    }

    /// Reports `pid`'s exit as `io` becoming readable.
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    #[cfg(feature = "process")]
    pub fn register_process(&self, pid: u32) -> std::io::Result<Arc<ScheduledIo>> {
        let io = self.new_source();
        if let Err(e) = self.poller.register_process(pid, io.token) {
            lock(&self.sources).remove(&io.token);
            return Err(e);
        }
        Ok(io)
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    #[cfg(feature = "process")]
    pub fn deregister_process(&self, pid: u32, io: &ScheduledIo) {
        self.poller.deregister_process(pid);
        self.forget(io);
    }

    #[cfg(windows)]
    pub const fn poller(&self) -> &sys::Poller {
        &self.poller
    }

    /// Adds a timer firing at `deadline` (on this driver's clock).
    pub fn add_timer(&self, entry: &Arc<TimerEntry>) {
        let mut timers = lock(&self.timers);
        if self.shut_down.load(Ordering::SeqCst) {
            drop(timers);
            entry.fire();
            return;
        }
        let deadline = timers.insert(entry);
        // Wake a poller that would sleep past this deadline.
        let wake = match *lock(&self.parked) {
            Parked::No => false,
            Parked::Indefinitely => true,
            Parked::Until(until) => deadline < until,
        };
        drop(timers);
        if wake {
            self.unpark();
        }
    }

    /// Removes a timer that has not fired.
    pub fn remove_timer(&self, entry: &TimerEntry) {
        lock(&self.timers).remove(entry);
    }

    /// Wakes the thread turning the driver.
    pub fn unpark(&self) {
        let _ = self.poller.wake();
    }

    /// Waits for I/O, the next timer or an unpark, at most `max_wait` (`None`: no limit), and
    /// wakes what became ready. With a paused clock and `can_advance`, an idle wait instead
    /// moves the clock to the next timer deadline (as Tokio's paused clock does).
    pub fn turn(&self, max_wait: Option<Duration>, can_advance: bool) {
        let mut events = lock(&self.events);
        events.clear();
        let wait = {
            let timers = lock(&self.timers);
            let now = self.clock.now();
            let until_timer = timers
                .next_deadline()
                .map(|d| d.saturating_duration_since(now));
            let mut wait = match (max_wait, until_timer) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, None) => a,
                (None, b) => b,
            };
            if self.clock.is_paused() && wait != Some(Duration::ZERO) {
                if let (true, Some(advance)) = (can_advance, until_timer) {
                    // Only once nothing is ready: check I/O without blocking first.
                    let _ = self.poller.poll(&mut events, Some(Duration::ZERO));
                    let only_wakes = events.iter().all(|e| e.token == sys::WAKE_TOKEN);
                    if only_wakes {
                        self.clock.advance(advance);
                    }
                    wait = Some(Duration::ZERO);
                } else if until_timer.is_some() {
                    // A paused clock does not move by itself: wait for an unpark.
                    wait = max_wait;
                }
            }
            if wait != Some(Duration::ZERO) {
                *lock(&self.parked) = wait.map_or(Parked::Indefinitely, |w| Parked::Until(now + w));
            }
            wait
        };
        if wait != Some(Duration::ZERO) || events.is_empty() {
            let _ = self.poller.poll(&mut events, wait);
        }
        *lock(&self.parked) = Parked::No;
        self.dispatch(&events);
        events.clear();
        drop(events);
        self.fire_timers();
    }

    fn dispatch(&self, events: &[Event]) {
        let sources = lock(&self.sources);
        let ready: Vec<(Arc<ScheduledIo>, Event)> = events
            .iter()
            .filter(|e| e.token != sys::WAKE_TOKEN)
            .filter_map(|e| sources.get(&e.token).map(|io| (Arc::clone(io), *e)))
            .collect();
        drop(sources);
        for (io, event) in ready {
            io.set_ready(&event);
        }
    }

    /// Fires every timer whose deadline passed, in deadline order (ties in registration order).
    pub fn fire_timers(&self) {
        let now = self.clock.now();
        let due = lock(&self.timers).take_due(now);
        for entry in due {
            entry.fire();
        }
    }

    /// Moves a paused clock forward by `duration` and fires what is due.
    pub fn advance(&self, duration: Duration) {
        self.clock.advance(duration);
        self.fire_timers();
    }

    /// Shuts the driver down: pending I/O fails and pending timers fire.
    pub fn shutdown(&self) {
        self.shut_down.store(true, Ordering::SeqCst);
        let sources: Vec<_> = lock(&self.sources).values().cloned().collect();
        for io in sources {
            io.shutdown();
        }
        let timers = lock(&self.timers).take_all();
        for entry in timers {
            entry.fire();
        }
    }

    pub fn is_shut_down(&self) -> bool {
        self.shut_down.load(Ordering::SeqCst)
    }
}
