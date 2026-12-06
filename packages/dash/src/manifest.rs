//! Writing on-demand DASH manifests.

use alloc::{format, string::String, vec, vec::Vec};
use core::{fmt::Write as _, time::Duration};

/// An on-demand (`static`) DASH manifest of one audio adaptation set: a single
/// period whose representations share one segment layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// How long the audio is.
    pub duration: Duration,
    /// How much a player should buffer before it starts.
    pub min_buffer_time: Duration,
    /// The MIME type of the segments, such as `audio/mp4`.
    pub mime_type: String,
    /// The audio's sample rate, in Hz.
    pub sample_rate: u32,
    /// The audio's channel count.
    pub channels: u16,
    /// Where the segments are, for every representation.
    pub segments: SegmentTemplate,
    /// The qualities the audio is available in.
    pub representations: Vec<Representation>,
}

/// One quality of the audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Representation {
    /// Its identifier, which segment addresses can include as
    /// `$RepresentationID$`.
    pub id: String,
    /// Its bitrate, in bits per second.
    pub bandwidth: u64,
    /// Its codec, as an RFC 6381 codecs string such as `mp4a.40.2`.
    pub codecs: String,
}

/// Numbered segments described by a timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentTemplate {
    /// The units of the timeline, per second.
    pub timescale: u64,
    /// The initialization segment's address.
    pub initialization: String,
    /// The media segments' address, with `$Number$` (and optionally
    /// `$RepresentationID$`) in it.
    pub media: String,
    /// The first media segment's number.
    pub start_number: u64,
    /// The segments' durations, in `timescale` units.
    pub timeline: Vec<TimelineEntry>,
}

/// A run of consecutive segments of the same duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineEntry {
    /// Each segment's duration, in timescale units.
    pub duration: u64,
    /// How many segments in a row have it.
    pub count: u64,
}

impl SegmentTemplate {
    /// A timeline of `durations` (in timescale units), with runs of equal
    /// durations merged.
    #[must_use]
    pub fn timeline(durations: impl IntoIterator<Item = u64>) -> Vec<TimelineEntry> {
        let mut timeline: Vec<TimelineEntry> = vec![];
        for duration in durations {
            match timeline.last_mut() {
                Some(last) if last.duration == duration => last.count += 1,
                _ => timeline.push(TimelineEntry { duration, count: 1 }),
            }
        }
        timeline
    }
}

impl Manifest {
    /// The manifest as MPD XML.
    #[must_use]
    pub fn to_xml(&self) -> String {
        let mut xml = String::new();
        // Writing to a `String` can't fail
        let _ = self.write(&mut xml);
        xml
    }

    fn write(&self, xml: &mut String) -> core::fmt::Result {
        let template = &self.segments;
        writeln!(xml, r#"<?xml version="1.0" encoding="UTF-8"?>"#)?;
        writeln!(
            xml,
            r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" profiles="urn:mpeg:dash:profile:isoff-live:2011" type="static" mediaPresentationDuration="{}" minBufferTime="{}">"#,
            iso8601_duration(self.duration),
            iso8601_duration(self.min_buffer_time),
        )?;
        writeln!(xml, r#"  <Period id="0" start="PT0S">"#)?;
        writeln!(
            xml,
            r#"    <AdaptationSet id="0" contentType="audio" mimeType="{}" audioSamplingRate="{}" segmentAlignment="true" startWithSAP="1">"#,
            escape(&self.mime_type),
            self.sample_rate,
        )?;
        writeln!(
            xml,
            r#"      <AudioChannelConfiguration schemeIdUri="urn:mpeg:dash:23003:3:audio_channel_configuration:2011" value="{}"/>"#,
            self.channels,
        )?;
        writeln!(
            xml,
            r#"      <SegmentTemplate timescale="{}" startNumber="{}" initialization="{}" media="{}">"#,
            template.timescale,
            template.start_number,
            escape(&template.initialization),
            escape(&template.media),
        )?;
        writeln!(xml, "        <SegmentTimeline>")?;
        for (index, entry) in template.timeline.iter().enumerate() {
            let start = if index == 0 { r#" t="0""# } else { "" };
            let repeat = if entry.count > 1 {
                format!(r#" r="{}""#, entry.count - 1)
            } else {
                String::new()
            };
            writeln!(
                xml,
                r#"          <S{start} d="{}"{repeat}/>"#,
                entry.duration
            )?;
        }
        writeln!(xml, "        </SegmentTimeline>")?;
        writeln!(xml, "      </SegmentTemplate>")?;
        for representation in &self.representations {
            writeln!(
                xml,
                r#"      <Representation id="{}" bandwidth="{}" codecs="{}"/>"#,
                escape(&representation.id),
                representation.bandwidth,
                escape(&representation.codecs),
            )?;
        }
        writeln!(xml, "    </AdaptationSet>")?;
        writeln!(xml, "  </Period>")?;
        writeln!(xml, "</MPD>")
    }
}

/// `duration` as an ISO 8601 duration in seconds, such as `PT205.693S`,
/// rounded down to the millisecond.
fn iso8601_duration(duration: Duration) -> String {
    format!("PT{}.{:03}S", duration.as_secs(), duration.subsec_millis())
}

/// `value` escaped for an XML attribute.
fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use moosicbox_stream_utils_models::Container;
    use pretty_assertions::assert_eq;

    use super::*;

    fn manifest() -> Manifest {
        Manifest {
            duration: Duration::from_millis(14_500),
            min_buffer_time: Duration::from_secs(6),
            mime_type: "audio/mp4".to_string(),
            sample_rate: 1_000,
            channels: 2,
            segments: SegmentTemplate {
                timescale: 1_000,
                initialization: "init.mp4?trackId=1&bitrate=$RepresentationID$".to_string(),
                media: "$Number$.m4s?trackId=1&bitrate=$RepresentationID$".to_string(),
                start_number: 1,
                timeline: SegmentTemplate::timeline([6_000, 6_000, 2_500]),
            },
            representations: vec![
                Representation {
                    id: "128".to_string(),
                    bandwidth: 128_000,
                    codecs: "mp4a.40.2".to_string(),
                },
                Representation {
                    id: "320".to_string(),
                    bandwidth: 320_000,
                    codecs: "mp4a.40.2".to_string(),
                },
            ],
        }
    }

    #[test]
    fn merges_equal_durations_into_runs() {
        assert_eq!(
            SegmentTemplate::timeline([4, 4, 4, 2, 4]),
            [
                TimelineEntry {
                    duration: 4,
                    count: 3
                },
                TimelineEntry {
                    duration: 2,
                    count: 1
                },
                TimelineEntry {
                    duration: 4,
                    count: 1
                },
            ]
        );
    }

    #[test]
    fn reads_back_as_the_best_representations_segments() {
        let xml = manifest().to_xml();

        let stream = crate::parse(&xml, Some("https://example.com/dash/manifest.mpd")).unwrap();

        assert_eq!(stream.container, Container::Mp4);
        assert_eq!(
            stream.init.as_ref().map(|x| x.url.as_str()),
            Some("https://example.com/dash/init.mp4?trackId=1&bitrate=320")
        );
        assert_eq!(
            stream
                .segments
                .iter()
                .map(|x| (x.url.as_str(), x.duration))
                .collect::<Vec<_>>(),
            [
                (
                    "https://example.com/dash/1.m4s?trackId=1&bitrate=320",
                    Some(Duration::from_secs(6))
                ),
                (
                    "https://example.com/dash/2.m4s?trackId=1&bitrate=320",
                    Some(Duration::from_secs(6))
                ),
                (
                    "https://example.com/dash/3.m4s?trackId=1&bitrate=320",
                    Some(Duration::from_millis(2_500))
                ),
            ]
        );
        assert_eq!(stream.duration(), Some(Duration::from_millis(14_500)));
    }

    #[test]
    fn escapes_attribute_values() {
        let xml = manifest().to_xml();

        assert!(
            xml.contains(r#"initialization="init.mp4?trackId=1&amp;bitrate=$RepresentationID$""#)
        );
        assert!(roxmltree::Document::parse(&xml).is_ok());
    }

    #[test]
    fn writes_durations_to_the_millisecond() {
        assert_eq!(
            iso8601_duration(Duration::from_micros(205_693_999)),
            "PT205.693S"
        );
        assert_eq!(iso8601_duration(Duration::from_secs(6)), "PT6.000S");
    }
}
