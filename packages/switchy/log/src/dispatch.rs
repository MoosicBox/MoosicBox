//! Where records go: the process's subscriber, or one scoped to a thread for a while.

use std::cell::RefCell;
use std::fmt;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::field::Fields;
use crate::level::{Level, LevelFilter};
use crate::metadata::{Interest, Metadata};
use crate::span::{SpanData, current_span};

/// Receives events and spans and decides which it wants.
///
/// Spans are created, stored and entered by `switchy_log`; a subscriber keeps what it needs
/// about one in its [`extensions`](SpanData::extensions).
pub trait Subscriber: Send + Sync + 'static {
    /// Whether a call site's records are wanted always, never, or depending on context.
    /// Asked once per call site and cached until the subscriber changes.
    fn interest(&self, metadata: &Metadata<'_>) -> Interest;

    /// Whether this record is wanted now ([`Interest::Sometimes`] call sites and records
    /// that have no call site, such as the `log` crate's).
    fn enabled(&self, metadata: &Metadata<'_>) -> bool;

    /// The most verbose level any record could be wanted at.
    fn max_level(&self) -> LevelFilter;

    /// An enabled event.
    fn event(&self, event: &Event<'_>);

    /// An enabled span was created with these fields.
    fn new_span(&self, span: &SpanData, fields: &dyn Fields);

    /// Fields were recorded on a span after it was created.
    fn record(&self, span: &SpanData, fields: &dyn Fields);

    /// The span became the thread's current span.
    fn enter(&self, span: &SpanData) {
        let _ = span;
    }

    /// The span stopped being the thread's current span.
    fn exit(&self, span: &SpanData) {
        let _ = span;
    }
}

/// An event: its call site's metadata, its fields, and the span it happened in.
pub struct Event<'a> {
    metadata: &'a Metadata<'a>,
    fields: &'a dyn Fields,
    parent: Parent<'a>,
}

/// The span an event belongs to.
#[derive(Clone, Copy)]
pub enum Parent<'a> {
    /// The thread's current span, if any.
    Current,
    /// No span.
    Root,
    /// This span.
    Explicit(&'a Arc<SpanData>),
}

impl<'a> Event<'a> {
    /// An event in `parent`.
    #[must_use]
    pub const fn new(
        metadata: &'a Metadata<'a>,
        fields: &'a dyn Fields,
        parent: Parent<'a>,
    ) -> Self {
        Self {
            metadata,
            fields,
            parent,
        }
    }

    /// The call site's description.
    #[must_use]
    pub const fn metadata(&self) -> &'a Metadata<'a> {
        self.metadata
    }

    /// The event's fields; an event's message is its `message` field.
    #[must_use]
    pub const fn fields(&self) -> &'a dyn Fields {
        self.fields
    }

    /// The span the event happened in, if any.
    #[must_use]
    pub fn span(&self) -> Option<Arc<SpanData>> {
        match self.parent {
            Parent::Current => current_span(),
            Parent::Root => None,
            Parent::Explicit(span) => Some(Arc::clone(span)),
        }
    }
}

impl fmt::Debug for Event<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Event")
            .field("metadata", self.metadata)
            .finish_non_exhaustive()
    }
}

/// The installed subscriber. In a simulation, that of the program that hosts it: each simulated
/// process installs one of its own (`Own`).
static GLOBAL: OnceLock<Arc<dyn Subscriber>> = OnceLock::new();

/// The most verbose level any subscriber could want. Without one, nothing (unless the `log`
/// crate may want records, which only it can say).
static MAX_LEVEL: AtomicU8 = AtomicU8::new(NO_SUBSCRIBER_LEVEL.verbosity());

const NO_SUBSCRIBER_LEVEL: LevelFilter = if cfg!(feature = "log") {
    LevelFilter::TRACE
} else {
    LevelFilter::OFF
};

/// Bumped whenever which subscriber records go to changes; call sites that decided their
/// interest under an older generation decide again.
static GENERATION: AtomicU32 = AtomicU32::new(0);

/// How many threads have a scoped subscriber.
static SCOPED: AtomicUsize = AtomicUsize::new(0);

/// Serializes changes to `SCOPED` with the generation bump that goes with them.
static SCOPED_CHANGE: Mutex<()> = Mutex::new(());

/// The subscriber a simulated process installed, gone with the process.
#[cfg(feature = "simulator")]
#[derive(Default)]
struct Own(OnceLock<Arc<dyn Subscriber>>);

/// What the current simulated process installed, if this is one and it did.
#[cfg(feature = "simulator")]
fn own() -> Option<Arc<dyn Subscriber>> {
    switchy_simulation::process::current()?;
    switchy_simulation::process::state::<Own>().0.get().cloned()
}

thread_local! {
    static THREAD_DEFAULT: RefCell<Option<Arc<dyn Subscriber>>> = const { RefCell::new(None) };
}

/// The generation interest decided now belongs to.
pub(crate) fn generation() -> u32 {
    GENERATION.load(Ordering::SeqCst)
}

/// Starts a new generation and forgets every call site's cached interest.
fn bump_generation() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    crate::metadata::forget_interest();
}

/// Whether events at `level` could be wanted by anyone: the macros' first check.
#[inline]
#[must_use]
pub fn level_enabled(level: Level) -> bool {
    level.verbosity() <= MAX_LEVEL.load(Ordering::Relaxed)
}

/// The most verbose level any record could be wanted at now.
#[must_use]
pub fn max_level() -> LevelFilter {
    #[cfg(feature = "simulator")]
    if let Some(own) = own() {
        return own.max_level();
    }
    LevelFilter::from_verbosity(MAX_LEVEL.load(Ordering::Relaxed))
}

/// Calls `f` with the subscriber records on this thread go to.
#[inline]
pub(crate) fn with_current<R>(f: impl FnOnce(Option<&Arc<dyn Subscriber>>) -> R) -> R {
    if SCOPED.load(Ordering::Relaxed) > 0
        && let Some(scoped) = THREAD_DEFAULT.with(|current| current.borrow().clone())
    {
        return f(Some(&scoped));
    }
    #[cfg(feature = "simulator")]
    if let Some(own) = own() {
        return f(Some(&own));
    }
    f(GLOBAL.get())
}

/// The subscriber records on this thread go to.
#[must_use]
pub fn current() -> Option<Arc<dyn Subscriber>> {
    with_current(|subscriber| subscriber.map(Arc::clone))
}

/// The interest the current subscriber has in a call site, and the generation to cache it
/// under (none while scoped subscribers exist, or where simulated processes may have their own:
/// then each thread may answer differently).
pub(crate) fn interest(metadata: &Metadata<'_>) -> (Option<u32>, Interest) {
    let generation = generation();
    let cacheable = !cfg!(feature = "simulator") && SCOPED.load(Ordering::Relaxed) == 0;
    let interest = with_current(|subscriber| match subscriber {
        Some(subscriber) => subscriber.interest(metadata),
        None if cfg!(feature = "log") => Interest::Sometimes,
        None => Interest::Never,
    });
    (cacheable.then_some(generation), interest)
}

/// Whether the current subscriber wants this record now.
#[must_use]
pub fn enabled(metadata: &Metadata<'_>) -> bool {
    with_current(|subscriber| {
        subscriber.map_or_else(
            || without_subscriber_enabled(metadata),
            |subscriber| subscriber.enabled(metadata),
        )
    })
}

/// Whether the `log` crate's logger wants a record nobody else would take.
#[cfg(feature = "log")]
fn without_subscriber_enabled(metadata: &Metadata<'_>) -> bool {
    crate::log_bridge::forward_enabled(metadata)
}

#[cfg(not(feature = "log"))]
const fn without_subscriber_enabled(_: &Metadata<'_>) -> bool {
    false
}

/// Sends an enabled event in the current span to the current subscriber (or, without one,
/// to the `log` crate).
pub fn event(metadata: &Metadata<'_>, fields: &dyn Fields) {
    event_in(metadata, fields, Parent::Current);
}

/// Sends an enabled event in `parent` to the current subscriber (or, without one, to the
/// `log` crate).
pub fn event_in(metadata: &Metadata<'_>, fields: &dyn Fields, parent: Parent<'_>) {
    with_current(|subscriber| {
        if let Some(subscriber) = subscriber {
            subscriber.event(&Event::new(metadata, fields, parent));
        } else {
            #[cfg(feature = "log")]
            crate::log_bridge::forward(metadata, fields);
        }
    });
}

/// A subscriber was already installed.
#[derive(Debug)]
pub struct SetGlobalDefaultError;

impl fmt::Display for SetGlobalDefaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("a global default trace dispatcher has already been set")
    }
}

impl std::error::Error for SetGlobalDefaultError {}

/// Installs the process's subscriber, once.
///
/// # Errors
///
/// [`SetGlobalDefaultError`] if one is already installed.
pub fn set_global_default(subscriber: impl Subscriber) -> Result<(), SetGlobalDefaultError> {
    let subscriber: Arc<dyn Subscriber> = Arc::new(subscriber);
    let max_level = subscriber.max_level();
    #[cfg(feature = "simulator")]
    if switchy_simulation::process::current().is_some() {
        switchy_simulation::process::state::<Own>()
            .0
            .set(subscriber)
            .map_err(|_| SetGlobalDefaultError)?;
        // Only a first check, which other processes share: it may let through what the
        // subscriber then refuses.
        MAX_LEVEL.fetch_max(max_level.verbosity(), Ordering::Relaxed);
        return Ok(());
    }
    GLOBAL.set(subscriber).map_err(|_| SetGlobalDefaultError)?;
    let _change = SCOPED_CHANGE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if SCOPED.load(Ordering::Relaxed) == 0 {
        if cfg!(feature = "simulator") {
            MAX_LEVEL.fetch_max(max_level.verbosity(), Ordering::Relaxed);
        } else {
            MAX_LEVEL.store(max_level.verbosity(), Ordering::Relaxed);
        }
    }
    bump_generation();
    Ok(())
}

/// Sends this thread's records to `subscriber` while `f` runs.
pub fn with_default<T>(subscriber: impl Subscriber, f: impl FnOnce() -> T) -> T {
    let subscriber: Arc<dyn Subscriber> = Arc::new(subscriber);
    {
        let _change = SCOPED_CHANGE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        SCOPED.fetch_add(1, Ordering::Relaxed);
        // Any thread may want anything now.
        MAX_LEVEL.store(LevelFilter::TRACE.verbosity(), Ordering::Relaxed);
        bump_generation();
    }
    let previous = THREAD_DEFAULT.with(|current| current.borrow_mut().replace(subscriber));
    let _restore = Restore(previous);
    f()
}

struct Restore(Option<Arc<dyn Subscriber>>);

impl Drop for Restore {
    fn drop(&mut self) {
        let previous = self.0.take();
        THREAD_DEFAULT.with(|current| *current.borrow_mut() = previous);
        let _change = SCOPED_CHANGE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A simulation's stays: its processes' subscribers are not known here.
        if SCOPED.fetch_sub(1, Ordering::Relaxed) == 1 && !cfg!(feature = "simulator") {
            let max_level = GLOBAL
                .get()
                .map_or(NO_SUBSCRIBER_LEVEL, |global| global.max_level());
            MAX_LEVEL.store(max_level.verbosity(), Ordering::Relaxed);
        }
        bump_generation();
    }
}
