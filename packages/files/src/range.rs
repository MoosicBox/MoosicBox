//! Byte range parsing for HTTP partial content requests.
//!
//! Supports parsing RFC 7233 byte range specifications (e.g., "0-1023", "-100", "500-") for
//! streaming media with partial content support. Used primarily for HTTP Range header processing.

#![allow(clippy::module_name_repetitions)]

use thiserror::Error;

/// Represents a byte range with optional start and end positions.
#[derive(Debug, Clone)]
pub struct Range {
    /// Starting byte position (inclusive)
    pub start: Option<usize>,
    /// Ending byte position (inclusive)
    pub end: Option<usize>,
}

/// Errors that can occur when parsing byte range specifications.
#[derive(Debug, Error)]
pub enum ParseRangesError {
    /// Failed to parse a range value as a number
    #[error("Could not parse range value: {0}")]
    Parse(String),
    /// Range specification has too few values (expected 2)
    #[error("Too few range values: {0}")]
    TooFewValues(String),
    /// Range specification has too many values (expected 2)
    #[error("Too many range values: {0}")]
    TooManyValues(String),
}

/// Parses a single byte range specification (e.g., "0-1023" or "-100" or "500-").
///
/// # Errors
///
/// * `ParseRangesError::Parse` - If fails to parse a `usize`
/// * `ParseRangesError::TooFewValues` - If too few values in the range
/// * `ParseRangesError::TooManyValues` - If too many values in the range
pub fn parse_range(range: &str) -> std::result::Result<Range, ParseRangesError> {
    let ends = range
        .split('-')
        .map(|id| {
            if id.is_empty() {
                Ok(None)
            } else {
                Some(
                    id.parse::<usize>()
                        .map_err(|_| ParseRangesError::Parse(id.into())),
                )
                .transpose()
            }
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;

    match ends.len() {
        2 => Ok(Range {
            start: ends[0],
            end: ends[1],
        }),
        0 | 1 => Err(ParseRangesError::TooFewValues(range.to_string())),
        _ => Err(ParseRangesError::TooManyValues(range.to_string())),
    }
}

/// Parses multiple comma-separated byte range specifications (e.g., "0-1023,2048-4095").
///
/// # Errors
///
/// * `ParseRangesError::Parse` - If fails to parse a `usize`
/// * `ParseRangesError::TooFewValues` - If too few values in any range
/// * `ParseRangesError::TooManyValues` - If too many values in any range
pub fn parse_ranges(ranges: &str) -> std::result::Result<Vec<Range>, ParseRangesError> {
    ranges.split(',').map(parse_range).collect()
}

/// One range of an HTTP `Range: bytes=...` header (RFC 9110 §14.1.2), before it is
/// resolved against the representation's length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// `first-last`: both inclusive.
    FromTo {
        /// The first byte.
        first: u64,
        /// The last byte (inclusive).
        last: u64,
    },
    /// `first-`: from `first` to the end.
    From {
        /// The first byte.
        first: u64,
    },
    /// `-len`: the last `len` bytes.
    Suffix {
        /// How many bytes from the end.
        len: u64,
    },
}

/// A satisfiable byte range: `start..end`, end exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedRange {
    /// The first byte.
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
}

impl ResolvedRange {
    /// The number of bytes in the range.
    #[must_use]
    pub const fn len(&self) -> u64 {
        self.end - self.start
    }

    /// Whether the range is empty (never, for a resolved range).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.end == self.start
    }

    /// The `Content-Range` value for this range of a `total`-byte representation.
    #[must_use]
    pub fn content_range(&self, total: u64) -> String {
        format!("bytes {}-{}/{total}", self.start, self.end - 1)
    }
}

impl ByteRange {
    /// Resolves the range against a representation of `len` bytes; `None` when it is not
    /// satisfiable (it starts at or past the end, or asks for zero bytes).
    #[must_use]
    pub fn resolve(&self, len: u64) -> Option<ResolvedRange> {
        let (start, end) = match *self {
            Self::FromTo { first, last } => (first, last.saturating_add(1).min(len)),
            Self::From { first } => (first, len),
            Self::Suffix { len: suffix } => (len.saturating_sub(suffix), len),
        };
        (start < end).then_some(ResolvedRange { start, end })
    }
}

/// Parses a `Range` header value (`bytes=0-499`, `bytes=500-`, `bytes=-500`, or several,
/// comma separated).
///
/// # Errors
///
/// * If the unit is not `bytes`, a range is malformed, or a range's last byte is before its
///   first (the header must then be ignored, per RFC 9110)
pub fn parse_range_header(value: &str) -> std::result::Result<Vec<ByteRange>, ParseRangesError> {
    let ranges = value
        .trim()
        .strip_prefix("bytes=")
        .ok_or_else(|| ParseRangesError::Parse(value.to_string()))?;
    ranges
        .split(',')
        .map(|range| {
            let range = range.trim();
            let (first, last) = range
                .split_once('-')
                .ok_or_else(|| ParseRangesError::TooFewValues(range.to_string()))?;
            let number = |text: &str| {
                text.parse::<u64>()
                    .map_err(|_| ParseRangesError::Parse(range.to_string()))
            };
            match (first.is_empty(), last.is_empty()) {
                (false, false) => {
                    let (first, last) = (number(first)?, number(last)?);
                    if last < first {
                        return Err(ParseRangesError::Parse(range.to_string()));
                    }
                    Ok(ByteRange::FromTo { first, last })
                }
                (false, true) => Ok(ByteRange::From {
                    first: number(first)?,
                }),
                (true, false) => Ok(ByteRange::Suffix { len: number(last)? }),
                (true, true) => Err(ParseRangesError::TooFewValues(range.to_string())),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn test_parse_range_with_both_bounds() {
        let range = parse_range("100-200").unwrap();
        assert_eq!(range.start, Some(100));
        assert_eq!(range.end, Some(200));
    }

    #[test_log::test]
    fn test_parse_range_with_start_only() {
        let range = parse_range("500-").unwrap();
        assert_eq!(range.start, Some(500));
        assert_eq!(range.end, None);
    }

    #[test_log::test]
    fn test_parse_range_with_end_only() {
        let range = parse_range("-1023").unwrap();
        assert_eq!(range.start, None);
        assert_eq!(range.end, Some(1023));
    }

    #[test_log::test]
    fn test_parse_range_zero_values() {
        let range = parse_range("0-0").unwrap();
        assert_eq!(range.start, Some(0));
        assert_eq!(range.end, Some(0));

        let range = parse_range("0-100").unwrap();
        assert_eq!(range.start, Some(0));
        assert_eq!(range.end, Some(100));
    }

    #[test_log::test]
    fn test_parse_range_invalid_number() {
        let result = parse_range("abc-123");
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ParseRangesError::Parse(_)));
    }

    #[test_log::test]
    fn test_parse_range_too_few_values() {
        let result = parse_range("100");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseRangesError::TooFewValues(_)
        ));
    }

    #[test_log::test]
    fn test_parse_range_too_many_values() {
        let result = parse_range("100-200-300");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseRangesError::TooManyValues(_)
        ));
    }

    #[test_log::test]
    fn test_parse_range_empty_string() {
        let result = parse_range("");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseRangesError::TooFewValues(_)
        ));
    }

    #[test_log::test]
    fn test_parse_ranges_multiple_ranges() {
        let ranges = parse_ranges("0-100,200-300,400-").unwrap();
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0].start, Some(0));
        assert_eq!(ranges[0].end, Some(100));
        assert_eq!(ranges[1].start, Some(200));
        assert_eq!(ranges[1].end, Some(300));
        assert_eq!(ranges[2].start, Some(400));
        assert_eq!(ranges[2].end, None);
    }

    #[test_log::test]
    fn test_parse_ranges_single_range() {
        let ranges = parse_ranges("0-1023").unwrap();
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].start, Some(0));
        assert_eq!(ranges[0].end, Some(1023));
    }

    #[test_log::test]
    fn test_parse_ranges_with_invalid_range() {
        let result = parse_ranges("0-100,invalid,200-300");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_ranges_empty_string() {
        let ranges = parse_ranges("").unwrap_err();
        assert!(matches!(ranges, ParseRangesError::TooFewValues(_)));
    }

    #[test_log::test]
    fn test_parse_range_large_values() {
        let range = parse_range("1000000-9999999").unwrap();
        assert_eq!(range.start, Some(1_000_000));
        assert_eq!(range.end, Some(9_999_999));
    }

    #[test_log::test]
    fn test_parse_range_open_range() {
        // An open range "-" (no start, no end) is valid per the parser logic
        // though semantically unusual for HTTP byte ranges
        let range = parse_range("-").unwrap();
        assert_eq!(range.start, None);
        assert_eq!(range.end, None);
    }

    #[test_log::test]
    fn test_parse_range_whitespace_in_numbers() {
        // Whitespace in numbers should fail parsing
        let result = parse_range(" 100-200");
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ParseRangesError::Parse(_)));

        let result = parse_range("100- 200");
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ParseRangesError::Parse(_)));
    }

    #[test_log::test]
    fn test_parse_ranges_empty_segments() {
        // Empty segments between commas should produce TooFewValues errors
        let result = parse_ranges("0-100,,200-300");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseRangesError::TooFewValues(_)
        ));
    }

    #[test_log::test]
    fn test_parse_range_negative_looking_number() {
        // "-100-200" splits as ["", "100", "200"] which has 3 elements (too many)
        let result = parse_range("-100-200");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ParseRangesError::TooManyValues(_)
        ));
    }

    #[test]
    fn http_ranges_resolve_per_rfc_9110() {
        let resolve = |header: &str, len: u64| {
            parse_range_header(header).unwrap()[0]
                .resolve(len)
                .map(|range| (range.start, range.end))
        };
        // Inclusive ends (K3).
        assert_eq!(resolve("bytes=0-9", 100), Some((0, 10)));
        assert_eq!(resolve("bytes=0-0", 100), Some((0, 1)));
        assert_eq!(resolve("bytes=10-19", 100), Some((10, 20)));
        // Open ended and suffix ranges (K3).
        assert_eq!(resolve("bytes=90-", 100), Some((90, 100)));
        assert_eq!(resolve("bytes=-5", 100), Some((95, 100)));
        assert_eq!(resolve("bytes=-500", 100), Some((0, 100)));
        // A last byte past the end is clamped; a first byte past the end is unsatisfiable.
        assert_eq!(resolve("bytes=50-1000", 100), Some((50, 100)));
        assert_eq!(resolve("bytes=100-", 100), None);
        assert_eq!(resolve("bytes=-0", 100), None);
        assert_eq!(
            parse_range_header("bytes=0-1, 5-6").unwrap(),
            vec![
                ByteRange::FromTo { first: 0, last: 1 },
                ByteRange::FromTo { first: 5, last: 6 }
            ]
        );
        assert_eq!(
            parse_range_header("bytes=0-9").unwrap()[0]
                .resolve(100)
                .unwrap()
                .content_range(100),
            "bytes 0-9/100"
        );
        for invalid in [
            "0-9",
            "items=0-9",
            "bytes=9-0",
            "bytes=-",
            "bytes=a-b",
            "bytes=5",
        ] {
            assert!(parse_range_header(invalid).is_err(), "{invalid}");
        }
    }
}
