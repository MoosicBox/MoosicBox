//! Levels of importance and the filters that admit them.

use std::fmt;
use std::str::FromStr;

/// How important an event or span is.
///
/// Ordered by verbosity: `TRACE > DEBUG > INFO > WARN > ERROR`, so a [`LevelFilter`] admits
/// every level at or below it.
///
/// The constants cover every level, so a `match` on them is exhaustive.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Level(Verbosity);

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
enum Verbosity {
    Error = 1,
    Warn,
    Info,
    Debug,
    Trace,
}

impl Level {
    /// Something failed.
    pub const ERROR: Self = Self(Verbosity::Error);
    /// Something may need attention.
    pub const WARN: Self = Self(Verbosity::Warn);
    /// Normal operation worth recording.
    pub const INFO: Self = Self(Verbosity::Info);
    /// Detail for diagnosing problems.
    pub const DEBUG: Self = Self(Verbosity::Debug);
    /// Very verbose detail.
    pub const TRACE: Self = Self(Verbosity::Trace);

    /// Every level, least verbose first.
    pub const ALL: [Self; 5] = [
        Self::ERROR,
        Self::WARN,
        Self::INFO,
        Self::DEBUG,
        Self::TRACE,
    ];

    /// The level's name in capitals (`"INFO"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self.0 {
            Verbosity::Error => "ERROR",
            Verbosity::Warn => "WARN",
            Verbosity::Info => "INFO",
            Verbosity::Debug => "DEBUG",
            Verbosity::Trace => "TRACE",
        }
    }

    /// 1 (`ERROR`) to 5 (`TRACE`).
    #[must_use]
    pub const fn verbosity(self) -> u8 {
        self.0 as u8
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl fmt::Debug for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for Level {
    type Err = ParseLevelError;

    /// A name in any case (`"warn"`, `"INFO"`) or a number from 1 (`ERROR`) to 5 (`TRACE`).
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse::<usize>().map_or_else(
            |_| {
                Self::ALL
                    .into_iter()
                    .find(|level| text.eq_ignore_ascii_case(level.as_str()))
                    .ok_or(ParseLevelError)
            },
            |number| {
                Self::ALL
                    .get(number.wrapping_sub(1))
                    .copied()
                    .ok_or(ParseLevelError)
            },
        )
    }
}

/// Text that names no [`Level`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseLevelError;

impl fmt::Display for ParseLevelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(
            "error parsing level: expected one of \"error\", \"warn\", \"info\", \"debug\", \
             \"trace\", or a number 1-5",
        )
    }
}

impl std::error::Error for ParseLevelError {}

/// The most verbose level admitted, or [`OFF`](Self::OFF) for none.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LevelFilter(u8);

impl LevelFilter {
    /// Admits nothing.
    pub const OFF: Self = Self(0);
    /// Admits [`Level::ERROR`].
    pub const ERROR: Self = Self::from_level(Level::ERROR);
    /// Admits [`Level::WARN`] and below.
    pub const WARN: Self = Self::from_level(Level::WARN);
    /// Admits [`Level::INFO`] and below.
    pub const INFO: Self = Self::from_level(Level::INFO);
    /// Admits [`Level::DEBUG`] and below.
    pub const DEBUG: Self = Self::from_level(Level::DEBUG);
    /// Admits every level.
    pub const TRACE: Self = Self::from_level(Level::TRACE);

    /// The filter admitting `level` and everything less verbose.
    #[must_use]
    pub const fn from_level(level: Level) -> Self {
        Self(level.verbosity())
    }

    /// The most verbose level admitted, or `None` for [`OFF`](Self::OFF).
    #[must_use]
    pub const fn into_level(self) -> Option<Level> {
        match self.0 {
            0 => None,
            1 => Some(Level::ERROR),
            2 => Some(Level::WARN),
            3 => Some(Level::INFO),
            4 => Some(Level::DEBUG),
            _ => Some(Level::TRACE),
        }
    }

    /// Whether `level` passes.
    #[must_use]
    #[inline]
    pub const fn admits(self, level: Level) -> bool {
        level.verbosity() <= self.0
    }

    /// 0 (`OFF`) to 5 (`TRACE`).
    #[must_use]
    pub const fn verbosity(self) -> u8 {
        self.0
    }

    /// The filter with this verbosity; anything above 5 is `TRACE`.
    #[must_use]
    pub const fn from_verbosity(verbosity: u8) -> Self {
        if verbosity > Level::TRACE.verbosity() {
            Self::TRACE
        } else {
            Self(verbosity)
        }
    }

    const fn name(self) -> &'static str {
        match self.into_level() {
            None => "off",
            Some(Level::ERROR) => "error",
            Some(Level::WARN) => "warn",
            Some(Level::INFO) => "info",
            Some(Level::DEBUG) => "debug",
            Some(_) => "trace",
        }
    }
}

impl From<Level> for LevelFilter {
    fn from(level: Level) -> Self {
        Self::from_level(level)
    }
}

impl fmt::Display for LevelFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.name())
    }
}

impl fmt::Debug for LevelFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.into_level() {
            None => f.pad("LevelFilter::OFF"),
            Some(level) => write!(f, "LevelFilter::{level}"),
        }
    }
}

impl FromStr for LevelFilter {
    type Err = ParseLevelFilterError;

    /// A name in any case (`"off"`, `"Warn"`), a number from 0 (`OFF`) to 5 (`TRACE`), or the
    /// empty string, which means `ERROR`.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if let Ok(number) = text.parse::<usize>() {
            return u8::try_from(number)
                .ok()
                .filter(|&number| number <= Level::TRACE.verbosity())
                .map(Self)
                .ok_or(ParseLevelFilterError);
        }
        if text.is_empty() {
            return Ok(Self::ERROR);
        }
        [
            Self::OFF,
            Self::ERROR,
            Self::WARN,
            Self::INFO,
            Self::DEBUG,
            Self::TRACE,
        ]
        .into_iter()
        .find(|filter| text.eq_ignore_ascii_case(filter.name()))
        .ok_or(ParseLevelFilterError)
    }
}

/// Text that names no [`LevelFilter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseLevelFilterError;

impl fmt::Display for ParseLevelFilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(
            "error parsing level filter: expected one of \"off\", \"error\", \"warn\", \"info\", \
             \"debug\", \"trace\", or a number 0-5",
        )
    }
}

impl std::error::Error for ParseLevelFilterError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_order_by_verbosity() {
        assert!(Level::TRACE > Level::DEBUG && Level::WARN > Level::ERROR);
        assert!(LevelFilter::INFO.admits(Level::WARN));
        assert!(!LevelFilter::INFO.admits(Level::DEBUG));
        assert!(!LevelFilter::OFF.admits(Level::ERROR));
        assert_eq!(LevelFilter::from_verbosity(9), LevelFilter::TRACE);
    }

    #[test]
    fn parsing_matches_the_names_and_numbers() {
        assert_eq!("Warn".parse(), Ok(Level::WARN));
        assert_eq!("5".parse(), Ok(Level::TRACE));
        assert_eq!("0".parse::<Level>(), Err(ParseLevelError));
        assert_eq!("".parse(), Ok(LevelFilter::ERROR));
        assert_eq!("0".parse(), Ok(LevelFilter::OFF));
        assert_eq!("+3".parse(), Ok(LevelFilter::INFO));
        assert_eq!("OFF".parse(), Ok(LevelFilter::OFF));
        assert_eq!("6".parse::<LevelFilter>(), Err(ParseLevelFilterError));
        assert_eq!(Level::INFO.to_string(), "INFO");
        assert_eq!(LevelFilter::DEBUG.to_string(), "debug");
    }
}
