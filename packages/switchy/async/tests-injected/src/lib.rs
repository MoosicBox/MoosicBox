//! A small executor for testing `switchy_async`'s injected backend, with no runtime of any
//! backend behind it: a few worker threads polling a shared run queue, a thread per blocking job,
//! and a timer thread over the system clock.
//!
//! [`install`] installs one for the test process ([`switchy_async::injected::install`]); every
//! test calls it first. [`selected`] tells whether the build runs `switchy_async` on the injected
//! backend at all (a whole-workspace build selects the simulator instead), so tests can skip.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    cell::Cell,
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    time::Instant,
};

use switchy_async::injected::{BlockingJob, Executor, Task, Timer};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How many worker threads poll tasks.
const WORKERS: usize = 4;

/// What the executor has done, for tests to check their work ran on it.
#[derive(Debug, Default)]
pub struct Counters {
    /// Tasks spawned (including refused ones).
    pub spawned: AtomicU64,
    /// Task polls.
    pub polls: AtomicU64,
    /// Blocking jobs run.
    pub blocking: AtomicU64,
    /// Clock reads.
    pub clock_reads: AtomicU64,
    /// Timers made.
    pub timers: AtomicU64,
}

/// One spawned task and whether it is in the run queue.
struct Job {
    task: Mutex<Option<Task>>,
    queued: AtomicBool,
    executor: &'static TestExecutor,
}

impl Wake for Job {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if !self.queued.swap(true, Ordering::AcqRel) {
            self.executor.push(Arc::clone(self));
        }
    }
}

/// Pending timers by deadline, with the waker each was last polled with.
#[derive(Default)]
struct Timers {
    entries: BTreeMap<(Instant, u64), Waker>,
}

/// The test executor: see the crate docs.
pub struct TestExecutor {
    queue: Mutex<VecDeque<Arc<Job>>>,
    work: Condvar,
    timers: Mutex<Timers>,
    timer_changed: Condvar,
    next_timer: AtomicU64,
    /// What it has done.
    pub counters: Counters,
}

impl TestExecutor {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            work: Condvar::new(),
            timers: Mutex::new(Timers::default()),
            timer_changed: Condvar::new(),
            next_timer: AtomicU64::new(0),
            counters: Counters::default(),
        }
    }

    /// Makes [`Executor::spawn`] and [`Executor::spawn_blocking`] called from this thread drop
    /// what they are given (as a host that stopped admitting work), or admit it again. Per
    /// thread, so tests running alongside are unaffected.
    pub fn set_refusing(&self, refuse: bool) {
        REFUSE.with(|cell| cell.set(refuse));
    }

    fn push(&self, job: Arc<Job>) {
        lock(&self.queue).push_back(job);
        self.work.notify_one();
    }

    fn start(&'static self) {
        for index in 0..WORKERS {
            std::thread::Builder::new()
                .name(format!("injected-test-worker-{index}"))
                .spawn(move || self.work_loop())
                .expect("worker thread");
        }
        std::thread::Builder::new()
            .name("injected-test-timers".to_owned())
            .spawn(move || self.timer_loop())
            .expect("timer thread");
    }

    fn work_loop(&self) {
        loop {
            let job = {
                let mut queue = lock(&self.queue);
                loop {
                    if let Some(job) = queue.pop_front() {
                        break job;
                    }
                    queue = self
                        .work
                        .wait(queue)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            // Cleared before the poll: a wake during it queues the job again.
            job.queued.store(false, Ordering::Release);
            let waker = Waker::from(Arc::clone(&job));
            let mut cx = Context::from_waker(&waker);
            let mut slot = lock(&job.task);
            if let Some(task) = slot.as_mut() {
                self.counters.polls.fetch_add(1, Ordering::Relaxed);
                POLLING.with(|polling| polling.set(Some(task.id())));
                let ready = task.poll(&mut cx).is_ready();
                POLLING.with(|polling| polling.set(None));
                if ready {
                    *slot = None;
                }
            }
        }
    }

    fn timer_loop(&self) {
        let mut timers = lock(&self.timers);
        loop {
            let now = Instant::now();
            while let Some(entry) = timers.entries.first_entry() {
                if entry.key().0 > now {
                    break;
                }
                entry.remove().wake();
            }
            timers = match timers.entries.keys().next() {
                Some(&(deadline, _)) => {
                    self.timer_changed
                        .wait_timeout(timers, deadline.saturating_duration_since(now))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .timer_changed
                    .wait(timers)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }
}

impl Executor for TestExecutor {
    fn spawn(&self, task: Task) {
        self.counters.spawned.fetch_add(1, Ordering::Relaxed);
        if REFUSE.with(Cell::get) {
            drop(task);
            return;
        }
        let executor = executor();
        let job = Arc::new(Job {
            task: Mutex::new(Some(task)),
            queued: AtomicBool::new(true),
            executor,
        });
        executor.push(job);
    }

    fn spawn_blocking(&self, job: BlockingJob) {
        if REFUSE.with(Cell::get) {
            drop(job);
            return;
        }
        self.counters.blocking.fetch_add(1, Ordering::Relaxed);
        std::thread::Builder::new()
            .name("injected-test-blocking".to_owned())
            .spawn(move || job.run())
            .expect("blocking thread");
    }

    fn now(&self) -> Instant {
        self.counters.clock_reads.fetch_add(1, Ordering::Relaxed);
        Instant::now()
    }

    fn timer(&self, deadline: Instant) -> Box<dyn Timer> {
        self.counters.timers.fetch_add(1, Ordering::Relaxed);
        Box::new(TestTimer {
            executor: executor(),
            id: self.next_timer.fetch_add(1, Ordering::Relaxed),
            deadline,
            registered: false,
        })
    }
}

/// A timer of the [`TestExecutor`]'s timer thread.
struct TestTimer {
    executor: &'static TestExecutor,
    id: u64,
    deadline: Instant,
    registered: bool,
}

impl TestTimer {
    fn unregister(&mut self) {
        if self.registered {
            lock(&self.executor.timers)
                .entries
                .remove(&(self.deadline, self.id));
            self.registered = false;
        }
    }
}

impl Timer for TestTimer {
    fn poll_elapsed(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        if Instant::now() >= self.deadline {
            self.unregister();
            return Poll::Ready(());
        }
        lock(&self.executor.timers)
            .entries
            .insert((self.deadline, self.id), cx.waker().clone());
        self.registered = true;
        self.executor.timer_changed.notify_one();
        Poll::Pending
    }

    fn reset(&mut self, deadline: Instant) {
        // The waker moves with it; the next poll registers it at the new deadline.
        let waker = if self.registered {
            lock(&self.executor.timers)
                .entries
                .remove(&(self.deadline, self.id))
        } else {
            None
        };
        self.registered = false;
        self.deadline = deadline;
        if let Some(waker) = waker {
            // Polled again, it registers at (or completes by) the new deadline.
            waker.wake();
        }
    }
}

impl Drop for TestTimer {
    fn drop(&mut self) {
        self.unregister();
    }
}

thread_local! {
    /// Whether spawns from this thread are refused ([`TestExecutor::set_refusing`]).
    static REFUSE: Cell<bool> = const { Cell::new(false) };
    /// The id of the task this thread is polling, if any ([`polling`]).
    static POLLING: Cell<Option<u64>> = const { Cell::new(None) };
}

/// The id ([`Task::id`]) of the task the calling thread's executor worker is polling: inside a
/// spawned task, that task's; elsewhere `None`.
///
/// It reads what the executor was handed, so it works whichever backend the build selects (the
/// backends' own `try_id` differ: the simulator has none).
#[must_use]
pub fn polling() -> Option<u64> {
    POLLING.with(Cell::get)
}

static EXECUTOR: OnceLock<&'static TestExecutor> = OnceLock::new();

/// The process's test executor, started (but not installed) on first use.
#[must_use]
pub fn executor() -> &'static TestExecutor {
    EXECUTOR.get_or_init(|| {
        let executor: &'static TestExecutor = Box::leak(Box::new(TestExecutor::new()));
        executor.start();
        executor
    })
}

/// Installs the process's test executor into `switchy_async` (once; later calls do nothing).
///
/// # Panics
///
/// * If another executor was installed first
#[must_use]
pub fn install() -> &'static TestExecutor {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    let executor = executor();
    INSTALLED.get_or_init(|| {
        switchy_async::injected::install(executor).expect("nothing else installs an executor");
    });
    executor
}

/// The environment variable that lets these tests skip, passing without running, where the
/// injected backend is not selected.
pub const ALLOW_SKIP: &str = "SWITCHY_INJECTED_TESTS_ALLOW_SKIP";

/// Whether `switchy_async` runs on the injected backend in this build.
///
/// When not (this package was built together with one enabling `simulator` or `tokio`, which take precedence), the test
/// fails, so a build that cannot run these tests never reports them passed; with [`ALLOW_SKIP`]
/// set it says so on stderr and returns `false` (the test then skips).
///
/// # Panics
///
/// * If the backend is not selected and [`ALLOW_SKIP`] is not set
#[must_use]
pub fn selected() -> bool {
    let selected = switchy_async::injected::is_selected();
    if !selected {
        let message = "switchy_async's injected backend is not selected in this build \
                       (`simulator` or `tokio` is enabled too, by a package built with this \
                       one); run `cargo test -p switchy_async_injected_tests` alone";
        assert!(
            std::env::var_os(ALLOW_SKIP).is_some(),
            "{message} (or set {ALLOW_SKIP} to skip)"
        );
        eprintln!("skipped: {message}");
    }
    selected
}
