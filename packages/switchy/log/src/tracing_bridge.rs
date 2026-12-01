//! The `tracing` crate's events and spans, sent to `switchy_log`'s subscriber.
//!
//! Third-party crates that write through `tracing` keep reaching the same filter and sinks:
//! their spans become `switchy_log` spans (on the same per-thread stack, so either crate's
//! events show either crate's spans), and their events `switchy_log` events.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use tracing_core::span::{Attributes, Current, Id, Record};
use tracing_core::subscriber::Interest as TracingInterest;
use tracing_core::{Event as TracingEvent, LevelFilter as TracingLevelFilter};

use crate::dispatch::{self, Parent};
use crate::field::{Field, Fields, Visit};
use crate::level::{Level, LevelFilter};
use crate::metadata::{Interest, Kind, Metadata};
use crate::span::{self, Span, SpanData};

type TracingMetadata = tracing_core::Metadata<'static>;

const fn level(level: tracing_core::Level) -> Level {
    match level {
        tracing_core::Level::ERROR => Level::ERROR,
        tracing_core::Level::WARN => Level::WARN,
        tracing_core::Level::INFO => Level::INFO,
        tracing_core::Level::DEBUG => Level::DEBUG,
        _ => Level::TRACE,
    }
}

const fn level_filter(filter: LevelFilter) -> TracingLevelFilter {
    match filter.into_level() {
        None => TracingLevelFilter::OFF,
        Some(Level::ERROR) => TracingLevelFilter::ERROR,
        Some(Level::WARN) => TracingLevelFilter::WARN,
        Some(Level::INFO) => TracingLevelFilter::INFO,
        Some(Level::DEBUG) => TracingLevelFilter::DEBUG,
        Some(_) => TracingLevelFilter::TRACE,
    }
}

/// A `tracing` call site, described for `switchy_log` once and kept for the process.
fn describe(metadata: &TracingMetadata) -> &'static Metadata<'static> {
    let fields: Vec<&'static str> = metadata.fields().iter().map(|field| field.name()).collect();
    Box::leak(Box::new(Metadata::new(
        metadata.name(),
        metadata.target(),
        level(*metadata.level()),
        metadata.module_path(),
        metadata.file(),
        metadata.line(),
        Box::leak(fields.into_boxed_slice()),
        if metadata.is_span() {
            Kind::Span
        } else {
            Kind::Event
        },
    )))
}

/// A `switchy_log` span made from a `tracing` one: how `tracing` refers to it.
struct TracingSpan {
    id: u64,
    metadata: &'static TracingMetadata,
}

/// `tracing` values, read through a `switchy_log` visitor.
struct TracingFields<F: Fn(&mut dyn tracing_core::field::Visit)>(F);

impl<F: Fn(&mut dyn tracing_core::field::Visit)> Fields for TracingFields<F> {
    fn record(&self, visitor: &mut dyn Visit) {
        (self.0)(&mut Visitor(visitor));
    }
}

struct Visitor<'a>(&'a mut dyn Visit);

impl tracing_core::field::Visit for Visitor<'_> {
    fn record_debug(&mut self, field: &tracing_core::Field, value: &dyn std::fmt::Debug) {
        self.0.record_debug(&Field::new(field.name()), value);
    }

    fn record_f64(&mut self, field: &tracing_core::Field, value: f64) {
        self.0.record_f64(&Field::new(field.name()), value);
    }

    fn record_i64(&mut self, field: &tracing_core::Field, value: i64) {
        self.0.record_i64(&Field::new(field.name()), value);
    }

    fn record_u64(&mut self, field: &tracing_core::Field, value: u64) {
        self.0.record_u64(&Field::new(field.name()), value);
    }

    fn record_i128(&mut self, field: &tracing_core::Field, value: i128) {
        self.0.record_i128(&Field::new(field.name()), value);
    }

    fn record_u128(&mut self, field: &tracing_core::Field, value: u128) {
        self.0.record_u128(&Field::new(field.name()), value);
    }

    fn record_bool(&mut self, field: &tracing_core::Field, value: bool) {
        self.0.record_bool(&Field::new(field.name()), value);
    }

    fn record_str(&mut self, field: &tracing_core::Field, value: &str) {
        self.0.record_str(&Field::new(field.name()), value);
    }

    fn record_bytes(&mut self, field: &tracing_core::Field, value: &[u8]) {
        self.0.record_bytes(&Field::new(field.name()), value);
    }

    fn record_error(
        &mut self,
        field: &tracing_core::Field,
        value: &(dyn std::error::Error + 'static),
    ) {
        self.0.record_error(&Field::new(field.name()), value);
    }
}

/// A `tracing` subscriber that hands everything to `switchy_log`'s current subscriber.
#[derive(Default)]
pub struct TracingBridge {
    described: RwLock<HashMap<tracing_core::callsite::Identifier, &'static Metadata<'static>>>,
    spans: Mutex<BTreeMap<u64, (Arc<SpanData>, usize)>>,
    next_id: AtomicU64,
}

impl TracingBridge {
    /// Installs the bridge as the `tracing` crate's global subscriber.
    ///
    /// # Errors
    ///
    /// `tracing` already has one.
    pub fn init() -> Result<(), tracing_core::dispatcher::SetGlobalDefaultError> {
        tracing_core::dispatcher::set_global_default(tracing_core::Dispatch::new(Self::default()))
    }

    fn metadata(&self, metadata: &'static TracingMetadata) -> &'static Metadata<'static> {
        let key = metadata.callsite();
        if let Some(described) = self
            .described
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return described;
        }
        let mut described = self
            .described
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = described.entry(key).or_insert_with(|| describe(metadata));
        let metadata: &'static Metadata<'static> = entry;
        metadata
    }

    fn span(&self, id: &Id) -> Option<Arc<SpanData>> {
        self.spans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id.into_u64())
            .map(|(span, _)| Arc::clone(span))
    }
}

impl tracing_core::Subscriber for TracingBridge {
    fn register_callsite(&self, metadata: &'static TracingMetadata) -> TracingInterest {
        // `tracing` keeps this answer for good: while it could change (scoped subscribers),
        // ask every time instead.
        match dispatch::interest(self.metadata(metadata)) {
            (None, _) | (_, Interest::Sometimes) => TracingInterest::sometimes(),
            (Some(_), Interest::Always) => TracingInterest::always(),
            (Some(_), Interest::Never) => TracingInterest::never(),
        }
    }

    fn enabled(&self, metadata: &tracing_core::Metadata<'_>) -> bool {
        let fields: Vec<&'static str> =
            metadata.fields().iter().map(|field| field.name()).collect();
        dispatch::enabled(&Metadata::new(
            metadata.name(),
            metadata.target(),
            level(*metadata.level()),
            metadata.module_path(),
            metadata.file(),
            metadata.line(),
            &fields,
            if metadata.is_span() {
                Kind::Span
            } else {
                Kind::Event
            },
        ))
    }

    fn max_level_hint(&self) -> Option<TracingLevelFilter> {
        Some(level_filter(dispatch::max_level()))
    }

    fn new_span(&self, attributes: &Attributes<'_>) -> Id {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let parent = if attributes.is_contextual() {
            span::current_span()
        } else {
            attributes.parent().and_then(|parent| self.span(parent))
        };
        let fields = TracingFields(|visitor: &mut dyn tracing_core::field::Visit| {
            attributes.record(visitor);
        });
        let span = Span::new(self.metadata(attributes.metadata()), &fields, parent);
        if let Some(data) = span.data() {
            data.extensions().insert(TracingSpan {
                id,
                metadata: attributes.metadata(),
            });
            self.spans
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id, (Arc::clone(data), 1));
        }
        Id::from_u64(id)
    }

    fn record(&self, id: &Id, values: &Record<'_>) {
        if let Some(data) = self.span(id) {
            let fields = TracingFields(|visitor: &mut dyn tracing_core::field::Visit| {
                values.record(visitor);
            });
            span::record(&data, &fields);
        }
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &TracingEvent<'_>) {
        let explicit;
        let parent = if event.is_contextual() {
            Parent::Current
        } else if let Some(span) = event.parent().and_then(|parent| self.span(parent)) {
            explicit = span;
            Parent::Explicit(&explicit)
        } else {
            Parent::Root
        };
        let fields =
            TracingFields(|visitor: &mut dyn tracing_core::field::Visit| event.record(visitor));
        dispatch::event_in(self.metadata(event.metadata()), &fields, parent);
    }

    fn enter(&self, id: &Id) {
        if let Some(data) = self.span(id) {
            span::enter(&data);
        }
    }

    fn exit(&self, id: &Id) {
        if let Some(data) = self.span(id) {
            span::exit(&data);
        }
    }

    fn clone_span(&self, id: &Id) -> Id {
        if let Some((_, references)) = self
            .spans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&id.into_u64())
        {
            *references += 1;
        }
        id.clone()
    }

    fn try_close(&self, id: Id) -> bool {
        let mut spans = self.spans.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((_, references)) = spans.get_mut(&id.into_u64()) else {
            return false;
        };
        *references -= 1;
        if *references == 0 {
            spans.remove(&id.into_u64());
            true
        } else {
            false
        }
    }

    fn current_span(&self) -> Current {
        span::current_span()
            .and_then(|current| {
                current
                    .extensions()
                    .get::<TracingSpan>()
                    .map(|span| Current::new(Id::from_u64(span.id), span.metadata))
            })
            .unwrap_or_else(Current::none)
    }
}
