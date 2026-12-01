//! Errors a pattern can fail to compile with, shown the way users of regex 1.x saw them.
//!
//! A syntax error prints the pattern with the offending span underlined, then the reason:
//!
//! ```text
//! regex parse error:
//!     (
//!     ^
//! error: unclosed group
//! ```

use std::fmt::{self, Write as _};

/// A position in a pattern: byte offset, 1-based line, 1-based column (in characters).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    pub offset: usize,
    pub line: usize,
    pub column: usize,
}

/// A range of a pattern, `start` inclusive and `end` exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Span {
    pub start: Position,
    pub end: Position,
}

impl Span {
    pub const fn new(start: Position, end: Position) -> Self {
        Self { start, end }
    }

    pub const fn splat(at: Position) -> Self {
        Self { start: at, end: at }
    }

    pub const fn with_end(self, end: Position) -> Self {
        Self {
            start: self.start,
            end,
        }
    }

    const fn is_one_line(&self) -> bool {
        self.start.line == self.end.line
    }
}

/// Why a pattern is invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxErrorKind {
    CaptureLimitExceeded,
    ClassEscapeInvalid,
    ClassRangeInvalid,
    ClassRangeLiteral,
    ClassUnclosed,
    DecimalEmpty,
    DecimalInvalid,
    EscapeHexEmpty,
    EscapeHexInvalid,
    EscapeHexInvalidDigit,
    EscapeUnexpectedEof,
    EscapeUnrecognized,
    FlagDanglingNegation,
    FlagDuplicate { original: Span },
    FlagRepeatedNegation { original: Span },
    FlagUnexpectedEof,
    FlagUnrecognized,
    GroupNameDuplicate { original: Span },
    GroupNameEmpty,
    GroupNameInvalid,
    GroupNameUnexpectedEof,
    GroupUnclosed,
    GroupUnopened,
    NestLimitExceeded(u32),
    RepetitionCountInvalid,
    RepetitionCountDecimalEmpty,
    RepetitionCountUnclosed,
    RepetitionMissing,
    SpecialWordBoundaryUnclosed,
    SpecialWordBoundaryUnrecognized,
    SpecialWordOrRepetitionUnexpectedEof,
    UnicodeClassInvalid,
    UnsupportedBackreference,
    UnsupportedLookAround,
    // Found while translating the parsed pattern.
    UnicodeNotAllowed,
    InvalidUtf8,
    UnicodePropertyNotFound,
    UnicodePropertyValueNotFound,
}

impl SyntaxErrorKind {
    /// A second span the message points at (the first occurrence of a duplicate).
    const fn auxiliary_span(self) -> Option<Span> {
        match self {
            Self::FlagDuplicate { original }
            | Self::FlagRepeatedNegation { original }
            | Self::GroupNameDuplicate { original } => Some(original),
            _ => None,
        }
    }
}

impl fmt::Display for SyntaxErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::CaptureLimitExceeded => {
                return write!(
                    f,
                    "exceeded the maximum number of capturing groups ({})",
                    u32::MAX
                );
            }
            Self::NestLimitExceeded(limit) => {
                return write!(
                    f,
                    "exceed the maximum number of nested parentheses/brackets ({limit})"
                );
            }
            Self::ClassEscapeInvalid => "invalid escape sequence found in character class",
            Self::ClassRangeInvalid => {
                "invalid character class range, the start must be <= the end"
            }
            Self::ClassRangeLiteral => "invalid range boundary, must be a literal",
            Self::ClassUnclosed => "unclosed character class",
            Self::DecimalEmpty => "decimal literal empty",
            Self::DecimalInvalid => "decimal literal invalid",
            Self::EscapeHexEmpty => "hexadecimal literal empty",
            Self::EscapeHexInvalid => "hexadecimal literal is not a Unicode scalar value",
            Self::EscapeHexInvalidDigit => "invalid hexadecimal digit",
            Self::EscapeUnexpectedEof => {
                "incomplete escape sequence, reached end of pattern prematurely"
            }
            Self::EscapeUnrecognized => "unrecognized escape sequence",
            Self::FlagDanglingNegation => "dangling flag negation operator",
            Self::FlagDuplicate { .. } => "duplicate flag",
            Self::FlagRepeatedNegation { .. } => "flag negation operator repeated",
            Self::FlagUnexpectedEof => "expected flag but got end of regex",
            Self::FlagUnrecognized => "unrecognized flag",
            Self::GroupNameDuplicate { .. } => "duplicate capture group name",
            Self::GroupNameEmpty => "empty capture group name",
            Self::GroupNameInvalid => "invalid capture group character",
            Self::GroupNameUnexpectedEof => "unclosed capture group name",
            Self::GroupUnclosed => "unclosed group",
            Self::GroupUnopened => "unopened group",
            Self::RepetitionCountInvalid => {
                "invalid repetition count range, the start must be <= the end"
            }
            Self::RepetitionCountDecimalEmpty => "repetition quantifier expects a valid decimal",
            Self::RepetitionCountUnclosed => "unclosed counted repetition",
            Self::RepetitionMissing => "repetition operator missing expression",
            Self::SpecialWordBoundaryUnclosed => {
                "special word boundary assertion is either unclosed or contains an invalid character"
            }
            Self::SpecialWordBoundaryUnrecognized => {
                "unrecognized special word boundary assertion, valid choices are: start, end, \
                 start-half or end-half"
            }
            Self::SpecialWordOrRepetitionUnexpectedEof => {
                "found either the beginning of a special word boundary or a bounded repetition \
                 on a \\b with an opening brace, but no closing brace"
            }
            Self::UnicodeClassInvalid => "invalid Unicode character class",
            Self::UnsupportedBackreference => "backreferences are not supported",
            Self::UnsupportedLookAround => {
                "look-around, including look-ahead and look-behind, is not supported"
            }
            Self::UnicodeNotAllowed => "Unicode not allowed here",
            Self::InvalidUtf8 => "pattern can match invalid UTF-8",
            Self::UnicodePropertyNotFound => "Unicode property not found",
            Self::UnicodePropertyValueNotFound => "Unicode property value not found",
        };
        f.write_str(message)
    }
}

/// A syntax error at a span of a pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    pub kind: SyntaxErrorKind,
    pub span: Span,
}

/// Why [`crate::Regex::new`] (or a builder) rejected a pattern.
///
/// Its [`Display`](fmt::Display) is the text a user sees: for a syntax error, the pattern with
/// the problem underlined and the reason; for a pattern too large to compile, the limit.
#[derive(Clone, PartialEq, Eq)]
pub struct Error {
    repr: Repr,
}

#[derive(Clone, PartialEq, Eq)]
enum Repr {
    Syntax(String),
    TooBig(usize),
}

impl Error {
    #[must_use]
    pub fn syntax(pattern: &str, error: &SyntaxError) -> Self {
        Self {
            repr: Repr::Syntax(render(pattern, error)),
        }
    }

    #[must_use]
    pub const fn too_big(limit: usize) -> Self {
        Self {
            repr: Repr::TooBig(limit),
        }
    }

    /// The size limit the compiled pattern exceeded, when that is why it was rejected.
    #[must_use]
    pub const fn size_limit(&self) -> Option<usize> {
        match self.repr {
            Repr::TooBig(limit) => Some(limit),
            Repr::Syntax(_) => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repr {
            Repr::Syntax(text) => f.write_str(text),
            Repr::TooBig(limit) => write!(f, "Compiled regex exceeds size limit of {limit} bytes."),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repr {
            Repr::Syntax(text) => {
                let rule = "~".repeat(79);
                write!(f, "Syntax(\n{rule}\n{text}\n{rule}\n)")
            }
            Repr::TooBig(limit) => f.debug_tuple("CompiledTooBig").field(limit).finish(),
        }
    }
}

impl std::error::Error for Error {}

/// The pattern with `error`'s spans underlined, then the reason.
fn render(pattern: &str, error: &SyntaxError) -> String {
    let mut line_count = pattern.lines().count();
    if pattern.ends_with('\n') {
        line_count += 1;
    }
    let number_width = if line_count <= 1 {
        0
    } else {
        line_count.to_string().len()
    };
    let mut by_line: Vec<Vec<Span>> = vec![Vec::new(); line_count];
    let mut multi_line: Vec<Span> = Vec::new();
    for span in std::iter::once(error.span).chain(error.kind.auxiliary_span()) {
        if span.is_one_line() {
            let spans = &mut by_line[span.start.line - 1];
            spans.push(span);
            spans.sort();
        } else {
            multi_line.push(span);
            multi_line.sort();
        }
    }

    let mut notated = String::new();
    for (i, line) in pattern.lines().enumerate() {
        if number_width > 0 {
            let _ = write!(notated, "{:>number_width$}: ", i + 1);
        } else {
            notated.push_str("    ");
        }
        notated.push_str(line);
        notated.push('\n');
        if !by_line[i].is_empty() {
            let padding = if number_width == 0 {
                4
            } else {
                2 + number_width
            };
            let mut notes = " ".repeat(padding);
            let mut pos = 0;
            for span in &by_line[i] {
                while pos < span.start.column - 1 {
                    notes.push(' ');
                    pos += 1;
                }
                let carets = span.end.column.saturating_sub(span.start.column).max(1);
                notes.push_str(&"^".repeat(carets));
                pos += carets;
            }
            notated.push_str(&notes);
            notated.push('\n');
        }
    }

    let mut out = String::from("regex parse error:\n");
    if pattern.contains('\n') {
        let divider = "~".repeat(79);
        let _ = writeln!(out, "{divider}");
        out.push_str(&notated);
        let _ = writeln!(out, "{divider}");
        if !multi_line.is_empty() {
            let notes: Vec<String> = multi_line
                .iter()
                .map(|span| {
                    format!(
                        "on line {} (column {}) through line {} (column {})",
                        span.start.line,
                        span.start.column,
                        span.end.line,
                        span.end.column - 1
                    )
                })
                .collect();
            let _ = writeln!(out, "{}", notes.join("\n"));
        }
    } else {
        out.push_str(&notated);
    }
    let _ = write!(out, "error: {}", error.kind);
    out
}
