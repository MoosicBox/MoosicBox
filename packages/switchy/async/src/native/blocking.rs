//! The pool of threads that run blocking work (`spawn_blocking`).
//!
//! Threads start on demand, up to a limit, and exit after ten idle seconds. Work beyond the
//! limit waits in a FIFO queue.

use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

type Job = Box<dyn FnOnce() + Send + 'static>;

const KEEP_ALIVE: Duration = Duration::from_secs(10);

#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    idle: usize,
    threads: usize,
    running: usize,
    shutdown: bool,
    handles: Vec<thread::JoinHandle<()>>,
}

struct Inner {
    state: Mutex<State>,
    condvar: Condvar,
    /// Signalled when the last thread exits.
    exited: Condvar,
    name: String,
    max: usize,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct BlockingPool {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for BlockingPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockingPool").finish_non_exhaustive()
    }
}

impl BlockingPool {
    pub(crate) fn new(name: String, max: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State::default()),
                condvar: Condvar::new(),
                exited: Condvar::new(),
                name,
                max: max.max(1),
            }),
        }
    }

    /// Runs `job` on a pool thread. Returns `false` (dropping it) after shutdown.
    pub(crate) fn spawn(&self, job: Job) -> bool {
        let mut state = self.inner.state();
        if state.shutdown {
            return false;
        }
        state.queue.push_back(job);
        if state.idle > 0 {
            state.idle -= 1;
            drop(state);
            self.inner.condvar.notify_one();
            return true;
        }
        if state.threads < self.inner.max {
            state.threads += 1;
            let inner = Arc::clone(&self.inner);
            let spawned = thread::Builder::new()
                .name(self.inner.name.clone())
                .spawn(move || run(&inner));
            match spawned {
                Ok(handle) => state.handles.push(handle),
                Err(e) => {
                    state.threads -= 1;
                    log::error!("cannot start a blocking thread: {e}");
                }
            }
        }
        true
    }

    /// Whether no blocking work is queued or running.
    pub(crate) fn is_idle(&self) -> bool {
        let state = self.inner.state();
        state.queue.is_empty() && state.running == 0
    }

    /// Stops accepting work and lets threads exit once the queue is empty. With `None`, waits
    /// for every thread; with a timeout, waits at most that long.
    pub(crate) fn shutdown(&self, timeout: Option<Duration>) {
        let mut state = self.inner.state();
        state.shutdown = true;
        self.inner.condvar.notify_all();
        let current = thread::current().id();
        let deadline = timeout.map(|t| std::time::Instant::now() + t);
        while state.threads > 0 {
            // A pool thread shutting its own runtime down cannot wait for itself.
            if state.handles.iter().any(|h| h.thread().id() == current) {
                break;
            }
            match deadline {
                None => {
                    state = self
                        .inner
                        .exited
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                Some(deadline) => {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    state = self
                        .inner
                        .exited
                        .wait_timeout(state, deadline - now)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            }
        }
        state.handles.clear();
    }
}

fn run(inner: &Inner) {
    let mut state = inner.state();
    loop {
        if let Some(job) = state.queue.pop_front() {
            state.running += 1;
            drop(state);
            job();
            state = inner.state();
            state.running -= 1;
            continue;
        }
        if state.shutdown {
            break;
        }
        state.idle += 1;
        let (next, timeout) = inner
            .condvar
            .wait_timeout(state, KEEP_ALIVE)
            .unwrap_or_else(PoisonError::into_inner);
        state = next;
        if timeout.timed_out() && state.queue.is_empty() {
            // Nobody counted us out of `idle`: do it ourselves.
            state.idle = state.idle.saturating_sub(1);
            break;
        }
        // `spawn` counted us out of `idle` when it notified; a shutdown or a spurious wakeup did
        // not.
        if state.queue.is_empty() {
            state.idle = state.idle.saturating_sub(1);
        }
    }
    state.threads -= 1;
    if state.threads == 0 {
        inner.exited.notify_all();
    }
    let current = thread::current().id();
    state.handles.retain(|h| h.thread().id() != current);
}
