//! DLNA streaming headers (spec/audio-pipeline D15).
//!
//! UPnP/DLNA renderers seek by time with the `TimeSeekRange.dlna.org` request header and
//! learn what a resource supports from `contentFeatures.dlna.org`. A time seek here is the
//! same as the `seek` query parameter: the response starts at that time in the requested
//! format, about one decoded block after the request.

use std::time::Duration;

use moosicbox_audio_pipeline::models::TranscodeTier;
use thiserror::Error;

/// The request and response header carrying a time range.
pub const TIME_SEEK_RANGE: &str = "TimeSeekRange.dlna.org";
/// The request header asking for `contentFeatures.dlna.org`.
pub const GET_CONTENT_FEATURES: &str = "getcontentFeatures.dlna.org";
/// The response header describing what a resource supports.
pub const CONTENT_FEATURES: &str = "contentFeatures.dlna.org";
/// The request and response header naming the transfer mode.
pub const TRANSFER_MODE: &str = "transferMode.dlna.org";

/// DLNA flags: streaming transfer mode, background transfer mode, connection stalling,
/// and DLNA 1.5 (bits 24, 22, 21, 20).
const FLAGS: &str = "01700000000000000000000000000000";

/// Why a `TimeSeekRange.dlna.org` value could not be read.
#[derive(Debug, Error)]
pub enum TimeSeekRangeError {
    /// Not an `npt=` range.
    #[error("Not an npt time range: {0}")]
    NotNpt(String),
    /// A time could not be parsed.
    #[error("Invalid npt time: {0}")]
    Time(String),
    /// The range ends before it starts.
    #[error("The time range ends before it starts: {0}")]
    Backwards(String),
}

/// A requested time range: from `start`, to `end` if given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeSeekRange {
    /// Where to start.
    pub start: Duration,
    /// Where to stop, if given.
    pub end: Option<Duration>,
}

/// Parses an npt time: seconds (`1.5`) or clock time (`00:00:01.500`, `1:02:03`).
#[must_use]
pub fn parse_npt_time(value: &str) -> Option<Duration> {
    let value = value.trim();
    let seconds = if value.contains(':') {
        let mut parts = value.rsplitn(3, ':');
        let seconds: f64 = parts.next()?.parse().ok()?;
        let minutes: u32 = parts.next()?.parse().ok()?;
        let hours: u32 = parts.next().map_or(Some(0), |hours| hours.parse().ok())?;
        if !(0.0..60.0).contains(&seconds) || minutes >= 60 {
            return None;
        }
        f64::from(hours.checked_mul(3_600)?.checked_add(minutes * 60)?) + seconds
    } else {
        value.parse().ok()?
    };
    Duration::try_from_secs_f64(seconds).ok()
}

/// Formats a time as npt clock time (`h:mm:ss.sss`).
#[must_use]
pub fn format_npt_time(time: Duration) -> String {
    let millis = time.as_millis();
    let (hours, rest) = (millis / 3_600_000, millis % 3_600_000);
    let (minutes, rest) = (rest / 60_000, rest % 60_000);
    format!(
        "{hours}:{minutes:02}:{:02}.{:03}",
        rest / 1_000,
        rest % 1_000
    )
}

/// Parses a `TimeSeekRange.dlna.org` request value (`npt=<start>-[<end>]`).
///
/// # Errors
///
/// * If the value is not an npt range, a time is malformed, or the end precedes the start
pub fn parse_time_seek_range(value: &str) -> Result<TimeSeekRange, TimeSeekRangeError> {
    let range = value
        .trim()
        .strip_prefix("npt=")
        .ok_or_else(|| TimeSeekRangeError::NotNpt(value.to_string()))?;
    let (start, end) = range
        .split_once('-')
        .ok_or_else(|| TimeSeekRangeError::NotNpt(value.to_string()))?;
    let time =
        |text: &str| parse_npt_time(text).ok_or_else(|| TimeSeekRangeError::Time(text.to_string()));
    let start = time(start)?;
    let end = if end.trim().is_empty() {
        None
    } else {
        Some(time(end)?)
    };
    if end.is_some_and(|end| end < start) {
        return Err(TimeSeekRangeError::Backwards(value.to_string()));
    }
    Ok(TimeSeekRange { start, end })
}

/// The `TimeSeekRange.dlna.org` response value for a response starting at `start`.
#[must_use]
pub fn time_seek_range_response(start: Duration, duration: Option<Duration>) -> String {
    duration.map_or_else(
        || format!("npt={}-/*", format_npt_time(start)),
        |duration| {
            format!(
                "npt={}-{}/{}",
                format_npt_time(start),
                format_npt_time(duration),
                format_npt_time(duration)
            )
        },
    )
}

/// The `contentFeatures.dlna.org` value for a response produced by `tier`, optionally
/// naming its DLNA media profile (`MP3`, `LPCM`).
///
/// Every response supports time seek. Byte seek is advertised only when the response
/// is byte addressable (passthrough or a fixed-layout transcode); a transcode is marked
/// converted.
#[must_use]
pub fn content_features(tier: TranscodeTier, profile: Option<&str>) -> String {
    let byte_seek = matches!(
        tier,
        TranscodeTier::Passthrough | TranscodeTier::RangeAddressable
    );
    let converted = tier != TranscodeTier::Passthrough;
    format!(
        "{}DLNA.ORG_OP={}{};DLNA.ORG_CI={};DLNA.ORG_FLAGS={FLAGS}",
        profile.map_or_else(String::new, |profile| format!("DLNA.ORG_PN={profile};")),
        1,
        u8::from(byte_seek),
        u8::from(converted),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npt_times_parse_in_seconds_and_clock_time() {
        let ms = Duration::from_millis;
        assert_eq!(parse_npt_time("1.5"), Some(ms(1_500)));
        assert_eq!(parse_npt_time("00:00:01.500"), Some(ms(1_500)));
        assert_eq!(parse_npt_time("1:02:03"), Some(ms(3_723_000)));
        assert_eq!(parse_npt_time("02:03.25"), Some(ms(123_250)));
        for invalid in [
            "",
            "abc",
            "-1",
            "0:60:00",
            "0:00:60",
            "1:2:3:4",
            "4294967295:00:00",
        ] {
            assert_eq!(parse_npt_time(invalid), None, "{invalid}");
        }
        assert_eq!(format_npt_time(ms(3_723_045)), "1:02:03.045");
        assert_eq!(format_npt_time(ms(1_500)), "0:00:01.500");
    }

    #[test]
    fn time_seek_ranges() {
        let ms = Duration::from_millis;
        assert_eq!(
            parse_time_seek_range("npt=1.5-").unwrap(),
            TimeSeekRange {
                start: ms(1_500),
                end: None
            }
        );
        assert_eq!(
            parse_time_seek_range("npt=00:00:01.500-00:01:00").unwrap(),
            TimeSeekRange {
                start: ms(1_500),
                end: Some(ms(60_000))
            }
        );
        for invalid in ["1.5-", "npt=1.5", "npt=x-", "npt=10-5"] {
            assert!(parse_time_seek_range(invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            time_seek_range_response(ms(1_500), Some(ms(2_000))),
            "npt=0:00:01.500-0:00:02.000/0:00:02.000"
        );
        assert_eq!(
            time_seek_range_response(ms(1_500), None),
            "npt=0:00:01.500-/*"
        );
    }

    #[test]
    fn content_features_match_the_tier() {
        assert_eq!(
            content_features(TranscodeTier::TimeSeek, None),
            format!("DLNA.ORG_OP=10;DLNA.ORG_CI=1;DLNA.ORG_FLAGS={FLAGS}")
        );
        assert_eq!(
            content_features(TranscodeTier::RangeAddressable, Some("MP3")),
            format!("DLNA.ORG_PN=MP3;DLNA.ORG_OP=11;DLNA.ORG_CI=1;DLNA.ORG_FLAGS={FLAGS}")
        );
        assert_eq!(
            content_features(TranscodeTier::Passthrough, None),
            format!("DLNA.ORG_OP=11;DLNA.ORG_CI=0;DLNA.ORG_FLAGS={FLAGS}")
        );
    }
}
