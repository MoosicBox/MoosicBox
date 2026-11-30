//! Why a log watch operation failed.

use std::backtrace::Backtrace;
use std::borrow::Cow;
use std::fmt;
use std::num::ParseIntError;
use std::str::Utf8Error;

/// Result of a log watch operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Which part of watching a log failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// A `--since` value was empty, malformed, negative, used an unknown unit, or reached out of
    /// range.
    Since,
    /// A profile name was invalid, or a profile operation did not apply to the saved profiles.
    Profile,
    /// The watch state file could not be read, parsed, encoded, or written.
    State,
    /// The terminal could not be set up, queried, drawn, read, or restored.
    Terminal,
    /// The watched log could not be opened or read, or held invalid UTF-8.
    Log,
    /// Input exceeded one of the watcher's budgets (title, filters, prompt, record, preload,
    /// state, or frame size).
    Budget,
}

/// Why a log watch operation failed.
///
/// Displays its own message; the alternate form (`{:#}`) appends each cause after `": "`, and
/// [`std::error::Error::source`] walks the same causes. Each error captures a [`Backtrace`] where
/// it is created, which is only resolved when `RUST_LIB_BACKTRACE` or `RUST_BACKTRACE` enables it.
#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    repr: Repr,
    backtrace: Backtrace,
}

#[derive(Debug)]
enum Repr {
    /// A message with no underlying cause.
    Message(Cow<'static, str>),
    /// A message saying what failed, caused by an underlying error.
    Context {
        message: Cow<'static, str>,
        cause: Cause,
    },
    /// An underlying error reported as itself.
    #[cfg(feature = "tui")]
    Cause(Cause),
}

/// An underlying error a log watch failure can come from.
#[derive(Debug)]
pub(crate) enum Cause {
    Io(std::io::Error),
    Integer(ParseIntError),
    Utf8(Utf8Error),
    #[cfg(feature = "persistence-json")]
    Json(serde_json::Error),
}

impl Cause {
    fn as_error(&self) -> &(dyn std::error::Error + 'static) {
        match self {
            Self::Io(error) => error,
            Self::Integer(error) => error,
            Self::Utf8(error) => error,
            #[cfg(feature = "persistence-json")]
            Self::Json(error) => error,
        }
    }
}

impl From<std::io::Error> for Cause {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ParseIntError> for Cause {
    fn from(error: ParseIntError) -> Self {
        Self::Integer(error)
    }
}

impl From<Utf8Error> for Cause {
    fn from(error: Utf8Error) -> Self {
        Self::Utf8(error)
    }
}

#[cfg(feature = "persistence-json")]
impl From<serde_json::Error> for Cause {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl Error {
    /// A failure described by `message` alone.
    pub(crate) fn new(kind: ErrorKind, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            kind,
            repr: Repr::Message(message.into()),
            backtrace: Backtrace::capture(),
        }
    }

    /// A failure reported as the underlying `cause` itself.
    #[cfg(feature = "tui")]
    pub(crate) fn from_cause(kind: ErrorKind, cause: impl Into<Cause>) -> Self {
        Self {
            kind,
            repr: Repr::Cause(cause.into()),
            backtrace: Backtrace::capture(),
        }
    }

    /// Which part of watching a log failed.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// Where this error was created; captured only when `RUST_LIB_BACKTRACE` or
    /// `RUST_BACKTRACE` enables it (see [`Backtrace::capture`]).
    #[must_use]
    pub const fn backtrace(&self) -> &Backtrace {
        &self.backtrace
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repr {
            Repr::Message(message) | Repr::Context { message, .. } => f.write_str(message)?,
            #[cfg(feature = "tui")]
            Repr::Cause(cause) => write!(f, "{}", cause.as_error())?,
        }
        if f.alternate() {
            let mut next = std::error::Error::source(self);
            while let Some(cause) = next {
                write!(f, ": {cause}")?;
                next = cause.source();
            }
        }
        Ok(())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.repr {
            Repr::Message(_) => None,
            Repr::Context { cause, .. } => Some(cause.as_error()),
            #[cfg(feature = "tui")]
            Repr::Cause(cause) => cause.as_error().source(),
        }
    }
}

/// Turns an underlying error into a log watch [`Error`] that says what failed.
pub(crate) trait Because<T> {
    /// On failure, reports `message()` as a `kind` error caused by the underlying error.
    fn because<M: Into<Cow<'static, str>>>(
        self,
        kind: ErrorKind,
        message: impl FnOnce() -> M,
    ) -> Result<T>;
}

impl<T, E: Into<Cause>> Because<T> for std::result::Result<T, E> {
    fn because<M: Into<Cow<'static, str>>>(
        self,
        kind: ErrorKind,
        message: impl FnOnce() -> M,
    ) -> Result<T> {
        self.map_err(|cause| Error {
            kind,
            repr: Repr::Context {
                message: message().into(),
                cause: cause.into(),
            },
            backtrace: Backtrace::capture(),
        })
    }
}
