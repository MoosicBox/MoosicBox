//! Per-run simulation state shared by the switchy simulators.
//!
//! Every switchy simulator (time, random, threads, PTYs, ...) keeps its state for one
//! simulation run in a [`Context`]. Each OS thread has a *current* context; code reaches the
//! run's state through [`current`]. A thread that has never been given a context lazily gets
//! a fresh one of its own, so threads that know nothing about each other stay independent,
//! exactly as thread-local state would.
//!
//! Simulated threads (`switchy_thread`) are real OS threads, so a spawned simulated thread is
//! given its parent's context with [`set_current`] before it runs any user code. All threads of
//! one run then share the same seed, clock and RNG streams. Scheduling guarantees that only one
//! of them runs at a time, so this sharing stays deterministic.
//!
//! The crate also owns the run's seed ([`seed`], read from `SIMULATOR_SEED`) and a portable
//! PRNG ([`Rng`]) with independent named [`stream`]s, so adding draws in one simulator does not
//! perturb another. It has no dependencies beyond `std`.
//!
//! # Examples
//!
//! ```rust
//! use std::sync::Mutex;
//!
//! #[derive(Default)]
//! struct Counter(Mutex<u64>);
//!
//! let counter = switchy_simulation::state::<Counter>();
//! *counter.0.lock().unwrap() += 1;
//! assert_eq!(*switchy_simulation::state::<Counter>().0.lock().unwrap(), 1);
//!
//! let value = switchy_simulation::stream("example").lock().unwrap().next_u64();
//! # let _ = value;
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod digest;
mod inherit;
pub mod process;
mod rng;

pub use digest::{Digest, observe, observe_debug};
pub use inherit::{Inheritance, inherited, with_inherited, without_inherited};
pub use rng::Rng;

use std::{
    any::{Any, TypeId},
    cell::RefCell,
    collections::BTreeMap,
    hash::{BuildHasher as _, Hasher as _},
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

type Slot = Arc<dyn Any + Send + Sync>;

/// One value per type.
#[derive(Default)]
struct Slots(Mutex<BTreeMap<TypeId, Slot>>);

impl Slots {
    /// The `T`, created with `init` on first use.
    ///
    /// `init` runs without the lock held; if a `T` is stored first, that value wins.
    fn get_or_init<T: Any + Send + Sync>(&self, init: impl FnOnce() -> T) -> Arc<T> {
        self.get().unwrap_or_else(|| {
            let value: Slot = Arc::new(init());
            // One that comes too late is dropped with no lock held: it may look for state.
            let slot = Arc::clone(
                lock(&self.0)
                    .entry(TypeId::of::<T>())
                    .or_insert_with(|| Arc::clone(&value)),
            );
            typed(slot)
        })
    }

    /// The `T`, if something already made it.
    fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        let slot = lock(&self.0).get(&TypeId::of::<T>()).map(Arc::clone);
        slot.map(typed)
    }
}

fn typed<T: Any + Send + Sync>(slot: Slot) -> Arc<T> {
    slot.downcast()
        .unwrap_or_else(|_| unreachable!("slots are keyed by their type"))
}

static NEXT_CONTEXT_ID: LazyLock<AtomicU64> = LazyLock::new(|| AtomicU64::new(counter_start()));

/// Where a process-wide counter of the simulators (context, task and lock ids, ...) starts:
/// `1`, or with `SIMULATOR_PERTURB` set, somewhere random.
///
/// No run may depend on such counters, whose values depend on what ran before it in the
/// process. Starting them elsewhere makes a run that does observe something else, which a
/// replay in a fresh, perturbed process (simvar's `SIMULATOR_VERIFY_DETERMINISM=process`)
/// then reports.
#[must_use]
pub fn counter_start() -> u64 {
    if std::env::var_os("SIMULATOR_PERTURB").is_some_and(|v| !v.is_empty() && v != "0") {
        1 + (entropy() & ((1 << 40) - 1))
    } else {
        1
    }
}

/// The state of one simulation run, shared by every thread taking part in it.
///
/// A context holds the run's seed, its named RNG streams, and one value per type for each
/// simulator that keeps per-run state ([`Context::state`]).
pub struct Context {
    id: u64,
    seed: Mutex<u64>,
    streams: Mutex<BTreeMap<String, Arc<Mutex<Rng>>>>,
    slots: Slots,
    run: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("id", &self.id)
            .field("seed", &self.seed())
            .finish_non_exhaustive()
    }
}

impl Context {
    /// A new context with the given seed and no simulator state.
    #[must_use]
    pub fn new(seed: u64) -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_CONTEXT_ID.fetch_add(1, Ordering::Relaxed),
            seed: Mutex::new(seed),
            streams: Mutex::new(BTreeMap::new()),
            slots: Slots::default(),
            run: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Mark this context as a simulation run's (simvar does, as each run starts). Code that
    /// must not run outside a run (the simulators' sources of randomness, say) checks
    /// [`in_run`].
    pub fn begin_run(&self) {
        self.run.store(true, Ordering::Relaxed);
    }

    /// Whether this context is a simulation run's ([`Context::begin_run`]).
    #[must_use]
    pub fn is_run(&self) -> bool {
        self.run.load(Ordering::Relaxed)
    }

    /// A process-unique identifier of this context.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// The run's seed.
    #[must_use]
    pub fn seed(&self) -> u64 {
        *lock(&self.seed)
    }

    /// Replace the run's seed. Every named stream restarts from the new seed.
    pub fn set_seed(&self, seed: u64) {
        *lock(&self.seed) = seed;
        self.reset_streams();
    }

    /// Restart every named stream from the current seed, so each yields its sequence again
    /// from the start. Handles to streams stay valid and observe the restart.
    pub fn reset_streams(&self) {
        let seed = self.seed();
        for (name, stream) in lock(&self.streams).iter() {
            *lock(stream) = Rng::new(stream_seed(seed, name));
        }
    }

    /// The named RNG stream. Each name yields an independent sequence derived from the seed
    /// and the name, so the draws of one simulator never shift another's.
    #[must_use]
    pub fn stream(&self, name: &str) -> Arc<Mutex<Rng>> {
        let mut streams = lock(&self.streams);
        if let Some(stream) = streams.get(name) {
            return Arc::clone(stream);
        }
        let stream = Arc::new(Mutex::new(Rng::new(stream_seed(self.seed(), name))));
        streams.insert(name.to_owned(), Arc::clone(&stream));
        stream
    }

    /// This run's value of `T`, created with `T::default()` on first use.
    #[must_use]
    pub fn state<T: Any + Send + Sync + Default>(&self) -> Arc<T> {
        self.state_with(T::default)
    }

    /// This run's value of `T`, created with `init` on first use.
    ///
    /// `init` runs without any lock held, so it may itself read other state of the run. If
    /// it (or another thread) stores a `T` first, that value wins and `init`'s is dropped.
    ///
    /// # Panics
    ///
    /// * Never in practice: a slot is keyed by its type, so it always holds a `T`.
    #[must_use]
    pub fn state_with<T: Any + Send + Sync>(&self, init: impl FnOnce() -> T) -> Arc<T> {
        self.slots.get_or_init(init)
    }

    /// This run's value of `T`, if something already made it; never makes one.
    #[must_use]
    pub fn existing_state<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.slots.get()
    }

    /// Drop every simulator's state, so each starts fresh on next use. The seed is kept and
    /// named streams restart from it.
    ///
    /// The state is dropped with no lock held, as it may itself look for state of the run.
    pub fn clear(&self) {
        let slots = std::mem::take(&mut *lock(&self.slots.0));
        drop(slots);
        self.reset_streams();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A stable 64-bit FNV-1a hash of `name`, mixed with `seed`, as a stream's seed.
fn stream_seed(seed: u64, name: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in name.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    rng::splitmix64(&mut (seed ^ hash))
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Context>>> = const { RefCell::new(None) };
}

/// Whether threads must be given a context before they reach the simulators
/// ([`require_contexts`]).
static CONTEXTS_REQUIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// From now on, a thread that reaches the simulators without having been given a context
/// ([`set_current`], [`with_context`]) panics, instead of quietly getting a fresh context of
/// its own.
///
/// Simulation harnesses (simvar) call this as a simulation starts, after giving their own
/// threads contexts. Every thread taking part in a run is then one the run knows: a simulated
/// thread (`switchy_thread`), which shares its run's context. A thread started any other way
/// (`std::thread::spawn` in simulated code, or a dependency's thread pool) is outside the
/// run's scheduler, clock and seed, and is reported at its first simulator call.
pub fn require_contexts() {
    CONTEXTS_REQUIRED.store(true, Ordering::Relaxed);
}

/// Whether the current thread has a context (given, or made by an earlier [`current`]).
#[must_use]
pub fn has_current() -> bool {
    CURRENT.with_borrow(Option::is_some)
}

/// Whether [`current`] would succeed on this thread.
///
/// It would when the thread has a context, or may make one. It would not once
/// [`require_contexts`] was called, on a thread no run knows (for example the harness's own
/// thread after its runs ended), where simulator calls must not reach for a run's state.
#[must_use]
pub fn context_available() -> bool {
    has_current() || !CONTEXTS_REQUIRED.load(Ordering::Relaxed)
}

/// The current thread's context, creating a fresh one seeded with [`initial_seed`] if the
/// thread has none yet.
///
/// # Panics
///
/// * If the thread has no context and [`require_contexts`] was called: the thread was not
///   started through the simulators (a `std::thread::spawn`, say)
#[must_use]
pub fn current() -> Arc<Context> {
    if let Some(context) = CURRENT.with_borrow(Clone::clone) {
        return context;
    }
    // Assert with no borrow of `CURRENT` held: a panic hook that reaches the simulators (as
    // harnesses' do) must find it free, or the panic aborts the process before reporting.
    assert!(
        !CONTEXTS_REQUIRED.load(Ordering::Relaxed),
        "thread {:?} reached a switchy simulator, but no simulation run knows it: it was \
             started outside the simulation's scheduler (std::thread::spawn, or a \
             dependency's thread pool), so its clock, randomness and schedule are no run's. \
             Start it with switchy_thread (or switchy_async), or keep it off simulated code. \
             RUST_BACKTRACE=1 shows where it reached the simulator.",
        std::thread::current().name().unwrap_or("<unnamed>")
    );
    CURRENT.with_borrow_mut(|current| {
        Arc::clone(current.get_or_insert_with(|| Context::new(initial_seed())))
    })
}

/// Make `context` the current thread's context, returning the previous one. `None` leaves the
/// thread without one, so the next [`current`] creates a fresh context.
#[allow(clippy::must_use_candidate)] // installing is the point; the previous value is optional
pub fn set_current(context: Option<Arc<Context>>) -> Option<Arc<Context>> {
    CURRENT.with_borrow_mut(|current| std::mem::replace(current, context))
}

/// Run `f` with `context` as the current thread's context, restoring the previous one
/// afterwards, also when `f` panics.
pub fn with_context<R>(context: Arc<Context>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<Context>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_current(self.0.take());
        }
    }
    let _restore = Restore(set_current(Some(context)));
    f()
}

/// Mark the current thread's context as a simulation run's; see [`Context::begin_run`].
pub fn begin_run() {
    current().begin_run();
}

/// The current thread's context, if it has one.
///
/// Never creates a context, and never panics, also while the thread ends or its context is
/// being set.
#[must_use]
pub fn try_current() -> Option<Arc<Context>> {
    CURRENT
        .try_with(|current| current.try_borrow().ok()?.clone())
        .ok()?
}

/// Whether the current thread is taking part in a simulation run.
///
/// Its context was marked with [`begin_run`] (simulated threads share their run's context).
/// Never creates a context, and never panics: a thread whose context is being torn down (or
/// set) is in no run.
#[must_use]
pub fn in_run() -> bool {
    CURRENT
        .try_with(|current| {
            current
                .try_borrow()
                .is_ok_and(|current| current.as_ref().is_some_and(|context| context.is_run()))
        })
        .unwrap_or(false)
}

/// The next identifiers of kind `K`, per run.
struct Ids<K>(AtomicU64, std::marker::PhantomData<fn() -> K>);

/// Where identifiers handed out outside a run start: far beyond what a run counts to, so the
/// two never meet.
const OUTSIDE_RUNS: u64 = 1 << 48;

/// A fresh identifier of kind `K` (a task, a runtime, a lock, ...), unique among its kind's.
///
/// Inside a simulation run ([`in_run`]) identifiers are counted per run from 1, so a run's
/// identifiers never depend on what ran before it in the process, or beside it. Outside a run
/// they come from a process-wide counter in a range of its own, started elsewhere when
/// perturbed ([`counter_start`]).
#[must_use]
pub fn next_id<K: Any>() -> u64 {
    if in_run() {
        return current()
            .state_with(|| Ids::<K>(AtomicU64::new(1), std::marker::PhantomData))
            .0
            .fetch_add(1, Ordering::Relaxed);
    }
    let mut outside = lock(&OUTSIDE_IDS);
    let next = outside
        .entry(TypeId::of::<K>())
        .or_insert_with(|| OUTSIDE_RUNS + counter_start());
    let id = *next;
    *next += 1;
    drop(outside);
    id
}

/// The next identifier of each kind handed out outside a run ([`next_id`]).
static OUTSIDE_IDS: Mutex<BTreeMap<TypeId, u64>> = Mutex::new(BTreeMap::new());

/// This run's value of `T`; see [`Context::state`].
#[must_use]
pub fn state<T: Any + Send + Sync + Default>() -> Arc<T> {
    current().state::<T>()
}

/// This run's value of `T`, created with `init` on first use; see [`Context::state_with`].
#[must_use]
pub fn state_with<T: Any + Send + Sync>(init: impl FnOnce() -> T) -> Arc<T> {
    current().state_with(init)
}

/// This run's value of `T`, if something already made it; see [`Context::existing_state`].
#[must_use]
pub fn existing_state<T: Any + Send + Sync>() -> Option<Arc<T>> {
    current().existing_state::<T>()
}

/// The current run's named RNG stream; see [`Context::stream`].
#[must_use]
pub fn stream(name: &str) -> Arc<Mutex<Rng>> {
    current().stream(name)
}

/// The current run's seed.
#[must_use]
pub fn seed() -> u64 {
    current().seed()
}

/// Set the current run's seed; see [`Context::set_seed`].
pub fn set_seed(seed: u64) {
    current().set_seed(seed);
}

/// Give the current run a new seed from [`gen_seed`].
pub fn reset_seed() {
    set_seed(gen_seed());
}

/// Restart the current run's named streams from its seed; see [`Context::reset_streams`].
pub fn reset_streams() {
    current().reset_streams();
}

static INITIAL_SEED: LazyLock<u64> = LazyLock::new(|| {
    std::env::var("SIMULATOR_SEED")
        .ok()
        .map_or_else(entropy, |value| {
            value
                .parse::<u64>()
                .unwrap_or_else(|e| panic!("SIMULATOR_SEED must be a u64: '{value}' ({e})"))
        })
});

static SEED_SOURCE: LazyLock<Mutex<Rng>> = LazyLock::new(|| Mutex::new(Rng::new(*INITIAL_SEED)));

/// The process's initial seed: `SIMULATOR_SEED` when set, otherwise random.
///
/// # Panics
///
/// * If `SIMULATOR_SEED` is set but is not a `u64`
#[must_use]
pub fn initial_seed() -> u64 {
    *INITIAL_SEED
}

/// Whether `SIMULATOR_SEED` fixes the initial seed.
#[must_use]
pub fn contains_fixed_seed() -> bool {
    std::env::var("SIMULATOR_SEED").is_ok()
}

/// The next seed in the process-wide sequence derived from [`initial_seed`], for starting
/// another run.
#[must_use]
pub fn gen_seed() -> u64 {
    lock(&SEED_SOURCE).next_u64()
}

/// 64 random bits from the operating system, without dependencies: std seeds its hash keys
/// from the OS random source.
fn entropy() -> u64 {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| {
                u64::try_from(d.as_nanos() & u128::from(u64::MAX)).unwrap_or(0)
            }),
    );
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Counter(Mutex<u64>);

    #[test]
    fn state_is_per_context_and_shared_within_one() {
        let a = Context::new(1);
        let b = Context::new(1);
        *a.state::<Counter>().0.lock().unwrap() += 2;
        assert_eq!(*a.state::<Counter>().0.lock().unwrap(), 2);
        assert_eq!(*b.state::<Counter>().0.lock().unwrap(), 0);
    }

    #[test]
    fn state_initializers_may_read_other_state() {
        #[derive(Default)]
        struct Inner(u64);
        struct Outer(u64);
        let context = Context::new(1);
        let outer = context.state_with(|| Outer(context.state_with(|| Inner(4)).0 + 1));
        assert_eq!(outer.0, 5);
        assert_eq!(context.state::<Inner>().0, 4);
    }

    #[test]
    fn streams_are_independent_and_reproducible() {
        let a = Context::new(7);
        let b = Context::new(7);
        let x: Vec<u64> = (0..4)
            .map(|_| a.stream("x").lock().unwrap().next_u64())
            .collect();
        let _ = b.stream("y").lock().unwrap().next_u64();
        let x2: Vec<u64> = (0..4)
            .map(|_| b.stream("x").lock().unwrap().next_u64())
            .collect();
        assert_eq!(x, x2, "draws on another stream must not shift this one");
        assert_ne!(x[0], a.stream("y").lock().unwrap().next_u64());
    }

    #[test]
    fn reset_streams_restarts_existing_handles() {
        let context = Context::new(3);
        let handle = context.stream("s");
        let first = handle.lock().unwrap().next_u64();
        let _ = handle.lock().unwrap().next_u64();
        context.reset_streams();
        assert_eq!(handle.lock().unwrap().next_u64(), first);
    }

    #[test]
    fn with_context_installs_and_restores() {
        let outer = current();
        let inner = Context::new(42);
        with_context(Arc::clone(&inner), || {
            assert_eq!(current().id(), inner.id());
            assert_eq!(seed(), 42);
        });
        assert_eq!(current().id(), outer.id());
    }

    #[test]
    fn required_contexts_reject_unknown_threads() {
        // Process-wide: other tests' threads all start with contexts or never reach here
        // after it is set, so it is checked in a child process.
        if std::env::var_os("SWITCHY_SIMULATION_REQUIRE_CONTEXTS_CHILD").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::required_contexts_reject_unknown_threads"])
                .env("SWITCHY_SIMULATION_REQUIRE_CONTEXTS_CHILD", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }
        let given = Context::new(3);
        set_current(Some(Arc::clone(&given)));
        require_contexts();
        assert_eq!(
            current().id(),
            given.id(),
            "a thread with a context keeps it"
        );
        let shared = Arc::clone(&given);
        std::thread::spawn(move || with_context(shared, || current().seed()))
            .join()
            .unwrap();
        let unknown = std::thread::spawn(|| current().seed()).join();
        assert!(unknown.is_err(), "a thread nobody gave a context panics");
    }

    #[test]
    fn identifiers_are_counted_per_run() {
        struct Kind;
        struct Other;
        std::thread::spawn(|| {
            let outside = next_id::<Kind>();
            assert!(outside >= OUTSIDE_RUNS);
            assert_eq!(next_id::<Kind>(), outside + 1);
            for seed in [1, 2] {
                let run = Context::new(seed);
                run.begin_run();
                with_context(run, || {
                    assert_eq!(next_id::<Kind>(), 1, "each run counts from 1");
                    assert_eq!(next_id::<Kind>(), 2);
                    assert_eq!(next_id::<Other>(), 1, "kinds count separately");
                });
            }
            assert_eq!(next_id::<Kind>(), outside + 2);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn only_a_marked_context_is_a_run() {
        std::thread::spawn(|| {
            assert!(!in_run(), "a thread without a context is in no run");
            let run = Context::new(7);
            with_context(Arc::clone(&run), || {
                assert!(!in_run());
                begin_run();
                assert!(in_run());
            });
            assert!(!in_run(), "the run ends with its context");
            with_context(run, || {
                assert!(in_run(), "a run's threads share its context");
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn threads_without_a_context_are_independent() {
        let here = current().id();
        let there = std::thread::spawn(|| current().id()).join().unwrap();
        assert_ne!(here, there);
    }

    #[test]
    fn an_installed_context_is_shared_across_threads() {
        let context = Context::new(9);
        let shared = Arc::clone(&context);
        std::thread::spawn(move || {
            set_current(Some(shared));
            *state::<Counter>().0.lock().unwrap() += 5;
        })
        .join()
        .unwrap();
        assert_eq!(*context.state::<Counter>().0.lock().unwrap(), 5);
    }

    #[test]
    fn a_cleared_context_drops_state_that_looks_for_state() {
        #[derive(Default)]
        struct Looks(Option<Arc<AtomicU64>>);
        impl Drop for Looks {
            fn drop(&mut self) {
                let _ = state::<Counter>();
                if let Some(dropped) = &self.0 {
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let dropped = Arc::new(AtomicU64::new(0));
        let context = Context::new(3);
        with_context(Arc::clone(&context), || {
            let _ = state_with(|| Looks(Some(Arc::clone(&dropped))));
            context.clear();
        });
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }
}
