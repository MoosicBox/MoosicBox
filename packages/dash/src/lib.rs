#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![doc = include_str!("../README.md")]
#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::{
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::{fmt::Write as _, time::Duration};

use moosicbox_stream_utils_models::{ByteRange, Container, Segment, SegmentedStream};
use roxmltree::{Document, Node};
use url::Url;

mod manifest;

pub use manifest::{Manifest, Representation, SegmentTemplate, TimelineEntry};

/// Why a manifest couldn't be read into a [`SegmentedStream`].
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    /// The manifest isn't well-formed XML.
    // Not `#[from]`: that makes the XML error the source, and without its
    // `std` feature `roxmltree::Error` doesn't implement `Error`. It has no
    // source of its own, so this reads the same as `#[error(transparent)]`.
    #[error("{0}")]
    Xml(roxmltree::Error),
    /// The document isn't an MPD.
    #[error("Not a DASH manifest")]
    NotMpd,
    /// The manifest describes a live stream, which changes as it plays.
    #[error("Live DASH manifests aren't supported")]
    Live,
    /// The manifest has a number of periods other than one.
    #[error("DASH manifests with {0} periods aren't supported")]
    Periods(usize),
    /// Every audio representation is encrypted.
    #[error("The DASH stream is encrypted")]
    Protected,
    /// The manifest has no audio representation.
    #[error("The DASH manifest has no audio")]
    NoAudio,
    /// The audio is packaged in a container that isn't supported.
    #[error("Unsupported DASH container: {0}")]
    UnsupportedContainer(String),
    /// The representation doesn't say where its segments are.
    #[error("The DASH representation doesn't say where its segments are")]
    NoSegments,
    /// An attribute's value couldn't be read.
    #[error("Invalid DASH {attribute}: {value}")]
    Invalid {
        /// The attribute.
        attribute: &'static str,
        /// Its value.
        value: String,
    },
    /// A segment's address couldn't be resolved.
    #[error("Invalid DASH URL {url}: {error}")]
    Url {
        /// The address.
        url: String,
        /// Why it couldn't be resolved.
        error: url::ParseError,
    },
}

impl From<roxmltree::Error> for ParseError {
    fn from(error: roxmltree::Error) -> Self {
        Self::Xml(error)
    }
}

/// Reads an on-demand DASH manifest into its best audio representation's
/// segments.
///
/// Relative segment addresses resolve against `manifest_url`, the address the
/// manifest came from, through any `BaseURL`s along the way. Without it,
/// addresses must be absolute.
///
/// # Errors
///
/// * [`ParseError::Xml`] or [`ParseError::NotMpd`] if `mpd` isn't a DASH manifest
/// * [`ParseError::Live`] for a live (`dynamic`) manifest
/// * [`ParseError::Periods`] unless the manifest has exactly one period
/// * [`ParseError::NoAudio`] without an audio representation
/// * [`ParseError::Protected`] if every audio representation is encrypted
/// * [`ParseError::UnsupportedContainer`] if the audio isn't in MP4 or MPEG-TS
/// * [`ParseError::NoSegments`] if the representation doesn't say where its
///   segments are
/// * [`ParseError::Invalid`] or [`ParseError::Url`] for a value that can't be read
pub fn parse(mpd: &str, manifest_url: Option<&str>) -> Result<SegmentedStream, ParseError> {
    let document = Document::parse(mpd)?;
    let root = document.root_element();
    if root.tag_name().name() != "MPD" {
        return Err(ParseError::NotMpd);
    }
    if root.attribute("type") == Some("dynamic") {
        return Err(ParseError::Live);
    }

    let periods: Vec<_> = children(root, "Period").collect();
    let [period] = periods.as_slice() else {
        return Err(ParseError::Periods(periods.len()));
    };
    let period = *period;

    let duration = period
        .attribute("duration")
        .or_else(|| root.attribute("mediaPresentationDuration"))
        .map(|x| parse_iso8601_duration(x).ok_or_else(|| invalid("duration", x)))
        .transpose()?;

    let (adaptation_set, representation) = best_audio(period)?;
    let mime_type = representation
        .attribute("mimeType")
        .or_else(|| adaptation_set.attribute("mimeType"))
        .unwrap_or_default();
    let container = match mime_type {
        "audio/mp4" | "video/mp4" => Container::Mp4,
        "audio/mp2t" | "video/mp2t" => Container::MpegTs,
        other => return Err(ParseError::UnsupportedContainer(other.to_string())),
    };

    let manifest_url = manifest_url
        .map(|x| Url::parse(x).map_err(|error| url_error(x, error)))
        .transpose()?;
    let mut base = manifest_url;
    for node in [root, period, adaptation_set, representation] {
        if let Some(reference) = child(node, "BaseURL").and_then(|x| x.text()) {
            base = Some(resolve_url(base.as_ref(), reference.trim())?);
        }
    }

    // Segment information is inherited: a representation's overrides its
    // adaptation set's, which overrides its period's
    let levels = [representation, adaptation_set, period];
    let context = Context {
        base: base.as_ref(),
        representation,
        duration,
    };

    let (init, segments) = if let Some(template) = Inherited::find(&levels, "SegmentTemplate") {
        segment_template(&context, &template)?
    } else if let Some(list) = Inherited::find(&levels, "SegmentList") {
        segment_list(&context, &list)?
    } else {
        // A single file: `SegmentBase`, or just its `BaseURL`
        let url = base.ok_or(ParseError::NoSegments)?;
        let mut segment = Segment::new(url.as_str());
        segment.duration = duration;
        (None, vec![segment])
    };

    Ok(SegmentedStream {
        container,
        init,
        segments,
    })
}

/// What segment addresses and durations depend on.
struct Context<'a, 'input> {
    base: Option<&'a Url>,
    representation: Node<'a, 'input>,
    duration: Option<Duration>,
}

/// An element that can be given at several levels, the most specific first,
/// with its attributes inherited from the less specific ones.
struct Inherited<'a, 'input> {
    nodes: Vec<Node<'a, 'input>>,
}

impl<'a, 'input> Inherited<'a, 'input> {
    fn find(levels: &[Node<'a, 'input>], name: &str) -> Option<Self> {
        let nodes: Vec<_> = levels.iter().filter_map(|x| child(*x, name)).collect();
        (!nodes.is_empty()).then_some(Self { nodes })
    }

    fn attribute(&self, name: &str) -> Option<&'a str> {
        self.nodes.iter().find_map(|x| x.attribute(name))
    }

    fn child(&self, name: &str) -> Option<Node<'a, 'input>> {
        self.nodes.iter().find_map(|x| child(*x, name))
    }

    fn number(&self, name: &'static str) -> Result<Option<u64>, ParseError> {
        self.attribute(name)
            .map(|x| x.parse().map_err(|_| invalid(name, x)))
            .transpose()
    }
}

/// The segments a `SegmentTemplate` describes.
fn segment_template(
    context: &Context<'_, '_>,
    template: &Inherited<'_, '_>,
) -> Result<(Option<Segment>, Vec<Segment>), ParseError> {
    let timescale = template.number("timescale")?.unwrap_or(1).max(1);
    let start_number = template.number("startNumber")?.unwrap_or(1);
    let media = template
        .attribute("media")
        .ok_or_else(|| invalid("SegmentTemplate media", ""))?;

    let representation_id = context.representation.attribute("id").unwrap_or_default();
    let bandwidth = context
        .representation
        .attribute("bandwidth")
        .unwrap_or_default();
    let address = |pattern: &str, number: u64, time: u64| -> Result<String, ParseError> {
        let reference = substitute(pattern, |name| match name {
            "RepresentationID" => Some(representation_id.to_string()),
            "Bandwidth" => Some(bandwidth.to_string()),
            "Number" => Some(number.to_string()),
            "Time" => Some(time.to_string()),
            _ => None,
        })?;
        Ok(resolve_url(context.base, &reference)?.to_string())
    };

    let init = template
        .attribute("initialization")
        .or_else(|| {
            template
                .child("Initialization")
                .and_then(|x| x.attribute("sourceURL"))
        })
        .map(|x| address(x, start_number, 0).map(Segment::new))
        .transpose()?;

    let total = context.duration.map(|x| to_units(x, timescale));
    let timing = if let Some(timeline) = template.child("SegmentTimeline") {
        timeline_segments(timeline, total)?
    } else {
        let duration = template
            .number("duration")?
            .filter(|x| *x > 0)
            .ok_or(ParseError::NoSegments)?;
        let total = total.ok_or_else(|| invalid("mediaPresentationDuration", ""))?;
        let count = total.div_ceil(duration);
        (0..count)
            .map(|i| {
                let time = i * duration;
                (time, duration.min(total - time))
            })
            .collect()
    };

    let segments = timing
        .into_iter()
        .zip(start_number..)
        .map(|((time, duration), number)| {
            Ok(Segment::new(address(media, number, time)?)
                .with_duration(from_units(duration, timescale)))
        })
        .collect::<Result<_, ParseError>>()?;

    Ok((init, segments))
}

/// Each segment's start time and duration, in timescale units, from a
/// `SegmentTimeline`. `total` is the period's length, which a repeat count of
/// -1 fills up to.
fn timeline_segments(timeline: Node, total: Option<u64>) -> Result<Vec<(u64, u64)>, ParseError> {
    let entries: Vec<_> = children(timeline, "S").collect();
    let mut segments = vec![];
    let mut time = 0;

    for (index, entry) in entries.iter().enumerate() {
        let number = |name: &'static str| -> Result<Option<i64>, ParseError> {
            entry
                .attribute(name)
                .map(|x| x.parse().map_err(|_| invalid(name, x)))
                .transpose()
        };
        if let Some(start) = number("t")? {
            time = u64::try_from(start).map_err(|_| invalid("t", &start.to_string()))?;
        }
        let duration = number("d")?
            .and_then(|x| u64::try_from(x).ok())
            .filter(|x| *x > 0)
            .ok_or_else(|| invalid("d", entry.attribute("d").unwrap_or_default()))?;
        let repeat = number("r")?.unwrap_or(0);

        let count = if repeat >= 0 {
            u64::try_from(repeat).unwrap_or_default() + 1
        } else {
            // Repeats until the next entry's start, or the end of the period
            let end = entries
                .get(index + 1)
                .and_then(|x| x.attribute("t"))
                .and_then(|x| x.parse::<u64>().ok())
                .or(total)
                .ok_or_else(|| invalid("r", "-1 without an end"))?;
            end.saturating_sub(time).div_ceil(duration)
        };

        for _ in 0..count {
            segments.push((time, duration));
            time += duration;
        }
    }

    Ok(segments)
}

/// The segments a `SegmentList` lists.
fn segment_list(
    context: &Context<'_, '_>,
    list: &Inherited<'_, '_>,
) -> Result<(Option<Segment>, Vec<Segment>), ParseError> {
    let timescale = list.number("timescale")?.unwrap_or(1).max(1);
    let duration = list.number("duration")?.map(|x| from_units(x, timescale));

    let segment = |reference: Option<&str>, range: Option<&str>| -> Result<Segment, ParseError> {
        let url = match reference {
            Some(reference) => resolve_url(context.base, reference)?,
            None => context.base.cloned().ok_or(ParseError::NoSegments)?,
        };
        let mut segment = Segment::new(url.as_str());
        if let Some(range) = range {
            segment = segment.with_byte_range(parse_range(range)?);
        }
        Ok(segment)
    };

    let init = list
        .child("Initialization")
        .map(|x| segment(x.attribute("sourceURL"), x.attribute("range")))
        .transpose()?;
    let segments = list
        .nodes
        .iter()
        .find(|x| children(**x, "SegmentURL").next().is_some())
        .map(|x| {
            children(*x, "SegmentURL")
                .map(|x| {
                    let mut segment = segment(x.attribute("media"), x.attribute("mediaRange"))?;
                    segment.duration = duration;
                    Ok(segment)
                })
                .collect::<Result<Vec<_>, ParseError>>()
        })
        .transpose()?
        .unwrap_or_default();

    if segments.is_empty() {
        return Err(ParseError::NoSegments);
    }

    Ok((init, segments))
}

/// The best audio representation in `period`, with its adaptation set: the
/// unencrypted one with the most bandwidth.
fn best_audio<'a, 'input>(
    period: Node<'a, 'input>,
) -> Result<(Node<'a, 'input>, Node<'a, 'input>), ParseError> {
    let mut found_protected = false;
    let mut best: Option<(u64, Node, Node)> = None;

    for adaptation_set in children(period, "AdaptationSet") {
        for representation in children(adaptation_set, "Representation") {
            if !is_audio(adaptation_set, representation) {
                continue;
            }
            if child(adaptation_set, "ContentProtection").is_some()
                || child(representation, "ContentProtection").is_some()
            {
                found_protected = true;
                continue;
            }
            let bandwidth = representation
                .attribute("bandwidth")
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
            if best.is_none_or(|(x, ..)| bandwidth > x) {
                best = Some((bandwidth, adaptation_set, representation));
            }
        }
    }

    match best {
        Some((_, adaptation_set, representation)) => Ok((adaptation_set, representation)),
        None if found_protected => Err(ParseError::Protected),
        None => Err(ParseError::NoAudio),
    }
}

/// Whether a representation is audio.
fn is_audio(adaptation_set: Node, representation: Node) -> bool {
    let attribute = |name| {
        representation
            .attribute(name)
            .or_else(|| adaptation_set.attribute(name))
    };

    attribute("contentType") == Some("audio")
        || attribute("mimeType").is_some_and(|x| x.starts_with("audio/"))
}

/// Fills a template's `$Identifier$`s, with optional `%0<width>d` formats,
/// and its `$$`s.
fn substitute(
    template: &str,
    value: impl Fn(&str) -> Option<String>,
) -> Result<String, ParseError> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find('$') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after
            .find('$')
            .ok_or_else(|| invalid("template", template))?;
        let identifier = &after[..end];
        rest = &after[end + 1..];

        if identifier.is_empty() {
            out.push('$');
            continue;
        }

        let (name, format) = identifier
            .split_once('%')
            .map_or((identifier, None), |(name, format)| (name, Some(format)));
        let value = value(name).ok_or_else(|| invalid("template identifier", identifier))?;
        let width = format
            .map(|x| {
                x.strip_suffix('d')
                    .and_then(|x| x.trim_start_matches('0').parse::<usize>().ok().or(Some(0)))
                    .ok_or_else(|| invalid("template format", x))
            })
            .transpose()?
            .unwrap_or(0);
        // Writing to a `String` can't fail
        let _ = write!(out, "{value:0>width$}");
    }

    out.push_str(rest);
    Ok(out)
}

/// `reference` resolved against `base`, or as an absolute address without one.
fn resolve_url(base: Option<&Url>, reference: &str) -> Result<Url, ParseError> {
    base.map_or_else(|| Url::parse(reference), |base| base.join(reference))
        .map_err(|error| url_error(reference, error))
}

/// An inclusive `first-last` byte range.
fn parse_range(value: &str) -> Result<ByteRange, ParseError> {
    let (start, end) = value
        .split_once('-')
        .and_then(|(start, end)| Some((start.trim().parse().ok()?, end.trim().parse().ok()?)))
        .filter(|(start, end)| start <= end)
        .ok_or_else(|| invalid("byte range", value))?;

    Ok(ByteRange { start, end })
}

/// An ISO 8601 duration as DASH writes them, such as `PT3M25.693S`. Years and
/// months, whose lengths vary, aren't read.
fn parse_iso8601_duration(value: &str) -> Option<Duration> {
    let rest = value.trim().strip_prefix('P')?;
    let (date, time) = rest.split_once('T').unwrap_or((rest, ""));
    let mut seconds = 0.0_f64;

    let mut read = |part: &str, units: &[(char, f64)]| -> Option<()> {
        let mut number = String::new();
        for c in part.chars() {
            if c.is_ascii_digit() || c == '.' {
                number.push(c);
            } else {
                let (_, scale) = units.iter().find(|(unit, _)| *unit == c)?;
                seconds += number.parse::<f64>().ok()? * scale;
                number.clear();
            }
        }
        number.is_empty().then_some(())
    };

    read(date, &[('W', 604_800.0), ('D', 86_400.0)])?;
    read(time, &[('H', 3_600.0), ('M', 60.0), ('S', 1.0)])?;

    Duration::try_from_secs_f64(seconds).ok()
}

/// `duration` in units of `1 / timescale` seconds.
fn to_units(duration: Duration, timescale: u64) -> u64 {
    u64::try_from(duration.as_nanos() * u128::from(timescale) / 1_000_000_000).unwrap_or(u64::MAX)
}

/// `units` of `1 / timescale` seconds as a duration.
fn from_units(units: u64, timescale: u64) -> Duration {
    let nanos = u128::from(units) * 1_000_000_000 / u128::from(timescale.max(1));
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

fn children<'a, 'input: 'a>(
    node: Node<'a, 'input>,
    name: &'a str,
) -> impl Iterator<Item = Node<'a, 'input>> + 'a {
    node.children()
        .filter(move |x| x.is_element() && x.tag_name().name() == name)
}

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|x| x.is_element() && x.tag_name().name() == name)
}

fn invalid(attribute: &'static str, value: &str) -> ParseError {
    ParseError::Invalid {
        attribute,
        value: value.to_string(),
    }
}

fn url_error(url: &str, error: url::ParseError) -> ParseError {
    ParseError::Url {
        url: url.to_string(),
        error,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn urls(stream: &SegmentedStream) -> Vec<&str> {
        stream.segments.iter().map(|x| x.url.as_str()).collect()
    }

    fn durations(stream: &SegmentedStream) -> Vec<Option<Duration>> {
        stream.segments.iter().map(|x| x.duration).collect()
    }

    /// Shaped like the manifests streaming services send for lossless audio:
    /// absolute, signed addresses and a timeline of 4-second segments.
    #[test]
    fn reads_a_numbered_template_with_a_timeline() {
        let mpd = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" profiles="urn:mpeg:dash:profile:isoff-main:2011"
     type="static" minBufferTime="PT3.993S" mediaPresentationDuration="PT13.6S">
  <Period id="0">
    <AdaptationSet id="0" contentType="audio" mimeType="audio/mp4" segmentAlignment="true">
      <Representation id="FLAC,44100,16" codecs="flac" bandwidth="845000" audioSamplingRate="44100">
        <SegmentTemplate timescale="44100" startNumber="1"
            initialization="https://cdn.example.com/a/0.mp4?token=x&amp;e=1"
            media="https://cdn.example.com/a/$Number$.mp4?token=x&amp;e=1">
          <SegmentTimeline>
            <S d="176128" r="2"/>
            <S d="71331"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

        let stream = parse(mpd, None).unwrap();

        assert_eq!(stream.container, Container::Mp4);
        assert_eq!(
            stream.init.as_ref().map(|x| x.url.as_str()),
            Some("https://cdn.example.com/a/0.mp4?token=x&e=1")
        );
        assert_eq!(
            urls(&stream),
            [
                "https://cdn.example.com/a/1.mp4?token=x&e=1",
                "https://cdn.example.com/a/2.mp4?token=x&e=1",
                "https://cdn.example.com/a/3.mp4?token=x&e=1",
                "https://cdn.example.com/a/4.mp4?token=x&e=1",
            ]
        );
        let four = from_units(176_128, 44_100);
        assert_eq!(
            durations(&stream),
            [
                Some(four),
                Some(four),
                Some(four),
                Some(from_units(71_331, 44_100))
            ]
        );
    }

    #[test]
    fn reads_a_timed_template_with_relative_addresses_and_formats() {
        let mpd = r#"<MPD type="static" mediaPresentationDuration="PT6S">
  <BaseURL>media/</BaseURL>
  <Period>
    <AdaptationSet mimeType="audio/mp4">
      <SegmentTemplate timescale="1000" initialization="$RepresentationID$/init.mp4"
          media="$RepresentationID$/$Time%08d$-$Bandwidth$.m4s"/>
      <Representation id="hi" bandwidth="320000">
        <SegmentTemplate>
          <SegmentTimeline><S t="0" d="2000" r="-1"/></SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

        let stream = parse(mpd, Some("https://example.com/tracks/1/manifest.mpd")).unwrap();

        assert_eq!(
            stream.init.as_ref().map(|x| x.url.as_str()),
            Some("https://example.com/tracks/1/media/hi/init.mp4")
        );
        assert_eq!(
            urls(&stream),
            [
                "https://example.com/tracks/1/media/hi/00000000-320000.m4s",
                "https://example.com/tracks/1/media/hi/00002000-320000.m4s",
                "https://example.com/tracks/1/media/hi/00004000-320000.m4s",
            ]
        );
        assert_eq!(stream.duration(), Some(Duration::from_secs(6)));
    }

    #[test]
    fn reads_a_template_of_fixed_length_segments() {
        let mpd = r#"<MPD type="static" mediaPresentationDuration="PT10S">
  <Period>
    <AdaptationSet contentType="audio" mimeType="audio/mp4">
      <Representation id="a" bandwidth="1">
        <SegmentTemplate timescale="10" duration="40" startNumber="5"
            media="https://example.com/$Number%03d$.mp4"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

        let stream = parse(mpd, None).unwrap();

        assert_eq!(stream.init, None);
        assert_eq!(
            urls(&stream),
            [
                "https://example.com/005.mp4",
                "https://example.com/006.mp4",
                "https://example.com/007.mp4",
            ]
        );
        assert_eq!(
            durations(&stream),
            [
                Some(Duration::from_secs(4)),
                Some(Duration::from_secs(4)),
                Some(Duration::from_secs(2)),
            ]
        );
    }

    #[test]
    fn reads_a_segment_list_of_byte_ranges() {
        let mpd = r#"<MPD type="static">
  <Period>
    <AdaptationSet mimeType="audio/mp4">
      <Representation id="a" bandwidth="1">
        <BaseURL>https://example.com/track.mp4</BaseURL>
        <SegmentList timescale="1000" duration="5000">
          <Initialization range="0-799"/>
          <SegmentURL mediaRange="800-1799"/>
          <SegmentURL mediaRange="1800-2399"/>
        </SegmentList>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

        let stream = parse(mpd, None).unwrap();
        let init = stream.init.unwrap();

        assert_eq!(init.url, "https://example.com/track.mp4");
        assert_eq!(init.byte_range, Some(ByteRange { start: 0, end: 799 }));
        assert_eq!(
            stream
                .segments
                .iter()
                .map(|x| (x.byte_range, x.duration))
                .collect::<Vec<_>>(),
            [
                (
                    Some(ByteRange {
                        start: 800,
                        end: 1799
                    }),
                    Some(Duration::from_secs(5))
                ),
                (
                    Some(ByteRange {
                        start: 1800,
                        end: 2399
                    }),
                    Some(Duration::from_secs(5))
                ),
            ]
        );
    }

    #[test]
    fn reads_a_single_file() {
        let mpd = r#"<MPD type="static" mediaPresentationDuration="PT1M">
  <Period>
    <AdaptationSet mimeType="audio/mp4">
      <Representation id="a" bandwidth="1">
        <BaseURL>track.mp4</BaseURL>
        <SegmentBase indexRange="0-999"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

        let stream = parse(mpd, Some("https://example.com/m.mpd")).unwrap();

        assert_eq!(stream.init, None);
        assert_eq!(urls(&stream), ["https://example.com/track.mp4"]);
        assert_eq!(durations(&stream), [Some(Duration::from_mins(1))]);
    }

    #[test]
    fn picks_the_best_unencrypted_audio() {
        let mpd = r#"<MPD type="static" mediaPresentationDuration="PT2S">
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <Representation id="video" bandwidth="9000000">
        <SegmentTemplate media="https://example.com/video/$Number$" duration="2"/>
      </Representation>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4">
      <SegmentTemplate media="https://example.com/$RepresentationID$/$Number$" duration="2"/>
      <Representation id="low" bandwidth="96000"/>
      <Representation id="high" bandwidth="320000"/>
      <Representation id="secret" bandwidth="999999">
        <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

        let stream = parse(mpd, None).unwrap();

        assert_eq!(urls(&stream), ["https://example.com/high/1"]);
    }

    #[test]
    fn refuses_manifests_it_cannot_play_correctly() {
        let audio = r#"<AdaptationSet mimeType="audio/mp4"><Representation id="a" bandwidth="1">
            <SegmentTemplate media="https://example.com/$Number$" duration="1"/>
            </Representation></AdaptationSet>"#;

        assert!(matches!(
            parse(
                &format!(r#"<MPD type="dynamic"><Period>{audio}</Period></MPD>"#),
                None
            ),
            Err(ParseError::Live)
        ));
        assert!(matches!(
            parse(
                &format!("<MPD><Period>{audio}</Period><Period>{audio}</Period></MPD>"),
                None
            ),
            Err(ParseError::Periods(2))
        ));
        assert!(matches!(
            parse(
                r#"<MPD><Period><AdaptationSet mimeType="audio/mp4">
                    <ContentProtection/><Representation id="a"/>
                </AdaptationSet></Period></MPD>"#,
                None
            ),
            Err(ParseError::Protected)
        ));
        assert!(matches!(
            parse(
                r#"<MPD><Period><AdaptationSet mimeType="audio/webm">
                    <Representation id="a"/></AdaptationSet></Period></MPD>"#,
                None
            ),
            Err(ParseError::UnsupportedContainer(x)) if x == "audio/webm"
        ));
        assert!(matches!(parse("<html/>", None), Err(ParseError::NotMpd)));
    }

    #[test]
    fn reads_iso8601_durations() {
        assert_eq!(
            parse_iso8601_duration("PT3M25.5S"),
            Some(Duration::from_millis(205_500))
        );
        assert_eq!(
            parse_iso8601_duration("P1DT1H"),
            Some(Duration::from_hours(25))
        );
        assert_eq!(parse_iso8601_duration("PT0S"), Some(Duration::ZERO));
        assert_eq!(parse_iso8601_duration("P1Y"), None);
        assert_eq!(parse_iso8601_duration("3M"), None);
    }

    #[test]
    fn substitutes_template_identifiers() {
        let value = |name: &str| (name == "Number").then(|| "7".to_string());

        assert_eq!(substitute("a$Number$b", value).unwrap(), "a7b");
        assert_eq!(substitute("$Number%04d$", value).unwrap(), "0007");
        assert_eq!(substitute("cost$$", value).unwrap(), "cost$");
        assert!(substitute("$Unknown$", value).is_err());
        assert!(substitute("$Number", value).is_err());
    }
}
