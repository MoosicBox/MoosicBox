//! Which records to keep, from directive strings such as `info,app::db=debug`.
//!
//! A directive is `target[span{field=value,...}]=level`, every part optional:
//!
//! * `level` alone sets the level for every target; `target` alone admits it at `trace`.
//! * a record's target matches a directive whose target it starts with; the most specific
//!   directive that applies decides (longest target, then with a span, then most fields).
//! * `[span]` and `[{field=value}]` admit events inside matching spans at the directive's
//!   level while the span is entered. A field value that is not a boolean or number matches
//!   a string field equal to it, or a value whose `Debug` form is exactly it.
//! * levels are names in any case (`off`, `Error`, ..., `TRACE`) or numbers 0 (`off`) to 5.

mod directive;

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use directive::{CallsiteMatch, DirectiveSet, StaticDirective, ValueMatch};
pub use directive::{Directive, ParseError};

use crate::field::{Field, Fields, Visit};
use crate::level::LevelFilter;
use crate::metadata::{Interest, Metadata};
use crate::span::SpanData;

/// A set of directives deciding which records are kept.
#[derive(Debug)]
pub struct Filter {
    statics: DirectiveSet<StaticDirective>,
    dynamics: DirectiveSet<Directive>,
    has_dynamics: bool,
    /// Tells this filter's entries apart on the threads' span-scope stacks.
    id: u64,
}

thread_local! {
    /// The levels entered spans matching a dynamic directive admit, innermost last.
    static SCOPE: RefCell<Vec<(u64, LevelFilter)>> = const { RefCell::new(Vec::new()) };
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl Filter {
    /// Parses comma-separated directives, skipping (and reporting on stderr) any that do not
    /// parse. With no directives left, only errors are kept.
    #[must_use]
    pub fn new(directives: &str) -> Self {
        let parsed = directives
            .split(',')
            .filter(|text| !text.is_empty())
            .filter_map(|text| match Directive::parse(text) {
                Ok(directive) => Some(directive),
                Err(error) => {
                    eprintln!("ignoring `{text}`: {error}");
                    None
                }
            });
        let mut filter = Self::from_directives(parsed);
        if !filter.has_dynamics && filter.statics.is_empty() {
            filter.add_directive(Directive {
                in_span: None,
                fields: Vec::new(),
                target: None,
                level: LevelFilter::ERROR,
            });
        }
        filter
    }

    /// Parses comma-separated directives, all of which must parse. With none, nothing is kept.
    ///
    /// # Errors
    ///
    /// The first directive's [`ParseError`].
    pub fn try_new(directives: &str) -> Result<Self, ParseError> {
        let parsed = directives
            .split(',')
            .filter(|text| !text.is_empty())
            .map(Directive::parse)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self::from_directives(parsed))
    }

    fn from_directives(directives: impl IntoIterator<Item = Directive>) -> Self {
        let mut filter = Self {
            statics: DirectiveSet::default(),
            dynamics: DirectiveSet::default(),
            has_dynamics: false,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        };
        for directive in directives {
            filter.add_directive(directive);
        }
        filter
    }

    /// Adds one directive.
    pub fn add_directive(&mut self, directive: Directive) {
        if let Some(static_directive) = directive.to_static() {
            self.statics.add(static_directive);
        }
        if directive.is_dynamic() {
            self.has_dynamics = true;
            self.dynamics.add(directive);
        }
    }

    /// The most verbose level any record could be kept at.
    #[must_use]
    pub fn max_level(&self) -> LevelFilter {
        if self.dynamics.has_value_filters() {
            return LevelFilter::TRACE;
        }
        self.statics.max_level.max(self.dynamics.max_level)
    }

    /// Whether a call site's records are kept always, never, or depending on entered spans.
    #[must_use]
    pub fn interest(&self, metadata: &Metadata<'_>) -> Interest {
        if (self.has_dynamics && metadata.is_span() && self.dynamics.matcher(metadata).is_some())
            || self.statics.enabled(metadata)
        {
            Interest::Always
        } else if self.has_dynamics {
            Interest::Sometimes
        } else {
            Interest::Never
        }
    }

    /// Whether this record is kept now.
    #[must_use]
    pub fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let level = metadata.level();
        if self.has_dynamics && self.dynamics.max_level.admits(level) {
            if metadata.is_span() && self.dynamics.matcher(metadata).is_some() {
                return true;
            }
            let in_scope = SCOPE.with(|scope| {
                scope
                    .borrow()
                    .iter()
                    .any(|&(id, admitted)| id == self.id && admitted.admits(level))
            });
            if in_scope {
                return true;
            }
        }
        self.statics.max_level.admits(level) && self.statics.enabled(metadata)
    }

    /// Notes which dynamic directives a new span can satisfy, and which it does already.
    pub fn on_new_span(&self, span: &SpanData, fields: &dyn Fields) {
        if !self.has_dynamics {
            return;
        }
        if let Some(matcher) = self.dynamics.matcher(span.metadata()) {
            let matches: Vec<SpanMatch> = matcher
                .field_matches
                .iter()
                .map(|matched| {
                    let span_match = SpanMatch::new(matched);
                    fields.record(&mut MatchVisitor(&span_match));
                    span_match
                })
                .collect();
            span.extensions().insert(SpanMatcher {
                filter: self.id,
                field_matches: matches,
                base_level: matcher.base_level,
            });
        }
    }

    /// Updates a span's field matches with values recorded later.
    pub fn on_record(&self, span: &SpanData, fields: &dyn Fields) {
        if let Some(matcher) = span.extensions().get::<SpanMatcher>()
            && matcher.filter == self.id
        {
            for span_match in &matcher.field_matches {
                fields.record(&mut MatchVisitor(span_match));
            }
        }
    }

    /// A span matching a dynamic directive admits its level while entered.
    pub fn on_enter(&self, span: &SpanData) {
        let level = span
            .extensions()
            .get::<SpanMatcher>()
            .filter(|matcher| matcher.filter == self.id)
            .map(SpanMatcher::level);
        if let Some(level) = level {
            SCOPE.with(|scope| scope.borrow_mut().push((self.id, level)));
        }
    }

    /// Undoes [`on_enter`](Self::on_enter).
    pub fn on_exit(&self, span: &SpanData) {
        let matched = span
            .extensions()
            .get::<SpanMatcher>()
            .is_some_and(|matcher| matcher.filter == self.id);
        if matched {
            SCOPE.with(|scope| {
                let mut scope = scope.borrow_mut();
                if let Some(index) = scope.iter().rposition(|&(id, _)| id == self.id) {
                    scope.remove(index);
                }
            });
        }
    }
}

/// A span's progress towards the field values one directive needs.
struct SpanMatch {
    fields: Vec<(&'static str, ValueMatch, AtomicBool)>,
    level: LevelFilter,
    has_matched: AtomicBool,
}

impl SpanMatch {
    fn new(matched: &CallsiteMatch) -> Self {
        Self {
            fields: matched
                .fields
                .iter()
                .map(|(name, value)| (*name, value.clone(), AtomicBool::new(false)))
                .collect(),
            level: matched.level,
            has_matched: AtomicBool::new(false),
        }
    }

    fn is_matched(&self) -> bool {
        if self.has_matched.load(Ordering::Acquire) {
            return true;
        }
        let matched = self
            .fields
            .iter()
            .all(|(_, _, matched)| matched.load(Ordering::Acquire));
        if matched {
            self.has_matched.store(true, Ordering::Release);
        }
        matched
    }

    fn mark(&self, field: &Field, matches: impl Fn(&ValueMatch) -> bool) {
        for (name, value, matched) in &self.fields {
            if *name == field.name() && matches(value) {
                matched.store(true, Ordering::Release);
            }
        }
    }
}

/// What a filter keeps about a span that dynamic directives apply to.
struct SpanMatcher {
    filter: u64,
    field_matches: Vec<SpanMatch>,
    base_level: LevelFilter,
}

impl SpanMatcher {
    fn level(&self) -> LevelFilter {
        self.field_matches
            .iter()
            .filter(|span_match| span_match.is_matched())
            .map(|span_match| span_match.level)
            .max()
            .unwrap_or(self.base_level)
    }
}

struct MatchVisitor<'a>(&'a SpanMatch);

/// Whether `value`'s `Debug` form is exactly `expected`, without formatting it whole.
fn debug_equals(value: &dyn std::fmt::Debug, expected: &str) -> bool {
    struct Prefix<'a>(&'a str);
    impl std::fmt::Write for Prefix<'_> {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            self.0 = self.0.strip_prefix(text).ok_or(std::fmt::Error)?;
            Ok(())
        }
    }
    let mut rest = Prefix(expected);
    std::fmt::write(&mut rest, format_args!("{value:?}")).is_ok() && rest.0.is_empty()
}

impl Visit for MatchVisitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.mark(
            field,
            |expected| matches!(expected, ValueMatch::Text(text) if debug_equals(value, text)),
        );
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.mark(field, |expected| match expected {
            ValueMatch::NaN => value.is_nan(),
            ValueMatch::F64(expected) => (value - expected).abs() < f64::EPSILON,
            _ => false,
        });
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.mark(field, |expected| match expected {
            ValueMatch::I64(expected) => value == *expected,
            ValueMatch::U64(expected) => u64::try_from(value).is_ok_and(|value| value == *expected),
            _ => false,
        });
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.mark(
            field,
            |expected| matches!(expected, ValueMatch::U64(expected) if value == *expected),
        );
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.mark(
            field,
            |expected| matches!(expected, ValueMatch::Bool(expected) if value == *expected),
        );
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.mark(
            field,
            |expected| matches!(expected, ValueMatch::Text(text) if value == text),
        );
    }
}
