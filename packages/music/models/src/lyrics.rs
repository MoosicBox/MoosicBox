//! Song lyrics, plain or time-synced.
//!
//! Lyrics come from a track's tags, an `.lrc` file next to it, or a music
//! service. [`Lyrics::parse`] reads either plain text or the LRC format, where
//! each line starts with the time it's sung:
//!
//! ```text
//! [ti:Song title]
//! [00:12.30]First line
//! [00:15.80]Second line
//! ```

use serde::{Deserialize, Serialize};

/// Where a track's lyrics came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum LyricsSource {
    /// The audio file's own tags (an ID3 `USLT` frame, a `LYRICS` comment, ...).
    Embedded,
    /// An `.lrc` file next to the audio file.
    File,
    /// A music service.
    Service {
        /// The service's name.
        name: String,
    },
}

/// One line of lyrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LyricsLine {
    /// When the line starts, in seconds from the start of the track. Only
    /// synced lyrics have times.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<f64>,
    /// The line's words. Blank lines separate verses.
    pub text: String,
}

/// A track's lyrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Lyrics {
    /// Where the lyrics came from.
    pub source: LyricsSource,
    /// Whether every line has the time it's sung, in order.
    pub synced: bool,
    /// The lines, in the order they're sung.
    pub lines: Vec<LyricsLine>,
}

impl Lyrics {
    /// Reads lyrics from `text`, plain or in the LRC format.
    ///
    /// Text with timed lines (`[mm:ss.xx]words`) is read as synced lyrics:
    /// its timed lines sorted by time, a line with several times repeated at
    /// each, the `[offset:...]` tag applied, and word times (`<mm:ss.xx>`)
    /// and other tags dropped. Anything else is read as plain lyrics, one
    /// line per line.
    ///
    /// Returns `None` when `text` has no words.
    #[must_use]
    pub fn parse(text: &str, source: LyricsSource) -> Option<Self> {
        let text = text.trim_start_matches('\u{feff}');
        let lines = parse_lrc(text).map_or_else(
            || {
                // Plain lyrics can still start with LRC tags about the song
                let lines = text
                    .lines()
                    .map(str::trim)
                    .filter(|line| !is_lrc_id_tag_line(line))
                    .map(|line| LyricsLine {
                        time: None,
                        text: line.to_string(),
                    });
                trim_blank_lines(lines.collect())
            },
            trim_blank_lines,
        );

        if lines.iter().all(|line| line.text.is_empty()) {
            return None;
        }

        Some(Self {
            source,
            synced: lines.iter().all(|line| line.time.is_some()),
            lines,
        })
    }

    /// The index of the line being sung `seconds` into the track: the last
    /// line that started by then.
    ///
    /// Returns `None` for plain lyrics, and before the first line starts.
    #[must_use]
    pub fn line_at(&self, seconds: f64) -> Option<usize> {
        if !self.synced {
            return None;
        }
        self.lines
            .partition_point(|line| line.time.is_some_and(|time| time <= seconds))
            .checked_sub(1)
    }
}

/// Drops blank lines from the start and end of `lines`, and runs of blank
/// lines down to one.
fn trim_blank_lines(lines: Vec<LyricsLine>) -> Vec<LyricsLine> {
    let mut trimmed: Vec<LyricsLine> = Vec::with_capacity(lines.len());
    for line in lines {
        let blank = line.text.is_empty();
        let after_blank = trimmed.last().is_none_or(|last| last.text.is_empty());
        if blank && after_blank {
            continue;
        }
        trimmed.push(line);
    }
    while trimmed.last().is_some_and(|line| line.text.is_empty()) {
        trimmed.pop();
    }
    trimmed
}

/// The LRC format's tags for details about the song and the file.
const LRC_ID_TAGS: &[&str] = &[
    "ar", "al", "ti", "au", "by", "re", "tool", "ve", "length", "lang", "offset", "#",
];

/// Whether `tag`, without its brackets, is one of the LRC format's tags for
/// details about the song and the file, like `ar:Someone`.
fn is_lrc_id_tag(tag: &str) -> bool {
    tag.split_once(':')
        .is_some_and(|(key, _)| LRC_ID_TAGS.contains(&key.trim().to_ascii_lowercase().as_str()))
}

/// Whether `line` holds nothing but LRC tags for details about the song and
/// the file.
fn is_lrc_id_tag_line(line: &str) -> bool {
    let mut rest = line.trim();
    if !rest.starts_with('[') {
        return false;
    }
    while let Some(tag) = rest.strip_prefix('[') {
        let Some((tag, after)) = tag.split_once(']') else {
            return false;
        };
        if !is_lrc_id_tag(tag) {
            return false;
        }
        rest = after.trim_start();
    }
    rest.is_empty()
}

/// Reads LRC text's timed lines, sorted by time.
///
/// Returns `None` when `text` isn't synced LRC: no line has a time.
fn parse_lrc(text: &str) -> Option<Vec<LyricsLine>> {
    let mut offset = 0.0;
    let mut lines = Vec::new();

    for line in text.lines() {
        let mut rest = line.trim();
        let mut times = Vec::new();

        while let Some(tag) = rest.strip_prefix('[') {
            let Some((tag, after)) = tag.split_once(']') else {
                break;
            };
            if let Some(time) = parse_time(tag) {
                times.push(time);
            } else if is_lrc_id_tag(tag)
                && let Some((key, value)) = tag.split_once(':')
            {
                // Positive offsets make lines come sooner, in milliseconds
                if key.trim().eq_ignore_ascii_case("offset")
                    && let Ok(millis) = value.trim().parse::<f64>()
                {
                    offset = millis / 1000.0;
                }
            } else {
                // Not a tag: the line's words start with a bracket
                break;
            }
            rest = after.trim_start();
        }

        if times.is_empty() {
            continue;
        }

        let words = strip_word_times(rest);
        for time in times {
            lines.push(LyricsLine {
                time: Some(time),
                text: words.clone(),
            });
        }
    }

    if lines.is_empty() {
        return None;
    }

    for line in &mut lines {
        line.time = line.time.map(|time| (time - offset).max(0.0));
    }
    // A stable sort keeps lines sung at the same time in the file's order
    lines.sort_by(|a, b| a.time.unwrap_or(0.0).total_cmp(&b.time.unwrap_or(0.0)));

    Some(lines)
}

/// Reads an LRC time, `mm:ss`, `mm:ss.xx` or `mm:ss:xx`, in seconds.
fn parse_time(tag: &str) -> Option<f64> {
    let (minutes, seconds) = tag.split_once(':')?;
    if minutes.is_empty() || !minutes.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (seconds, fraction) = seconds
        .split_once(['.', ':'])
        .map_or((seconds, None), |(seconds, fraction)| {
            (seconds, Some(fraction))
        });
    if seconds.is_empty() || !seconds.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let fraction = match fraction {
        Some(fraction) if !fraction.bytes().all(|b| b.is_ascii_digit()) => return None,
        Some(fraction) if !fraction.is_empty() => format!("0.{fraction}").parse::<f64>().ok()?,
        _ => 0.0,
    };

    let minutes = minutes.parse::<f64>().ok()?;
    let seconds = seconds.parse::<f64>().ok()? + fraction;

    Some(minutes.mul_add(60.0, seconds))
}

/// Drops the word times (`<mm:ss.xx>`) of enhanced LRC from a line.
fn strip_word_times(line: &str) -> String {
    let mut words = String::with_capacity(line.len());
    let mut rest = line;

    while let Some(start) = rest.find('<') {
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start + 1..start + end];
        words.push_str(&rest[..start]);
        if parse_time(tag).is_none() {
            words.push_str(&rest[start..=start + end]);
        }
        rest = &rest[start + end + 1..];
    }
    words.push_str(rest);

    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn line(time: Option<f64>, text: &str) -> LyricsLine {
        LyricsLine {
            time,
            text: text.to_string(),
        }
    }

    fn parse(text: &str) -> Option<Lyrics> {
        Lyrics::parse(text, LyricsSource::Embedded)
    }

    #[test_log::test]
    fn reads_timed_lines_in_order() {
        let lyrics = parse(
            "[ti:A song]\n[ar:Someone]\n\n[00:12.30]First line\n[00:15.8]Second line\n[01:02]Third\n",
        )
        .unwrap();

        assert!(lyrics.synced);
        assert_eq!(
            lyrics.lines,
            vec![
                line(Some(12.3), "First line"),
                line(Some(15.8), "Second line"),
                line(Some(62.0), "Third"),
            ]
        );
    }

    #[test_log::test]
    fn repeats_a_line_at_each_of_its_times() {
        let lyrics = parse("[00:10.00]Verse\n[00:05.00][00:20.00]Chorus").unwrap();

        assert_eq!(
            lyrics.lines,
            vec![
                line(Some(5.0), "Chorus"),
                line(Some(10.0), "Verse"),
                line(Some(20.0), "Chorus"),
            ]
        );
    }

    #[test_log::test]
    fn keeps_timed_blank_lines_as_breaks() {
        let lyrics = parse("[00:01.00]One\n[00:02.00]\n[00:03.00]Two").unwrap();

        assert_eq!(lyrics.lines[1], line(Some(2.0), ""));
        assert!(lyrics.synced);
    }

    #[test_log::test]
    fn applies_the_offset() {
        let lyrics = parse("[offset:+500]\n[00:10.00]Later\n[00:00.20]First").unwrap();

        assert_eq!(
            lyrics.lines,
            vec![line(Some(0.0), "First"), line(Some(9.5), "Later")]
        );
    }

    #[test_log::test]
    fn drops_word_times() {
        let lyrics = parse("[00:01.00]<00:01.00>Every <00:01.50>word <b>").unwrap();

        assert_eq!(lyrics.lines, vec![line(Some(1.0), "Every word <b>")]);
    }

    #[test_log::test]
    fn reads_three_digit_fractions_and_colon_separators() {
        let lyrics = parse("[00:01.250]A\n[00:02:50]B").unwrap();

        assert_eq!(
            lyrics.lines,
            vec![line(Some(1.25), "A"), line(Some(2.5), "B")]
        );
    }

    #[test_log::test]
    fn reads_text_without_times_as_plain_lyrics() {
        let lyrics = parse("\u{feff}\n\nFirst verse\nstill first\n\n\n\nSecond verse\n\n").unwrap();

        assert!(!lyrics.synced);
        assert_eq!(
            lyrics.lines,
            vec![
                line(None, "First verse"),
                line(None, "still first"),
                line(None, ""),
                line(None, "Second verse"),
            ]
        );
    }

    #[test_log::test]
    fn brackets_that_arent_times_are_words() {
        let lyrics = parse("[Chorus]\nLa la la").unwrap();

        assert!(!lyrics.synced);
        assert_eq!(lyrics.lines[0], line(None, "[Chorus]"));
    }

    #[test_log::test]
    fn plain_lyrics_can_start_with_tags_about_the_song() {
        let lyrics = parse("[ti:A song]\n[ar:Someone][al:Something]\n\nFirst\n[Chorus]").unwrap();

        assert!(!lyrics.synced);
        assert_eq!(
            lyrics.lines,
            vec![line(None, "First"), line(None, "[Chorus]")]
        );
    }

    #[test_log::test]
    fn has_no_lyrics_without_words() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("\n \n"), None);
        assert_eq!(parse("[ti:Only tags]\n[ar:Someone]"), None);
        assert_eq!(parse("[00:01.00]\n[00:02.00]"), None);
    }

    #[test_log::test]
    fn finds_the_line_being_sung() {
        let lyrics = parse("[00:10.00]One\n[00:20.00]Two\n[00:30.00]Three").unwrap();

        assert_eq!(lyrics.line_at(0.0), None);
        assert_eq!(lyrics.line_at(9.99), None);
        assert_eq!(lyrics.line_at(10.0), Some(0));
        assert_eq!(lyrics.line_at(25.0), Some(1));
        assert_eq!(lyrics.line_at(300.0), Some(2));
    }

    #[test_log::test]
    fn plain_lyrics_have_no_line_being_sung() {
        assert_eq!(parse("One\nTwo").unwrap().line_at(10.0), None);
    }

    #[test_log::test]
    fn round_trips_through_json() {
        let lyrics = Lyrics {
            source: LyricsSource::Service {
                name: "Tidal".into(),
            },
            synced: true,
            lines: vec![line(Some(1.5), "One")],
        };
        let json = serde_json::to_value(&lyrics).unwrap();

        assert_eq!(
            json,
            serde_json::json!({
                "source": { "type": "SERVICE", "name": "Tidal" },
                "synced": true,
                "lines": [{ "time": 1.5, "text": "One" }],
            })
        );
        assert_eq!(serde_json::from_value::<Lyrics>(json).unwrap(), lyrics);
    }
}
