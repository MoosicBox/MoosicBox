//! Spans: periods of work whose fields the events inside them carry.
//!
//! Each thread keeps a stack of the spans it has entered; the top one is its current span.
//! A span's parent is the span that was current when it was created.

use std::any::Any;
use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};

use crate::dispatch::{self, Subscriber};
use crate::field::{Fields, Value, ValueSet};
use crate::metadata::{Callsite, Metadata};

/// Per-span state subscribers keep, one value per type.
#[derive(Default)]
pub struct Extensions {
    items: Vec<Box<dyn Any + Send + Sync>>,
}

impl Extensions {
    /// The stored `T`, if any.
    #[must_use]
    pub fn get<T: 'static>(&self) -> Option<&T> {
        self.items.iter().find_map(|item| item.downcast_ref())
    }

    /// The stored `T`, mutably, if any.
    pub fn get_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.items.iter_mut().find_map(|item| item.downcast_mut())
    }

    /// Stores `value`, replacing any `T` stored before.
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        match self.get_mut::<T>() {
            Some(existing) => *existing = value,
            None => self.items.push(Box::new(value)),
        }
    }
}

/// An enabled span: its call site, parent, and the state subscribers keep for it.
pub struct SpanData {
    metadata: &'static Metadata<'static>,
    parent: Option<Arc<Self>>,
    extensions: Mutex<Extensions>,
    subscriber: Arc<dyn Subscriber>,
}

impl SpanData {
    /// The span's call site.
    #[must_use]
    pub const fn metadata(&self) -> &'static Metadata<'static> {
        self.metadata
    }

    /// The span that was current when this one was created.
    #[must_use]
    pub const fn parent(&self) -> Option<&Arc<Self>> {
        self.parent.as_ref()
    }

    /// The subscribers' state for this span.
    pub fn extensions(&self) -> MutexGuard<'_, Extensions> {
        self.extensions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for SpanData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpanData")
            .field("name", &self.metadata.name())
            .finish_non_exhaustive()
    }
}

/// Creates a span from `switchy_log`'s macros, or a disabled one when nobody wants it.
#[must_use]
pub fn new_span(callsite: &'static Callsite, values: &[&dyn Value]) -> Span {
    let metadata = callsite.metadata();
    if !(dispatch::level_enabled(metadata.level()) && callsite.is_enabled()) {
        return Span::none();
    }
    Span::new(
        metadata,
        &ValueSet::new(metadata.fields(), values),
        current_span(),
    )
}

/// A span handle: entering it makes it the thread's current span. Disabled spans do nothing.
#[derive(Clone, Default)]
pub struct Span {
    data: Option<Arc<SpanData>>,
}

impl Span {
    /// A span with `parent`, sent to the current subscriber (if there is one).
    #[must_use]
    pub fn new(
        metadata: &'static Metadata<'static>,
        fields: &dyn Fields,
        parent: Option<Arc<SpanData>>,
    ) -> Self {
        let Some(subscriber) = dispatch::current() else {
            return Self::none();
        };
        let data = Arc::new(SpanData {
            metadata,
            parent,
            extensions: Mutex::default(),
            subscriber,
        });
        data.subscriber.new_span(&data, fields);
        Self { data: Some(data) }
    }

    /// A disabled span.
    #[must_use]
    pub const fn none() -> Self {
        Self { data: None }
    }

    /// The thread's current span (disabled if there is none).
    #[must_use]
    pub fn current() -> Self {
        Self {
            data: current_span(),
        }
    }

    /// Whether the span is disabled.
    #[must_use]
    pub const fn is_none(&self) -> bool {
        self.data.is_none()
    }

    /// The span's state, if enabled.
    #[must_use]
    pub const fn data(&self) -> Option<&Arc<SpanData>> {
        self.data.as_ref()
    }

    /// Makes this the thread's current span until the guard drops.
    #[must_use = "the span is exited when the guard drops"]
    pub fn enter(&self) -> Entered<'_> {
        if let Some(data) = &self.data {
            enter(data);
        }
        Entered {
            span: self,
            not_send: PhantomData,
        }
    }

    /// Runs `f` with this as the current span.
    pub fn in_scope<T>(&self, f: impl FnOnce() -> T) -> T {
        let _entered = self.enter();
        f()
    }

    /// Records `value` in the field `name`, if the span declares one by that name.
    pub fn record(&self, name: &str, value: impl Value) -> &Self {
        if let Some(data) = &self.data
            && let Some(name) = data.metadata.fields().iter().find(|field| **field == name)
        {
            let values: [&dyn Value; 1] = [&value];
            data.subscriber
                .record(data, &ValueSet::new(std::slice::from_ref(name), &values));
        }
        self
    }
}

impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.data {
            Some(data) => data.fmt(f),
            None => f.write_str("Span::none()"),
        }
    }
}

/// Keeps a span entered; exits it on drop. Stays on the thread that entered it.
pub struct Entered<'a> {
    span: &'a Span,
    not_send: PhantomData<std::rc::Rc<()>>,
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        if let Some(data) = &self.span.data {
            exit(data);
        }
    }
}

struct Frame {
    span: Arc<SpanData>,
    /// Entered again while already on the stack: not the current span while above.
    duplicate: bool,
}

thread_local! {
    static STACK: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
}

/// Sends fields recorded later to the span's subscriber.
pub fn record(span: &SpanData, fields: &dyn Fields) {
    span.subscriber.record(span, fields);
}

/// Pushes `span` on this thread's stack and tells its subscriber.
pub fn enter(span: &Arc<SpanData>) {
    STACK.with(|stack| {
        let mut stack = stack.borrow_mut();
        let duplicate = stack.iter().any(|frame| Arc::ptr_eq(&frame.span, span));
        stack.push(Frame {
            span: Arc::clone(span),
            duplicate,
        });
    });
    span.subscriber.enter(span);
}

/// Removes the most recent entry of `span` from this thread's stack and tells its subscriber.
pub fn exit(span: &Arc<SpanData>) {
    STACK.with(|stack| {
        let mut stack = stack.borrow_mut();
        if let Some(index) = stack
            .iter()
            .rposition(|frame| Arc::ptr_eq(&frame.span, span))
        {
            stack.remove(index);
        }
    });
    span.subscriber.exit(span);
}

/// This thread's current span.
#[must_use]
pub fn current_span() -> Option<Arc<SpanData>> {
    STACK.with(|stack| {
        stack
            .borrow()
            .iter()
            .rev()
            .find(|frame| !frame.duplicate)
            .map(|frame| Arc::clone(&frame.span))
    })
}

/// Attaches a span to a future: it is entered whenever the future is polled.
pub trait Instrument: Future + Sized {
    /// This future, polled inside `span`.
    fn instrument(self, span: Span) -> Instrumented<Self> {
        Instrumented {
            future: Box::pin(self),
            span,
        }
    }

    /// This future, polled inside the span current now.
    fn in_current_span(self) -> Instrumented<Self> {
        self.instrument(Span::current())
    }
}

impl<F: Future> Instrument for F {}

/// A future polled inside a span.
pub struct Instrumented<F> {
    future: Pin<Box<F>>,
    span: Span,
}

impl<F: Future> Future for Instrumented<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = &mut *self;
        let _entered = this.span.enter();
        this.future.as_mut().poll(cx)
    }
}
