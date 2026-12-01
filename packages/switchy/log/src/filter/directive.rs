//! Directives: `target[span{field=value}]=level`, as `RUST_LOG`-style strings write them.

use std::cmp::Ordering;
use std::fmt;

use switchy_regex::{RegexBuilder, bytes};

use crate::level::{LevelFilter, ParseLevelFilterError};
use crate::metadata::Metadata;

/// A directive that could not be parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// Malformed syntax.
    Invalid,
    /// The level is not a level.
    Level(ParseLevelFilterError),
    /// A field value is not a pattern filters can match with.
    Field(PatternError),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.pad("invalid filter directive"),
            Self::Level(error) => error.fmt(f),
            Self::Field(error) => write!(f, "invalid field filter: {error}"),
        }
    }
}

impl std::error::Error for ParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid => None,
            Self::Level(error) => Some(error),
            Self::Field(error) => Some(error),
        }
    }
}

impl From<ParseLevelFilterError> for ParseError {
    fn from(error: ParseLevelFilterError) -> Self {
        Self::Level(error)
    }
}

/// Why a field value's pattern was refused.
///
/// The texts are the ones filters have always reported for these patterns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternError {
    /// Not a regular expression (or one that could match text that is not UTF-8).
    Syntax,
    /// Asserts a Unicode word boundary (`\b`, `\B`, `\<`, `\>`, `\b{...}`); `(?-u:\b)` and the
    /// like are ASCII and accepted.
    UnicodeWordBoundary,
}

impl fmt::Display for PatternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Syntax => "error building NFA",
            Self::UnicodeWordBoundary => {
                "unsupported regex feature for DFAs: cannot build DFAs for regexes with Unicode \
                 word boundaries; switch to ASCII word boundaries, or heuristically enable \
                 Unicode word boundaries or use a different regex engine"
            }
        })
    }
}

impl std::error::Error for PatternError {}

/// A field value that is not a boolean or number: a regular expression a string field, or any
/// other value's `Debug` form, must match.
///
/// The text matches when the leftmost-first match of the pattern over its bytes ends exactly at
/// its end. That match may start anywhere (`foo` matches `xfoo`), but nothing may follow it:
/// `foo` does not match `foobar`, `a` does not match `aa` (the first `a` is the match),
/// `a|ab` does not match `ab` (the leftmost-first match is `a`), and `x*` does not match `ab`
/// (the empty match at the start comes first). The match is found over bytes, so an empty
/// match inside a UTF-8 character counts as the leftmost one: `(?-u:\B)` does not match `aé`.
/// These are the matches filters have always made.
#[derive(Debug, Clone)]
pub(super) struct Pattern(bytes::Regex);

impl Pattern {
    /// Compiles `pattern`, once per directive.
    ///
    /// Accepted are the patterns a `&str` regex accepts, without a size limit, except those
    /// asserting Unicode word boundaries. The byte regex compiled from it does the matching, as
    /// it reports empty matches inside characters where a `&str` regex skips them.
    fn new(pattern: &str) -> Result<Self, PatternError> {
        let checked = RegexBuilder::new(pattern)
            .size_limit(usize::MAX)
            .build()
            .map_err(|_| PatternError::Syntax)?;
        if checked.has_unicode_word_boundary() {
            return Err(PatternError::UnicodeWordBoundary);
        }
        bytes::RegexBuilder::new(pattern)
            .size_limit(usize::MAX)
            .build()
            .map(Self)
            .map_err(|_| PatternError::Syntax)
    }

    /// Whether `text` matches: see [`Pattern`].
    pub(super) fn matches(&self, text: &str) -> bool {
        self.0
            .find(text.as_bytes())
            .is_some_and(|found| found.end() == text.len())
    }

    fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// What a field's value must be for a span to match.
#[derive(Debug, Clone)]
pub(super) enum ValueMatch {
    Bool(bool),
    F64(f64),
    U64(u64),
    I64(i64),
    NaN,
    Pattern(Pattern),
}

impl ValueMatch {
    fn parse(text: &str) -> Result<Self, PatternError> {
        text.parse::<bool>()
            .map(Self::Bool)
            .or_else(|_| text.parse::<u64>().map(Self::U64))
            .or_else(|_| text.parse::<i64>().map(Self::I64))
            .or_else(|_| {
                text.parse::<f64>().map(|value| {
                    if value.is_nan() {
                        Self::NaN
                    } else {
                        Self::F64(value)
                    }
                })
            })
            .or_else(|_| Pattern::new(text).map(Self::Pattern))
    }

    /// Position among the kinds, for ordering directives.
    const fn rank(&self) -> u8 {
        match self {
            Self::Bool(_) => 0,
            Self::F64(_) => 1,
            Self::NaN => 2,
            Self::U64(_) => 3,
            Self::I64(_) => 4,
            Self::Pattern(_) => 5,
        }
    }
}

impl PartialEq for ValueMatch {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for ValueMatch {}

impl PartialOrd for ValueMatch {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ValueMatch {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            // Never NaN: that is `ValueMatch::NaN`.
            (Self::F64(a), Self::F64(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
            (Self::U64(a), Self::U64(b)) => a.cmp(b),
            (Self::I64(a), Self::I64(b)) => a.cmp(b),
            (Self::Pattern(a), Self::Pattern(b)) => a.as_str().cmp(b.as_str()),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

/// `name` or `name=value` inside a directive's braces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FieldMatch {
    pub(super) name: String,
    pub(super) value: Option<ValueMatch>,
}

impl FieldMatch {
    fn parse(text: &str) -> Result<Self, ParseError> {
        let mut parts = text.split('=');
        let name = parts.next().unwrap_or_default().to_owned();
        let value = parts
            .next()
            .map(ValueMatch::parse)
            .transpose()
            .map_err(ParseError::Field)?;
        Ok(Self { name, value })
    }
}

impl PartialOrd for FieldMatch {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FieldMatch {
    fn cmp(&self, other: &Self) -> Ordering {
        self.value
            .is_some()
            .cmp(&other.value.is_some())
            .then_with(|| self.name.cmp(&other.name))
            .then_with(|| self.value.cmp(&other.value))
    }
}

/// One comma-separated directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directive {
    pub(super) in_span: Option<String>,
    pub(super) fields: Vec<FieldMatch>,
    pub(super) target: Option<String>,
    pub(super) level: LevelFilter,
}

/// Where the parser is inside a directive.
#[derive(Clone, Copy)]
enum State {
    Start,
    LevelOrTarget { start: usize },
    Span { start: usize },
    Field { start: usize },
    Fields,
    Target,
    Level { start: usize },
    Complete,
}

/// `text` as a level if it is one, else as a target admitting everything.
fn level_or_target(text: &str) -> (LevelFilter, Option<String>) {
    match text {
        "" => (LevelFilter::TRACE, None),
        text => text.parse::<LevelFilter>().map_or_else(
            |_| (LevelFilter::TRACE, Some(text.to_owned())),
            |level| (level, None),
        ),
    }
}

fn level(text: &str) -> Result<LevelFilter, ParseError> {
    match text {
        "" => Ok(LevelFilter::TRACE),
        text => Ok(text.parse()?),
    }
}

impl Directive {
    /// Parses one directive (no commas outside braces).
    ///
    /// # Errors
    ///
    /// [`ParseError::Level`] for a level that is not one, [`ParseError::Invalid`] otherwise.
    pub fn parse(from: &str) -> Result<Self, ParseError> {
        let mut directive = Self {
            in_span: None,
            fields: Vec::new(),
            target: None,
            level: LevelFilter::TRACE,
        };
        // Indices below are into the trimmed text but slice the untrimmed one, as the
        // directive syntax always has: leading spaces shift every slice.
        let mut state = State::Start;
        for (index, c) in from.trim().char_indices() {
            state = match (state, c) {
                (State::Start, '[') => State::Span { start: index + 1 },
                (State::Start, c) if !['-', ':', '_'].contains(&c) && !c.is_alphanumeric() => {
                    return Err(ParseError::Invalid);
                }
                (State::Start, _) => State::LevelOrTarget { start: index },
                (State::LevelOrTarget { start }, '=') => {
                    directive.target = Some(from[start..index].to_owned());
                    State::Level { start: index + 1 }
                }
                (State::LevelOrTarget { start }, '[') => {
                    directive.target = Some(from[start..index].to_owned());
                    State::Span { start: index + 1 }
                }
                (State::LevelOrTarget { start }, ',') => {
                    (directive.level, directive.target) = level_or_target(&from[start..]);
                    State::Complete
                }
                (State::Target, '=') => State::Level { start: index + 1 },
                (State::Span { start }, ']') => {
                    directive.in_span = Some(from[start..index].to_owned());
                    State::Target
                }
                (State::Span { start }, '{') => {
                    directive.in_span = match &from[start..index] {
                        "" => None,
                        name => Some(name.to_owned()),
                    };
                    State::Field { start: index + 1 }
                }
                (State::Field { start }, '}') => {
                    directive.fields.push(match &from[start..index] {
                        "" => return Err(ParseError::Invalid),
                        field => FieldMatch::parse(field)?,
                    });
                    State::Fields
                }
                (State::Field { start }, ',') => {
                    directive.fields.push(match &from[start..index] {
                        "" => return Err(ParseError::Invalid),
                        field => FieldMatch::parse(field)?,
                    });
                    State::Field { start: index + 1 }
                }
                (State::Fields, ']') => State::Target,
                (State::Level { start }, ',') => {
                    directive.level = level(&from[start..index])?;
                    State::Complete
                }
                (
                    state @ (State::LevelOrTarget { .. }
                    | State::Span { .. }
                    | State::Field { .. }
                    | State::Level { .. }),
                    _,
                ) => state,
                _ => return Err(ParseError::Invalid),
            };
        }
        match state {
            State::LevelOrTarget { start } => {
                (directive.level, directive.target) = level_or_target(&from[start..]);
            }
            State::Level { start } => directive.level = level(&from[start..])?,
            State::Target | State::Complete => {}
            _ => return Err(ParseError::Invalid),
        }
        Ok(directive)
    }

    pub(super) const fn has_name(&self) -> bool {
        self.in_span.is_some()
    }

    fn is_static(&self) -> bool {
        !self.has_name() && !self.fields.iter().any(|field| field.value.is_some())
    }

    pub(super) const fn is_dynamic(&self) -> bool {
        self.has_name() || !self.fields.is_empty()
    }

    pub(super) fn to_static(&self) -> Option<StaticDirective> {
        self.is_static().then(|| StaticDirective {
            target: self.target.clone(),
            field_names: self.fields.iter().map(|field| field.name.clone()).collect(),
            level: self.level,
        })
    }

    /// The value matches this directive needs of a span from `metadata`, if it declares
    /// every field named.
    pub(super) fn field_matcher(&self, metadata: &Metadata<'_>) -> Option<CallsiteMatch> {
        let mut fields = Vec::new();
        for field in &self.fields {
            let name = metadata.fields().iter().find(|name| **name == field.name)?;
            if let Some(value) = &field.value {
                fields.push((*name, value.clone()));
            }
        }
        (!fields.is_empty()).then_some(CallsiteMatch {
            fields,
            level: self.level,
        })
    }
}

/// Most specific first: longer targets, then span names, then more fields.
fn specificity(
    target: Option<&String>,
    in_span: Option<&String>,
    fields: usize,
) -> (Option<usize>, bool, usize) {
    (target.map(String::len), in_span.is_some(), fields)
}

impl PartialOrd for Directive {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Directive {
    fn cmp(&self, other: &Self) -> Ordering {
        specificity(
            self.target.as_ref(),
            self.in_span.as_ref(),
            self.fields.len(),
        )
        .cmp(&specificity(
            other.target.as_ref(),
            other.in_span.as_ref(),
            other.fields.len(),
        ))
        .then_with(|| {
            self.target
                .cmp(&other.target)
                .then_with(|| self.in_span.cmp(&other.in_span))
                .then_with(|| self.fields.cmp(&other.fields))
        })
        .reverse()
    }
}

/// A directive decided by a call site alone: target, level and field names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StaticDirective {
    pub(super) target: Option<String>,
    pub(super) field_names: Vec<String>,
    pub(super) level: LevelFilter,
}

impl PartialOrd for StaticDirective {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for StaticDirective {
    fn cmp(&self, other: &Self) -> Ordering {
        specificity(self.target.as_ref(), None, self.field_names.len())
            .cmp(&specificity(
                other.target.as_ref(),
                None,
                other.field_names.len(),
            ))
            .then_with(|| {
                self.target
                    .cmp(&other.target)
                    .then_with(|| self.field_names.cmp(&other.field_names))
            })
            .reverse()
    }
}

/// What a directive needs to decide whether it applies to a call site.
pub(super) trait Match: Ord {
    fn cares_about(&self, metadata: &Metadata<'_>) -> bool;
    fn level(&self) -> LevelFilter;
}

fn target_matches(target: Option<&String>, metadata: &Metadata<'_>) -> bool {
    target.is_none_or(|target| metadata.target().starts_with(target.as_str()))
}

impl Match for StaticDirective {
    fn cares_about(&self, metadata: &Metadata<'_>) -> bool {
        target_matches(self.target.as_ref(), metadata)
            && (!metadata.is_event()
                || self.field_names.iter().all(|name| metadata.has_field(name)))
    }

    fn level(&self) -> LevelFilter {
        self.level
    }
}

impl Match for Directive {
    fn cares_about(&self, metadata: &Metadata<'_>) -> bool {
        target_matches(self.target.as_ref(), metadata)
            && self
                .in_span
                .as_ref()
                .is_none_or(|name| name == metadata.name())
            && self
                .fields
                .iter()
                .all(|field| metadata.has_field(&field.name))
    }

    fn level(&self) -> LevelFilter {
        self.level
    }
}

/// Directives in order of specificity, and the most verbose level among them.
#[derive(Debug)]
pub(super) struct DirectiveSet<T> {
    directives: Vec<T>,
    pub(super) max_level: LevelFilter,
}

impl<T> Default for DirectiveSet<T> {
    fn default() -> Self {
        Self {
            directives: Vec::new(),
            max_level: LevelFilter::OFF,
        }
    }
}

impl<T: Match> DirectiveSet<T> {
    pub(super) const fn is_empty(&self) -> bool {
        self.directives.is_empty()
    }

    /// Adds `directive`, replacing an equally specific one with the same target, span and
    /// fields.
    pub(super) fn add(&mut self, directive: T) {
        self.max_level = self.max_level.max(directive.level());
        match self.directives.binary_search(&directive) {
            Ok(index) => self.directives[index] = directive,
            Err(index) => self.directives.insert(index, directive),
        }
    }

    pub(super) fn directives_for<'a>(
        &'a self,
        metadata: &'a Metadata<'a>,
    ) -> impl Iterator<Item = &'a T> + 'a {
        self.directives
            .iter()
            .filter(move |directive| directive.cares_about(metadata))
    }
}

impl DirectiveSet<StaticDirective> {
    /// Whether the most specific directive that applies admits the call site.
    pub(super) fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.directives_for(metadata)
            .next()
            .is_some_and(|directive| directive.level.admits(metadata.level()))
    }
}

/// The field values a span from one call site must have for a directive to apply.
#[derive(Debug, Clone)]
pub(super) struct CallsiteMatch {
    pub(super) fields: Vec<(&'static str, ValueMatch)>,
    pub(super) level: LevelFilter,
}

/// How the dynamic directives treat a span call site: field matches to check per span, and
/// the level directives without values give it.
#[derive(Debug)]
pub(super) struct CallsiteMatcher {
    pub(super) field_matches: Vec<CallsiteMatch>,
    pub(super) base_level: LevelFilter,
}

impl DirectiveSet<Directive> {
    pub(super) fn matcher(&self, metadata: &Metadata<'_>) -> Option<CallsiteMatcher> {
        let mut base_level: Option<LevelFilter> = None;
        let field_matches: Vec<_> = self
            .directives_for(metadata)
            .filter_map(|directive| {
                if let Some(matched) = directive.field_matcher(metadata) {
                    return Some(matched);
                }
                base_level =
                    Some(base_level.map_or(directive.level, |base| base.max(directive.level)));
                None
            })
            .collect();
        match base_level {
            Some(base_level) => Some(CallsiteMatcher {
                field_matches,
                base_level,
            }),
            None if !field_matches.is_empty() => Some(CallsiteMatcher {
                field_matches,
                base_level: LevelFilter::OFF,
            }),
            None => None,
        }
    }

    pub(super) fn has_value_filters(&self) -> bool {
        self.directives
            .iter()
            .any(|directive| directive.fields.iter().any(|field| field.value.is_some()))
    }
}
