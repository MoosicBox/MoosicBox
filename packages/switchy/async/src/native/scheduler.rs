//! The native executor: tasks, their run queue, worker threads and parking.
//!
//! One FIFO run queue serves every thread running tasks: the workers of a multi-thread runtime,
//! or the thread in `block_on` of a current-thread runtime (its "core"). A thread with nothing
//! to run parks: the first one turns the driver (blocking in the OS poller until I/O, a timer or
//! an unpark), any other sleeps on its own parker until a task is queued. Queuing a task wakes
//! a sleeping worker if there is one, else unparks the driver: a wakeup is never lost, and an
//! idle runtime blocks instead of spinning.
//!
//! Two things keep tasks from hopping between threads (each hop is a wakeup and a context
//! switch): a task woken by a worker (by the task it is running, or by I/O it polled) goes to
//! that worker's "next" slot and runs there next (as Tokio's LIFO slot: at most a few in a row,
//! so a pair of tasks waking each other cannot starve the queue), and at most one sleeping
//! worker is woken at a time: while a woken worker is still looking for work, queuing more
//! wakes no one else (it wakes the next when it finds work and more is queued).
//!
//! A task is polled by one thread at a time. A wake while it is being polled marks it notified,
//! and it is queued again when that poll returns; a wake while queued does nothing.

use std::{
    any::Any,
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    fmt,
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    pin::Pin,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    thread,
    time::Duration,
};

use crate::RuntimeFlavor;

use super::{blocking::BlockingPool, driver::Driver};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How many tasks a thread runs between non-blocking turns of the driver, so I/O and timers keep
/// being serviced while there is always work.
const DRIVER_INTERVAL: u32 = 61;

/// Tasks a worker runs from its next slot in a row before taking one from the queue.
const MAX_NEXT_IN_A_ROW: u32 = 3;

/// Blocks a thread until unparked (a token, so an unpark before the park is not lost).
#[derive(Debug, Default)]
pub struct Parker {
    notified: Mutex<bool>,
    condvar: Condvar,
}

impl Parker {
    pub fn park(&self) {
        let mut notified = lock(&self.notified);
        while !*notified {
            notified = self
                .condvar
                .wait(notified)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *notified = false;
    }

    pub fn unpark(&self) {
        *lock(&self.notified) = true;
        self.condvar.notify_one();
    }
}

// ---------------------------------------------------------------------------------------------
// Join state and errors
// ---------------------------------------------------------------------------------------------

/// Why a task did not produce its output.
pub struct JoinError {
    repr: Repr,
    id: u64,
}

enum Repr {
    Cancelled,
    Panic(Mutex<Box<dyn Any + Send + 'static>>),
}

impl JoinError {
    #[must_use]
    pub const fn cancelled(id: u64) -> Self {
        Self {
            repr: Repr::Cancelled,
            id,
        }
    }

    #[must_use]
    pub fn panic(id: u64, payload: Box<dyn Any + Send + 'static>) -> Self {
        Self {
            repr: Repr::Panic(Mutex::new(payload)),
            id,
        }
    }

    /// Whether the task was cancelled (aborted, or dropped at shutdown).
    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self.repr, Repr::Cancelled)
    }

    /// Whether the task panicked.
    #[must_use]
    pub const fn is_panic(&self) -> bool {
        matches!(self.repr, Repr::Panic(_))
    }

    /// The panic payload.
    ///
    /// # Panics
    ///
    /// * If the task did not panic
    #[must_use]
    pub fn into_panic(self) -> Box<dyn Any + Send + 'static> {
        self.try_into_panic()
            .expect("`JoinError` reason is not a panic.")
    }

    /// The panic payload, or the error back if the task did not panic.
    ///
    /// # Errors
    ///
    /// * The error itself if it is not a panic
    pub fn try_into_panic(self) -> Result<Box<dyn Any + Send + 'static>, Self> {
        match self.repr {
            Repr::Panic(payload) => {
                Ok(payload.into_inner().unwrap_or_else(PoisonError::into_inner))
            }
            Repr::Cancelled => Err(self),
        }
    }

    /// The id of the task.
    #[must_use]
    pub const fn id(&self) -> super::task::Id {
        super::task::Id(self.id)
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> Option<&str> {
    payload
        .downcast_ref::<&'static str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repr {
            Repr::Cancelled => write!(f, "task {} was cancelled", self.id),
            Repr::Panic(payload) => {
                let payload = lock(payload);
                match panic_message(&**payload) {
                    Some(message) => {
                        write!(f, "task {} panicked with message {message:?}", self.id)
                    }
                    None => write!(f, "task {} panicked", self.id),
                }
            }
        }
    }
}

impl fmt::Debug for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repr {
            Repr::Cancelled => write!(f, "JoinError::Cancelled({})", self.id),
            Repr::Panic(payload) => {
                let payload = lock(payload);
                match panic_message(&**payload) {
                    Some(message) => write!(f, "JoinError::Panic({}, {message:?}, ...)", self.id),
                    None => write!(f, "JoinError::Panic({}, ...)", self.id),
                }
            }
        }
    }
}

impl std::error::Error for JoinError {}

impl From<JoinError> for std::io::Error {
    fn from(error: JoinError) -> Self {
        Self::other(error.to_string())
    }
}

/// Where a task's output goes, and who waits for it.
pub struct JoinState<T> {
    output: Mutex<Option<Result<T, JoinError>>>,
    waker: Mutex<Option<Waker>>,
    pub finished: Arc<AtomicBool>,
}

impl<T> JoinState<T> {
    pub fn new_blocking() -> Self {
        Self::new()
    }

    /// Completes the join (a blocking closure's result).
    pub fn finish(&self, result: Result<T, JoinError>) {
        if !self.is_finished() {
            self.complete(result);
        }
    }

    fn new() -> Self {
        Self {
            output: Mutex::new(None),
            waker: Mutex::new(None),
            finished: Arc::new(AtomicBool::new(false)),
        }
    }

    fn complete(&self, result: Result<T, JoinError>) {
        *lock(&self.output) = Some(result);
        self.finished.store(true, Ordering::Release);
        let waker = lock(&self.waker).take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    pub fn poll_output(&self, cx: &mut Context<'_>) -> Poll<Result<T, JoinError>> {
        if self.is_finished() {
            if let Some(output) = lock(&self.output).take() {
                return Poll::Ready(output);
            }
            // Taken by an earlier poll: a JoinHandle polled after completion.
            return Poll::Pending;
        }
        *lock(&self.waker) = Some(cx.waker().clone());
        if self.is_finished()
            && let Some(output) = lock(&self.output).take()
        {
            return Poll::Ready(output);
        }
        Poll::Pending
    }
}

// ---------------------------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------------------------

/// A spawned future, erased, with the means to finish it with an error.
trait Erased: Send {
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()>;
    /// Drops the future (if not done) and completes the join with `error`.
    fn fail(self: Pin<&mut Self>, error: JoinError);
}

struct TaskCell<F: Future> {
    future: Option<F>,
    join: Arc<JoinState<F::Output>>,
}

impl<F: Future + Send> Erased for TaskCell<F>
where
    F::Output: Send,
{
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        // SAFETY: `future` is structurally pinned (only dropped in place); `join` is not pinned.
        let this = unsafe { self.get_unchecked_mut() };
        let Some(future) = this.future.as_mut() else {
            return Poll::Ready(());
        };
        // SAFETY: see above.
        match unsafe { Pin::new_unchecked(future) }.poll(cx) {
            Poll::Ready(output) => {
                this.future = None;
                this.join.complete(Ok(output));
                Poll::Ready(())
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn fail(self: Pin<&mut Self>, error: JoinError) {
        // SAFETY: as in `poll`; the future is dropped in place.
        let this = unsafe { self.get_unchecked_mut() };
        this.future = None;
        this.join.complete(Err(error));
    }
}

const IDLE: u8 = 0;
const SCHEDULED: u8 = 1;
const RUNNING: u8 = 2;
const NOTIFIED: u8 = 3;
const DONE: u8 = 4;

static NEXT_TASK_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_task_id() -> u64 {
    NEXT_TASK_ID.fetch_add(1, Ordering::Relaxed)
}

pub struct Task {
    pub id: u64,
    state: AtomicU8,
    aborted: AtomicBool,
    future: Mutex<Option<Pin<Box<dyn Erased>>>>,
    shared: Weak<Shared>,
}

impl fmt::Debug for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Task")
            .field("id", &self.id)
            .field("state", &self.state.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Task {
    /// Queues the task unless it is queued, done, or being polled (then it is queued again when
    /// that poll returns).
    fn schedule(self: &Arc<Self>) {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            let next = match state {
                IDLE => SCHEDULED,
                RUNNING => NOTIFIED,
                _ => return,
            };
            match self
                .state
                .compare_exchange_weak(state, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(actual) => state = actual,
            }
        }
        if state == IDLE {
            if let Some(shared) = self.shared.upgrade() {
                if WORKER_OF.get() == shared.id {
                    // Woken on one of its runtime's workers: run it there next.
                    if let Some(displaced) =
                        NEXT.with_borrow_mut(|next| next.replace(Arc::clone(self)))
                    {
                        shared.push(displaced);
                    }
                } else {
                    shared.push(Arc::clone(self));
                }
            } else {
                self.cancel_now();
            }
        }
    }

    pub fn abort(self: &Arc<Self>) {
        self.aborted.store(true, Ordering::SeqCst);
        self.schedule();
    }

    /// Drops the future (if still there) and completes the join as cancelled.
    fn cancel_now(&self) {
        let future = lock(&self.future).take();
        self.state.store(DONE, Ordering::Release);
        if let Some(mut future) = future {
            let id = self.id;
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| {
                future.as_mut().fail(JoinError::cancelled(id));
            })) {
                // A destructor panicked; the join already holds the cancellation.
                drop(payload);
            }
        }
    }

    /// Polls the task once (the caller took it off the queue).
    fn run(self: Arc<Self>) {
        self.state.store(RUNNING, Ordering::Release);
        if self.aborted.load(Ordering::SeqCst) {
            self.cancel_now();
            self.forget();
            return;
        }
        let waker = Waker::from(Arc::clone(&self));
        let mut cx = Context::from_waker(&waker);
        let mut guard = lock(&self.future);
        let Some(future) = guard.as_mut() else {
            drop(guard);
            self.state.store(DONE, Ordering::Release);
            return;
        };
        let result = catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(&mut cx)));
        match result {
            Ok(Poll::Ready(())) => {
                let done = guard.take();
                drop(guard);
                self.state.store(DONE, Ordering::Release);
                drop(done);
                self.forget();
            }
            Ok(Poll::Pending) => {
                drop(guard);
                if self
                    .state
                    .compare_exchange(RUNNING, IDLE, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    // Woken while running: queue it again.
                    self.state.store(SCHEDULED, Ordering::Release);
                    if let Some(shared) = self.shared.upgrade() {
                        shared.push(self);
                    } else {
                        self.cancel_now();
                    }
                }
            }
            Err(payload) => {
                let future = guard.take();
                drop(guard);
                self.state.store(DONE, Ordering::Release);
                if let Some(mut future) = future {
                    let id = self.id;
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        future.as_mut().fail(JoinError::panic(id, payload));
                    }));
                }
                self.forget();
            }
        }
    }

    fn forget(&self) {
        if let Some(shared) = self.shared.upgrade() {
            lock(&shared.tasks).remove(&self.id);
        }
    }
}

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        self.schedule();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.schedule();
    }
}

// ---------------------------------------------------------------------------------------------
// Thread context
// ---------------------------------------------------------------------------------------------

thread_local! {
    /// Runtimes current on this thread (workers, `block_on`, `Handle::enter`), innermost last.
    static CURRENT: RefCell<Vec<Arc<Shared>>> = const { RefCell::new(Vec::new()) };
    /// Whether this thread is driving a runtime (a worker, or inside `block_on`), where blocking
    /// on another future is not allowed.
    static DRIVING: Cell<bool> = const { Cell::new(false) };
    /// Whether this thread is a worker of a multi-thread runtime (and of which).
    static WORKER_OF: Cell<usize> = const { Cell::new(0) };
    /// The task this worker runs next (woken here; see the module docs).
    static NEXT: RefCell<Option<Arc<Task>>> = const { RefCell::new(None) };
}

/// Makes `shared` current on this thread until dropped.
pub struct CurrentGuard {
    _not_send: std::marker::PhantomData<*const ()>,
}

impl CurrentGuard {
    pub fn enter(shared: Arc<Shared>) -> Self {
        CURRENT.with_borrow_mut(|current| current.push(shared));
        Self {
            _not_send: std::marker::PhantomData,
        }
    }
}

impl Drop for CurrentGuard {
    fn drop(&mut self) {
        CURRENT.with_borrow_mut(Vec::pop);
    }
}

/// The runtime current on this thread.
pub fn current() -> Option<Arc<Shared>> {
    CURRENT.with_borrow(|current| current.last().cloned())
}

/// Marks this thread as driving a runtime until dropped.
struct DrivingGuard {
    previous: bool,
}

impl DrivingGuard {
    fn enter() -> Self {
        assert!(
            !DRIVING.get(),
            "Cannot start a runtime from within a runtime. This happens because a function \
             (like `block_on`) attempted to block the current thread while the thread is being \
             used to drive asynchronous tasks."
        );
        DRIVING.set(true);
        Self { previous: false }
    }
}

impl Drop for DrivingGuard {
    fn drop(&mut self) {
        DRIVING.set(self.previous);
    }
}

// ---------------------------------------------------------------------------------------------
// Shared runtime state
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Queue {
    tasks: VecDeque<Arc<Task>>,
    /// Workers sleeping on their parker, most recent last.
    idle: Vec<Arc<Parker>>,
    /// A thread is blocked in the driver.
    driver_parked: bool,
    /// Threads woken to look for work that have not looked yet (see the module docs).
    searching: usize,
    /// The driver's thread was unparked to look for work (it counts in `searching`).
    driver_searching: bool,
    /// A thread holds the driver (turning it, or about to).
    driver_taken: bool,
    shutdown: bool,
}

/// The configuration a runtime was built with.
#[derive(Debug, Clone)]
pub struct Config {
    pub flavor: RuntimeFlavor,
    pub workers: usize,
    pub thread_name: String,
    pub stack_size: Option<usize>,
    pub max_blocking_threads: usize,
}

pub struct Shared {
    pub id: usize,
    pub config: Config,
    queue: Mutex<Queue>,
    pub driver: Driver,
    pub blocking: BlockingPool,
    /// Every unfinished task, to drop at shutdown.
    tasks: Mutex<BTreeMap<u64, Weak<Task>>>,
    /// Worker threads alive (a multi-thread runtime; more than configured while some block in
    /// place).
    workers_alive: AtomicUsize,
    /// How many times a thread parked (in the driver or on its parker): an idle runtime parks
    /// once per thread and stays parked, a spinning one would count up fast.
    pub parks: AtomicU64,
    /// Workers blocked in `block_in_place` (their replacements are not surplus).
    in_place: AtomicUsize,
    worker_threads: Mutex<Vec<thread::JoinHandle<()>>>,
    /// The thread holding a current-thread runtime's core (running its tasks), if any.
    core_taken: Mutex<bool>,
    /// Threads waiting in `block_on` for the core.
    core_waiters: Mutex<Vec<Arc<Parker>>>,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("id", &self.id)
            .field("flavor", &self.config.flavor)
            .finish_non_exhaustive()
    }
}

static NEXT_RUNTIME_ID: AtomicUsize = AtomicUsize::new(1);

impl Shared {
    pub fn new(config: Config, paused: bool) -> std::io::Result<Arc<Self>> {
        let shared = Arc::new(Self {
            id: NEXT_RUNTIME_ID.fetch_add(1, Ordering::Relaxed),
            blocking: BlockingPool::new(
                // As Tokio: blocking threads carry the runtime's thread name too.
                config.thread_name.clone(),
                config.max_blocking_threads,
            ),
            config,
            queue: Mutex::new(Queue::default()),
            driver: Driver::new(paused)?,
            tasks: Mutex::new(BTreeMap::new()),
            workers_alive: AtomicUsize::new(0),
            in_place: AtomicUsize::new(0),
            parks: AtomicU64::new(0),
            worker_threads: Mutex::new(Vec::new()),
            core_taken: Mutex::new(false),
            core_waiters: Mutex::new(Vec::new()),
        });
        if paused {
            super::time::note_paused(true);
        }
        if shared.config.flavor == RuntimeFlavor::MultiThread {
            for _ in 0..shared.config.workers.max(1) {
                Self::start_worker(&shared)?;
            }
        }
        Ok(shared)
    }

    fn start_worker(shared: &Arc<Self>) -> std::io::Result<()> {
        shared.workers_alive.fetch_add(1, Ordering::SeqCst);
        let weak = Arc::downgrade(shared);
        let mut builder = thread::Builder::new().name(shared.config.thread_name.clone());
        if let Some(size) = shared.config.stack_size {
            builder = builder.stack_size(size);
        }
        let spawned = builder.spawn(move || {
            if let Some(shared) = weak.upgrade() {
                Self::worker_main(shared);
            }
        });
        match spawned {
            Ok(handle) => {
                lock(&shared.worker_threads).push(handle);
                Ok(())
            }
            Err(e) => {
                shared.workers_alive.fetch_sub(1, Ordering::SeqCst);
                Err(e)
            }
        }
    }

    #[allow(clippy::needless_pass_by_value)] // the worker thread owns its runtime handle
    fn worker_main(shared: Arc<Self>) {
        let _current = CurrentGuard::enter(Arc::clone(&shared));
        let _driving = DrivingGuard::enter();
        WORKER_OF.set(shared.id);
        let parker = Arc::new(Parker::default());
        let mut ticks = 0_u32;
        let mut searching = false;
        let mut next_in_a_row = 0_u32;
        loop {
            let next = NEXT.with_borrow_mut(Option::take);
            let task = match next {
                Some(task) if next_in_a_row < MAX_NEXT_IN_A_ROW => {
                    next_in_a_row += 1;
                    shared.found_work(&mut searching);
                    Some(task)
                }
                next => {
                    next_in_a_row = 0;
                    // Its turn is over: behind what is queued.
                    if let Some(task) = next {
                        shared.push(task);
                    }
                    shared.pop_searching(&mut searching)
                }
            };
            if let Some(task) = task {
                task.run();
                ticks = ticks.wrapping_add(1);
                if ticks.is_multiple_of(DRIVER_INTERVAL) {
                    shared.maintenance();
                }
                continue;
            }
            if shared.is_shutdown() {
                shared.workers_alive.fetch_sub(1, Ordering::SeqCst);
                break;
            }
            if shared.retire_surplus_worker() {
                break;
            }
            searching = shared.park(&parker, None);
        }
        WORKER_OF.set(0);
        if let Some(task) = NEXT.with_borrow_mut(Option::take) {
            shared.push(task);
        }
    }

    /// With more workers alive than configured (one that blocked in place came back), counts
    /// one out and returns `true` for the caller to exit.
    fn retire_surplus_worker(&self) -> bool {
        let target = self.config.workers.max(1) + self.in_place.load(Ordering::SeqCst);
        let mut alive = self.workers_alive.load(Ordering::SeqCst);
        while alive > target {
            match self.workers_alive.compare_exchange(
                alive,
                alive - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return true,
                Err(actual) => alive = actual,
            }
        }
        false
    }

    pub fn is_shutdown(&self) -> bool {
        lock(&self.queue).shutdown
    }

    pub fn pop(&self) -> Option<Arc<Task>> {
        lock(&self.queue).tasks.pop_front()
    }

    pub fn push(&self, task: Arc<Task>) {
        let mut queue = lock(&self.queue);
        if queue.shutdown {
            drop(queue);
            task.cancel_now();
            return;
        }
        queue.tasks.push_back(task);
        self.notify_one(queue);
    }

    /// Takes the next queued task; a worker that was woken to look for work (`searching`) is
    /// done looking.
    fn pop_searching(&self, searching: &mut bool) -> Option<Arc<Task>> {
        let mut queue = lock(&self.queue);
        let task = queue.tasks.pop_front();
        if std::mem::take(searching) {
            queue.searching = queue.searching.saturating_sub(1);
            if task.is_some() && !queue.tasks.is_empty() {
                // More than this worker can take: wake the next.
                self.notify_one(queue);
            }
        }
        task
    }

    /// A thread woken to look for work looked (and found none it takes from the queue).
    fn done_searching(&self) {
        let mut queue = lock(&self.queue);
        queue.searching = queue.searching.saturating_sub(1);
    }

    /// A woken worker found work in its next slot: it is done looking.
    fn found_work(&self, searching: &mut bool) {
        if std::mem::take(searching) {
            let mut queue = lock(&self.queue);
            queue.searching = queue.searching.saturating_sub(1);
            if !queue.tasks.is_empty() {
                self.notify_one(queue);
            }
        }
    }

    /// Wakes one thread to run queued work: a sleeping worker, else the driver; no one while a
    /// woken thread has not looked yet (it will find this work).
    fn notify_one(&self, mut queue: MutexGuard<'_, Queue>) {
        if queue.searching > 0 {
            return;
        }
        if let Some(parker) = queue.idle.pop() {
            queue.searching += 1;
            drop(queue);
            parker.unpark();
        } else if queue.driver_parked {
            queue.driver_parked = false;
            queue.driver_searching = true;
            queue.searching += 1;
            drop(queue);
            self.driver.unpark();
        }
    }

    /// Wakes whoever turns the driver, if it is blocked.
    pub fn wake_driver(&self) {
        let mut queue = lock(&self.queue);
        if queue.driver_parked {
            queue.driver_parked = false;
            drop(queue);
            self.driver.unpark();
        }
    }

    /// Turns the driver without blocking if no thread is turning it (timers and I/O keep being
    /// serviced while every thread is busy).
    fn maintenance(&self) {
        let mut queue = lock(&self.queue);
        if queue.driver_taken {
            return;
        }
        queue.driver_taken = true;
        drop(queue);
        self.driver.turn(Some(Duration::ZERO), false);
        let mut queue = lock(&self.queue);
        queue.driver_taken = false;
        drop(queue);
    }

    /// Parks the calling thread until there is work: turns the driver if free, else sleeps on
    /// `parker`. `ready` is checked under the queue lock first: when it holds (a root future was
    /// woken), this returns at once. Returns whether the thread was woken to look for work (it
    /// counts in `searching` until it looks: [`Self::pop_searching`]).
    pub fn park(&self, parker: &Arc<Parker>, ready: Option<&AtomicBool>) -> bool {
        let mut queue = lock(&self.queue);
        if !queue.tasks.is_empty()
            || queue.shutdown
            || ready.is_some_and(|r| r.load(Ordering::SeqCst))
        {
            return false;
        }
        self.parks.fetch_add(1, Ordering::Relaxed);
        if queue.driver_taken {
            queue.idle.push(Arc::clone(parker));
            drop(queue);
            parker.park();
            // Only `notify_one` (counting it) and shutdown take a parker off the idle list.
            return true;
        }
        queue.driver_taken = true;
        queue.driver_parked = true;
        drop(queue);
        // Auto-advance a paused clock only while no blocking work could still wake a task.
        let can_advance = self.blocking.is_idle();
        self.driver.turn(None, can_advance);
        let mut queue = lock(&self.queue);
        queue.driver_parked = false;
        queue.driver_taken = false;
        // This thread looks for work right away: it is not left counted as looking.
        if std::mem::take(&mut queue.driver_searching) {
            queue.searching = queue.searching.saturating_sub(1);
        }
        // Queued work this thread will not take first goes to a sleeping worker (which turns the
        // driver once it runs out), unless one is already looking.
        let takes_next = NEXT.with_borrow(Option::is_some);
        if queue.tasks.len() > usize::from(!takes_next) {
            self.notify_one(queue);
        }
        false
    }

    /// Wakes every parked thread (shutdown).
    fn unpark_all(&self) {
        let mut queue = lock(&self.queue);
        let idle = std::mem::take(&mut queue.idle);
        drop(queue);
        for parker in idle {
            parker.unpark();
        }
        self.driver.unpark();
        for parker in lock(&self.core_waiters).drain(..) {
            parker.unpark();
        }
    }

    // -----------------------------------------------------------------------------------------
    // Spawning
    // -----------------------------------------------------------------------------------------

    pub fn spawn<F>(self: &Arc<Self>, future: F) -> (Arc<Task>, Arc<JoinState<F::Output>>)
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let join = Arc::new(JoinState::new());
        let task = Arc::new(Task {
            id: next_task_id(),
            state: AtomicU8::new(SCHEDULED),
            aborted: AtomicBool::new(false),
            future: Mutex::new(Some(Box::pin(TaskCell {
                future: Some(future),
                join: Arc::clone(&join),
            }))),
            shared: Arc::downgrade(self),
        });
        lock(&self.tasks).insert(task.id, Arc::downgrade(&task));
        self.push(Arc::clone(&task));
        (task, join)
    }

    // -----------------------------------------------------------------------------------------
    // block_on
    // -----------------------------------------------------------------------------------------

    /// Runs `future` to completion on this thread. On a current-thread runtime this thread also
    /// runs the runtime's tasks while it holds the core (one thread at a time does).
    pub fn block_on<F: Future>(self: &Arc<Self>, future: F) -> F::Output {
        let _driving = DrivingGuard::enter();
        let _current = CurrentGuard::enter(Arc::clone(self));
        let parker = Arc::new(Parker::default());
        let root = Arc::new(RootWaker {
            woken: AtomicBool::new(true),
            parker: Arc::clone(&parker),
            shared: Arc::downgrade(self),
            core: AtomicBool::new(false),
        });
        let waker = Waker::from(Arc::clone(&root));
        let mut cx = Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);
        let multi = self.config.flavor == RuntimeFlavor::MultiThread;
        loop {
            if !multi && !root.core.load(Ordering::SeqCst) && self.try_take_core() {
                root.core.store(true, Ordering::SeqCst);
            }
            if root.woken.swap(false, Ordering::SeqCst)
                && let Poll::Ready(output) = future.as_mut().poll(&mut cx)
            {
                if root.core.swap(false, Ordering::SeqCst) {
                    self.release_core();
                }
                return output;
            }
            if root.core.load(Ordering::SeqCst) {
                self.run_core_turn(&root, &parker);
            } else if multi || !root.woken.load(Ordering::SeqCst) {
                if !multi {
                    let mut waiters = lock(&self.core_waiters);
                    if !waiters.iter().any(|p| Arc::ptr_eq(p, &parker)) {
                        waiters.push(Arc::clone(&parker));
                    }
                    drop(waiters);
                    // The core may have been released before we queued: check again.
                    if self.try_take_core() {
                        root.core.store(true, Ordering::SeqCst);
                        continue;
                    }
                }
                if !root.woken.load(Ordering::SeqCst) {
                    parker.park();
                }
            }
        }
    }

    /// Runs up to a batch of queued tasks (even if the root was woken meanwhile, so a root that
    /// keeps waking itself does not starve them), then parks on the driver if nothing is left
    /// and the root was not woken.
    fn run_core_turn(&self, root: &RootWaker, parker: &Arc<Parker>) {
        let mut ran = 0_u32;
        while ran < DRIVER_INTERVAL {
            let Some(task) = self.pop() else {
                break;
            };
            task.run();
            ran += 1;
        }
        if ran > 0 {
            self.maintenance();
        }
        if root.woken.load(Ordering::SeqCst) || ran == DRIVER_INTERVAL {
            return;
        }
        if self.park(parker, Some(&root.woken)) {
            self.done_searching();
        }
    }

    fn try_take_core(&self) -> bool {
        let mut taken = lock(&self.core_taken);
        if *taken {
            false
        } else {
            *taken = true;
            true
        }
    }

    fn release_core(&self) {
        *lock(&self.core_taken) = false;
        let waiters = std::mem::take(&mut *lock(&self.core_waiters));
        for parker in waiters {
            parker.unpark();
        }
    }

    // -----------------------------------------------------------------------------------------
    // Shutdown
    // -----------------------------------------------------------------------------------------

    /// Stops the runtime: workers exit, every unfinished task's future is dropped (its join
    /// reports cancellation), pending I/O fails and timers fire.
    pub fn shutdown(&self, wait_workers: Option<Duration>) {
        {
            let mut queue = lock(&self.queue);
            if queue.shutdown {
                return;
            }
            queue.shutdown = true;
        }
        if self.driver.clock.is_paused() {
            self.driver.clock.resume();
            super::time::note_paused(false);
        }
        self.unpark_all();
        let current = thread::current().id();
        let handles = std::mem::take(&mut *lock(&self.worker_threads));
        for handle in handles {
            if handle.thread().id() == current {
                continue;
            }
            match wait_workers {
                None => {
                    let _ = handle.join();
                }
                Some(_) => {
                    // Background shutdown: do not wait for workers stuck in a task.
                    drop(handle);
                }
            }
        }
        self.driver.shutdown();
        // Drop the futures of every task still alive (queued or waiting).
        let queued = std::mem::take(&mut lock(&self.queue).tasks);
        drop(queued);
        let tasks: Vec<Arc<Task>> = std::mem::take(&mut *lock(&self.tasks))
            .into_values()
            .filter_map(|weak| weak.upgrade())
            .collect();
        for task in tasks {
            task.cancel_now();
        }
        self.blocking.shutdown(wait_workers);
    }
}

/// Wakes a `block_on` root: marks it woken, then wakes its thread wherever it parks.
struct RootWaker {
    woken: AtomicBool,
    parker: Arc<Parker>,
    shared: Weak<Shared>,
    /// The thread in `block_on` holds the current-thread core (and so may park on the driver).
    core: AtomicBool,
}

impl Wake for RootWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if self.woken.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.core.load(Ordering::SeqCst) {
            if let Some(shared) = self.shared.upgrade() {
                shared.wake_driver();
            }
        } else {
            self.parker.unpark();
        }
    }
}

/// Whether the calling thread is a worker of a multi-thread runtime.
pub fn on_worker() -> bool {
    WORKER_OF.get() != 0
}

/// Runs `f` on this worker thread while another worker takes its place (see
/// `task::block_in_place`).
///
/// # Panics
///
/// * On a thread driving a current-thread runtime
pub fn block_in_place<F: FnOnce() -> R, R>(f: F) -> R {
    struct Restore(usize, Arc<Shared>);
    impl Drop for Restore {
        fn drop(&mut self) {
            self.1.in_place.fetch_sub(1, Ordering::SeqCst);
            DRIVING.set(true);
            WORKER_OF.set(self.0);
        }
    }
    struct Driving;
    impl Drop for Driving {
        fn drop(&mut self) {
            DRIVING.set(true);
        }
    }
    if !DRIVING.get() {
        return f();
    }
    let shared = current().expect("a thread driving a runtime has a current runtime");
    assert!(
        shared.config.flavor == RuntimeFlavor::MultiThread,
        "can call blocking only when running on the multi-threaded runtime"
    );
    if !on_worker() {
        // The thread in a multi-thread runtime's `block_on` runs no tasks: it can block
        // without a replacement (and may drive another future meanwhile).
        DRIVING.set(false);
        let _driving = Driving;
        return f();
    }
    // A replacement keeps the runtime's task capacity while this thread blocks.
    // Count this worker out before its replacement starts, so the replacement is not taken
    // for a surplus worker and retired before it runs anything.
    shared.in_place.fetch_add(1, Ordering::SeqCst);
    // The task this worker would run next must not wait for it.
    if let Some(task) = NEXT.with_borrow_mut(Option::take) {
        shared.push(task);
    }
    let _ = Shared::start_worker(&shared);
    let previous_worker = WORKER_OF.replace(0);
    DRIVING.set(false);
    let _restore = Restore(previous_worker, shared);
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(payload) => resume_unwind(payload),
    }
}
