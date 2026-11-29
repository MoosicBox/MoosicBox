//! Timers, ordered by deadline and then by registration.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::Waker,
    time::Instant,
};

static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// One registered deadline and the task waiting for it.
#[derive(Debug)]
pub(crate) struct TimerEntry {
    deadline: Mutex<(Instant, u64)>,
    fired: AtomicBool,
    registered: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl TimerEntry {
    pub(crate) fn new(deadline: Instant) -> Arc<Self> {
        Arc::new(Self {
            deadline: Mutex::new((deadline, 0)),
            fired: AtomicBool::new(false),
            registered: AtomicBool::new(false),
            waker: Mutex::new(None),
        })
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline.lock().unwrap_or_else(PoisonError::into_inner).0
    }

    /// Sets a new deadline; only while not registered.
    pub(crate) fn set_deadline(&self, deadline: Instant) {
        self.deadline.lock().unwrap_or_else(PoisonError::into_inner).0 = deadline;
        self.fired.store(false, Ordering::SeqCst);
    }

    pub(crate) fn is_fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }

    pub(crate) fn is_registered(&self) -> bool {
        self.registered.load(Ordering::SeqCst)
    }

    /// Sets the waker to wake when the timer fires; returns whether it fired already.
    pub(crate) fn set_waker(&self, waker: &Waker) -> bool {
        let mut slot = self.waker.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *slot {
            Some(current) if current.will_wake(waker) => {}
            other => *other = Some(waker.clone()),
        }
        drop(slot);
        self.is_fired()
    }

    pub(crate) fn fire(&self) {
        self.registered.store(false, Ordering::SeqCst);
        self.fired.store(true, Ordering::SeqCst);
        let waker = self
            .waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Timers {
    entries: BTreeMap<(Instant, u64), Arc<TimerEntry>>,
}

impl Timers {
    /// Inserts `entry` after every entry with the same deadline; returns its deadline.
    pub(crate) fn insert(&mut self, entry: &Arc<TimerEntry>) -> Instant {
        let mut key = entry.deadline.lock().unwrap_or_else(PoisonError::into_inner);
        if entry.registered.swap(true, Ordering::SeqCst) {
            self.entries.remove(&*key);
        }
        key.1 = NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        self.entries.insert(*key, Arc::clone(entry));
        key.0
    }

    pub(crate) fn remove(&mut self, entry: &TimerEntry) {
        if entry.registered.swap(false, Ordering::SeqCst) {
            let key = *entry.deadline.lock().unwrap_or_else(PoisonError::into_inner);
            self.entries.remove(&key);
        }
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.entries.keys().next().map(|(deadline, _)| *deadline)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Removes and returns the entries due at `now`, in order.
    pub(crate) fn take_due(&mut self, now: Instant) -> Vec<Arc<TimerEntry>> {
        let mut due = Vec::new();
        while let Some(entry) = self.entries.first_entry() {
            if entry.key().0 > now {
                break;
            }
            due.push(entry.remove());
        }
        due
    }

    pub(crate) fn take_all(&mut self) -> Vec<Arc<TimerEntry>> {
        std::mem::take(&mut self.entries).into_values().collect()
    }
}
