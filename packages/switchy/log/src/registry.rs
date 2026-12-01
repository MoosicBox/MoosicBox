//! A subscriber that filters records with a [`Filter`] and fans them out to layers.

use std::sync::Arc;

use crate::dispatch::{Event, Subscriber};
use crate::field::Fields;
use crate::filter::Filter;
use crate::level::{Level, LevelFilter};
use crate::metadata::{Interest, Metadata};
use crate::span::SpanData;

/// One consumer of records: a writer, a collector.
///
/// A layer sees only what the registry's filter keeps, and of that only records at or below
/// its own [`level`](Self::level): events, spans, and the spans in an event's scope.
pub trait Layer: Send + Sync + 'static {
    /// The most verbose level this layer wants, on top of the registry's filter.
    fn level(&self) -> LevelFilter {
        LevelFilter::TRACE
    }

    /// A span this layer sees was created.
    fn on_new_span(&self, span: &SpanData, fields: &dyn Fields) {
        let _ = (span, fields);
    }

    /// Fields were recorded on a span this layer sees.
    fn on_record(&self, span: &SpanData, fields: &dyn Fields) {
        let _ = (span, fields);
    }

    /// An event this layer sees, in `scope`.
    fn on_event(&self, event: &Event<'_>, scope: Scope<'_>);
}

/// The spans an event is in, as one layer sees them: those at or below its level.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    leaf: Option<&'a Arc<SpanData>>,
    level: LevelFilter,
}

impl Scope<'_> {
    /// Visits the spans from the outermost to the innermost.
    ///
    /// # Errors
    ///
    /// The first error `visit` returns, which ends the walk.
    pub fn from_root<E>(self, mut visit: impl FnMut(&SpanData) -> Result<(), E>) -> Result<(), E> {
        fn walk<E>(
            span: &SpanData,
            level: LevelFilter,
            visit: &mut impl FnMut(&SpanData) -> Result<(), E>,
        ) -> Result<(), E> {
            if let Some(parent) = span.parent() {
                walk(parent, level, visit)?;
            }
            if level.admits(span.metadata().level()) {
                visit(span)?;
            }
            Ok(())
        }
        self.leaf
            .map_or(Ok(()), |leaf| walk(leaf, self.level, &mut visit))
    }

    /// Visits the spans from the innermost to the outermost.
    pub fn from_leaf(self, mut visit: impl FnMut(&SpanData)) {
        let mut span = self.leaf.map(Arc::as_ref);
        while let Some(current) = span {
            if self.level.admits(current.metadata().level()) {
                visit(current);
            }
            span = current.parent().map(Arc::as_ref);
        }
    }
}

/// Filters records with one [`Filter`] and hands them to every layer that wants them.
pub struct Registry {
    filter: Filter,
    layers: Vec<Box<dyn Layer>>,
    max_level: LevelFilter,
}

impl Registry {
    /// Layers in the order they see records (and in which spans' shared state is created).
    #[must_use]
    pub fn new(filter: Filter, layers: Vec<Box<dyn Layer>>) -> Self {
        let wanted = layers
            .iter()
            .map(|layer| layer.level())
            .max()
            .unwrap_or(LevelFilter::OFF);
        let max_level = filter.max_level().min(wanted);
        Self {
            filter,
            layers,
            max_level,
        }
    }

    fn layers_for(&self, level: Level) -> impl Iterator<Item = &dyn Layer> {
        self.layers
            .iter()
            .map(AsRef::as_ref)
            .filter(move |layer| layer.level().admits(level))
    }
}

impl Subscriber for Registry {
    fn interest(&self, metadata: &Metadata<'_>) -> Interest {
        self.filter.interest(metadata)
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.filter.enabled(metadata)
    }

    fn max_level(&self) -> LevelFilter {
        self.max_level
    }

    fn event(&self, event: &Event<'_>) {
        let level = event.metadata().level();
        if !self.layers.iter().any(|layer| layer.level().admits(level)) {
            return;
        }
        let leaf = event.span();
        for layer in self.layers_for(level) {
            layer.on_event(
                event,
                Scope {
                    leaf: leaf.as_ref(),
                    level: layer.level(),
                },
            );
        }
    }

    fn new_span(&self, span: &SpanData, fields: &dyn Fields) {
        self.filter.on_new_span(span, fields);
        for layer in self.layers_for(span.metadata().level()) {
            layer.on_new_span(span, fields);
        }
    }

    fn record(&self, span: &SpanData, fields: &dyn Fields) {
        self.filter.on_record(span, fields);
        for layer in self.layers_for(span.metadata().level()) {
            layer.on_record(span, fields);
        }
    }

    fn enter(&self, span: &SpanData) {
        self.filter.on_enter(span);
    }

    fn exit(&self, span: &SpanData) {
        self.filter.on_exit(span);
    }
}
