//! Segmented streaming: a track served as HLS and MPEG-DASH.
//!
//! A track is encoded to AAC-LC at a bitrate on the audio pipeline (the same
//! transcode `/track` uses), once per bitrate, and kept in memory
//! ([`encoding`], [`cache`]). Its frames are cut into numbered segments of
//! about the requested duration and packaged as fragmented MP4 ([`fmp4`]): an
//! initialization segment (`init.mp4`) and media segments (`1.m4s`, `2.m4s`,
//! ...), which played in order are the whole track.
//!
//! Where the segments are cut follows from the track's length, which its
//! container states, so playlists and manifests are answered as soon as the
//! encode has started, and each segment as soon as its frames are encoded. A
//! segment far ahead of the encode starts an encode of its own there.
//!
//! The playlists and manifests describe those segments:
//!
//! * HLS: a multivariant playlist of the bitrates ([`hls::master_playlist`]),
//!   and a media playlist per bitrate ([`hls::media_playlist`])
//! * DASH: a manifest with a representation per bitrate ([`dash_manifest`])
//!
//! Addresses in them are relative, and carry the query of the request that
//! asked for them (the track, its source and quality, a profile or any
//! credentials), with the bitrate of the variant they lead to. Every bitrate
//! of a track has the same segments: the same number of frames, cut at the
//! same places.

use std::{ops::Range, sync::Arc, time::Duration};

use bytes::Bytes;
use moosicbox_audio_pipeline::PipelineError;
use moosicbox_music_api::models::MediaStreamSource;
use moosicbox_music_models::{AudioFormat, PlaybackQuality};
use thiserror::Error;

use crate::files::{shared_run::track_key, track::MediaSourceError};

pub mod adts;
pub mod cache;
pub mod encoding;
pub mod fmp4;
pub mod hls;

use adts::FRAME_SAMPLES;
use cache::EncodedTracks;
use encoding::{Encoding, Header};

/// The content type of HLS playlists.
pub const HLS_CONTENT_TYPE: &str = "application/vnd.apple.mpegurl";
/// The content type of DASH manifests.
pub const DASH_CONTENT_TYPE: &str = "application/dash+xml";
/// The content type of initialization and media segments.
pub const SEGMENT_CONTENT_TYPE: &str = "audio/mp4";

/// How long segments are when the request doesn't say.
pub const DEFAULT_SEGMENT_DURATION: Duration = Duration::from_secs(6);
/// The shortest segment duration a request can ask for.
pub const MIN_SEGMENT_DURATION: Duration = Duration::from_secs(1);
/// The longest segment duration a request can ask for.
pub const MAX_SEGMENT_DURATION: Duration = Duration::from_secs(30);
/// The most bitrates a playlist or manifest can list.
pub const MAX_BITRATES: usize = 8;

/// Why a segmented stream couldn't be served.
#[derive(Debug, Error)]
pub enum SegmentedError {
    /// The request is malformed.
    #[error("{0}")]
    BadRequest(String),
    /// The segment doesn't exist.
    #[error("Segment not found")]
    NotFound,
    /// The item's source couldn't be resolved.
    #[error(transparent)]
    Source(#[from] MediaSourceError),
    /// The track couldn't be encoded.
    #[error(transparent)]
    Pipeline(#[from] PipelineError),
    /// The encoded track couldn't be read.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The encoder's output isn't the ADTS stream it should be.
    #[error("Invalid AAC stream: {0}")]
    Adts(String),
    /// The track couldn't be encoded, or took too long.
    #[error("Encoding failed: {0}")]
    Encode(String),
}

impl SegmentedError {
    /// The HTTP status for this error.
    #[must_use]
    pub const fn status(&self) -> u16 {
        match self {
            Self::Source(error) if error.is_invalid_source() => 400,
            Self::BadRequest(_) => 400,
            Self::NotFound | Self::Source(MediaSourceError::NotFound(_)) => 404,
            Self::Pipeline(error) => match error.kind {
                moosicbox_audio_pipeline::ErrorKind::Unsupported => 400,
                _ => 500,
            },
            Self::Source(MediaSourceError::MediaApi(_))
            | Self::Io(_)
            | Self::Adts(_)
            | Self::Encode(_) => 500,
        }
    }
}

/// One variant of a track: its bitrate and how long its segments are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rendition {
    /// The AAC bitrate, in kbps.
    pub bitrate: u32,
    /// About how long each segment is.
    pub segment_duration: Duration,
}

impl Rendition {
    /// The rendition a request asks for: `bitrate` kbps (the highest offered
    /// when `None`) in segments of about `segment_duration` seconds
    /// ([`DEFAULT_SEGMENT_DURATION`] when `None`).
    ///
    /// # Errors
    ///
    /// * [`SegmentedError::BadRequest`] if the bitrate is 0, or the segment
    ///   duration is outside [`MIN_SEGMENT_DURATION`] to [`MAX_SEGMENT_DURATION`]
    pub fn new(
        bitrate: Option<u32>,
        segment_duration: Option<f64>,
    ) -> Result<Self, SegmentedError> {
        let bitrate = match bitrate {
            Some(bitrate) => validate_bitrate(bitrate)?,
            None => default_bitrates()[0],
        };
        Ok(Self {
            bitrate,
            segment_duration: parse_segment_duration(segment_duration)?,
        })
    }
}

/// The bitrates (kbps) offered when a request doesn't list them, highest first.
#[must_use]
pub fn default_bitrates() -> Vec<u32> {
    AudioFormat::Aac.bitrates().iter().rev().copied().collect()
}

/// The bitrates a request lists, comma separated (the defaults when `None`).
///
/// # Errors
///
/// * [`SegmentedError::BadRequest`] if a bitrate isn't a number above 0, or
///   there are none or more than [`MAX_BITRATES`]
pub fn parse_bitrates(list: Option<&str>) -> Result<Vec<u32>, SegmentedError> {
    let Some(list) = list else {
        return Ok(default_bitrates());
    };
    let mut bitrates = vec![];
    for value in list.split(',').map(str::trim).filter(|x| !x.is_empty()) {
        let bitrate = value
            .parse()
            .map_err(|_| SegmentedError::BadRequest(format!("Invalid bitrate: {value}")))?;
        let bitrate = validate_bitrate(bitrate)?;
        if !bitrates.contains(&bitrate) {
            bitrates.push(bitrate);
        }
    }
    if bitrates.is_empty() || bitrates.len() > MAX_BITRATES {
        return Err(SegmentedError::BadRequest(format!(
            "List 1 to {MAX_BITRATES} bitrates"
        )));
    }
    Ok(bitrates)
}

fn validate_bitrate(bitrate: u32) -> Result<u32, SegmentedError> {
    PlaybackQuality::new(AudioFormat::Aac)
        .with_bitrate(Some(bitrate))
        .validate()
        .map_err(|error| SegmentedError::BadRequest(error.to_string()))?;
    Ok(bitrate)
}

/// The segment duration a request asks for, in seconds
/// ([`DEFAULT_SEGMENT_DURATION`] when `None`).
///
/// # Errors
///
/// * [`SegmentedError::BadRequest`] if it is outside [`MIN_SEGMENT_DURATION`]
///   to [`MAX_SEGMENT_DURATION`]
pub fn parse_segment_duration(seconds: Option<f64>) -> Result<Duration, SegmentedError> {
    let Some(seconds) = seconds else {
        return Ok(DEFAULT_SEGMENT_DURATION);
    };
    Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|x| (MIN_SEGMENT_DURATION..=MAX_SEGMENT_DURATION).contains(x))
        .ok_or_else(|| {
            SegmentedError::BadRequest(format!(
                "The segment duration must be {} to {} seconds, not {seconds}",
                MIN_SEGMENT_DURATION.as_secs(),
                MAX_SEGMENT_DURATION.as_secs()
            ))
        })
}

/// How a track's audio sits in its encoded frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// Samples of silence the encoder put before the audio.
    pub priming: u32,
    /// How many samples (per channel) of audio there are, when the track's
    /// container states it.
    pub samples: Option<u64>,
}

impl Timing {
    /// How many frames the encoder makes of the audio, when its length is
    /// known: the priming and the audio, the last frame padded with silence.
    #[must_use]
    pub fn frames(&self) -> Option<usize> {
        let samples = self.samples? + u64::from(self.priming);
        usize::try_from(samples.div_ceil(u64::from(FRAME_SAMPLES))).ok()
    }
}

/// Where a track's frames are cut into segments: every segment but the last
/// holds the same whole number of frames.
///
/// The last segment holds at least a quarter of a segment: a shorter remainder
/// joins the segment before. So the last segment isn't left empty when the
/// encode comes out a few frames shorter than the track's stated length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentLayout {
    frame_count: usize,
    frames_per_segment: usize,
    sample_rate: u32,
}

impl SegmentLayout {
    /// `frame_count` frames at `sample_rate` in segments of the whole number of
    /// frames closest to `target`.
    #[must_use]
    pub fn new(frame_count: usize, sample_rate: u32, target: Duration) -> Self {
        let frame_millis = u128::from(FRAME_SAMPLES) * 1_000;
        let frames =
            (target.as_millis() * u128::from(sample_rate) + frame_millis / 2) / frame_millis;
        Self {
            frame_count,
            frames_per_segment: usize::try_from(frames).unwrap_or(usize::MAX).max(1),
            sample_rate,
        }
    }

    /// How many frames are cut into segments.
    #[must_use]
    pub const fn frame_count(&self) -> usize {
        self.frame_count
    }

    /// How many segments there are.
    #[must_use]
    pub const fn count(&self) -> usize {
        let whole = self.frame_count / self.frames_per_segment;
        let rest = self.frame_count % self.frames_per_segment;
        if rest == 0 || (whole > 0 && rest < self.frames_per_segment / 4) {
            whole
        } else {
            whole + 1
        }
    }

    /// The frames of segment `number` (from 1), if there is one.
    #[must_use]
    pub fn frames(&self, number: u64) -> Option<Range<usize>> {
        let index = usize::try_from(number.checked_sub(1)?).ok()?;
        if index >= self.count() {
            return None;
        }
        let start = index * self.frames_per_segment;
        let end = if index + 1 == self.count() {
            self.frame_count
        } else {
            start + self.frames_per_segment
        };
        Some(start..end)
    }

    /// Each segment's length, in samples.
    pub fn samples(&self) -> impl Iterator<Item = u64> + '_ {
        (1..=self.count() as u64).filter_map(|number| {
            self.frames(number)
                .map(|frames| frames.len() as u64 * u64::from(FRAME_SAMPLES))
        })
    }

    /// Each segment's duration.
    pub fn durations(&self) -> impl Iterator<Item = Duration> + '_ {
        self.samples()
            .map(|samples| adts::samples_duration(samples, self.sample_rate))
    }
}

/// `source` encoded at `bitrate` kbps: from the cache, or starting now.
#[must_use]
pub fn encoding(source: &MediaStreamSource, bitrate: u32) -> Arc<Encoding> {
    let quality = PlaybackQuality::new(AudioFormat::Aac).with_bitrate(Some(bitrate));
    let key = cache_key(source, quality);
    EncodedTracks::global().get_or_start(&key, || Encoding::start(source.clone(), quality))
}

/// The header of an encoding, and its segments of about `segment_duration`.
async fn layout(
    encoding: &Encoding,
    segment_duration: Duration,
) -> Result<(Header, SegmentLayout), SegmentedError> {
    let header = encoding.header().await?;
    let frames = encoding.frame_count().await?;
    let layout = SegmentLayout::new(frames, header.format.sample_rate, segment_duration);
    Ok((header, layout))
}

/// The key `source` encoded to `quality` is cached under.
///
/// The shared-run key names a library track by its id alone, which is only
/// unique within a profile: the same id in another profile's library is a
/// different file. An encode outlives the request that made it, so a local
/// track's key also names its file.
fn cache_key(source: &MediaStreamSource, quality: PlaybackQuality) -> String {
    let key = track_key(source, quality);
    match source {
        MediaStreamSource::LocalFilePath { path, .. } => format!("{key}:path:{path}"),
        MediaStreamSource::RemoteUrl { .. } | MediaStreamSource::Segmented { .. } => key,
    }
}

/// The HLS media playlist of `source` in `rendition`.
///
/// # Errors
///
/// * If the source can't be read or encoded
pub async fn hls_media_playlist(
    source: &MediaStreamSource,
    rendition: Rendition,
    request_query: &str,
) -> Result<String, SegmentedError> {
    let encoding = encoding(source, rendition.bitrate);
    let (_, layout) = layout(&encoding, rendition.segment_duration).await?;
    Ok(hls::media_playlist(
        &layout,
        rendition.bitrate,
        request_query,
    ))
}

/// The DASH manifest of `source` in `bitrates` (kbps, non-empty), in segments
/// of about `segment_duration`.
///
/// The segment timeline is the first bitrate's, whose encode starts if it
/// isn't cached; the other bitrates have the same segments.
///
/// # Errors
///
/// * [`SegmentedError::BadRequest`] if `bitrates` is empty
/// * If the source can't be read or encoded
pub async fn dash_manifest(
    source: &MediaStreamSource,
    bitrates: &[u32],
    segment_duration: Duration,
    request_query: &str,
) -> Result<String, SegmentedError> {
    let first = *bitrates
        .first()
        .ok_or_else(|| SegmentedError::BadRequest("No bitrates".to_string()))?;
    let encoding = encoding(source, first);
    let (header, layout) = layout(&encoding, segment_duration).await?;
    let format = header.format;
    let samples = header.timing.samples.unwrap_or_else(|| {
        (layout.frame_count() as u64 * u64::from(FRAME_SAMPLES))
            .saturating_sub(u64::from(header.timing.priming))
    });

    // `$` starts a template identifier, so the query's own are doubled
    let query =
        query::without(request_query, &[query::BITRATE, query::BITRATES]).replace('$', "$$");
    let suffix = if query.is_empty() {
        "?bitrate=$RepresentationID$".to_string()
    } else {
        format!("?{query}&bitrate=$RepresentationID$")
    };

    Ok(moosicbox_dash::Manifest {
        duration: adts::samples_duration(samples, format.sample_rate),
        min_buffer_time: segment_duration,
        mime_type: SEGMENT_CONTENT_TYPE.to_string(),
        sample_rate: format.sample_rate,
        channels: u16::from(format.channels),
        segments: moosicbox_dash::SegmentTemplate {
            timescale: u64::from(format.sample_rate),
            initialization: format!("init.mp4{suffix}"),
            media: format!("$Number$.m4s{suffix}"),
            start_number: 1,
            timeline: moosicbox_dash::SegmentTemplate::timeline(layout.samples()),
        },
        representations: bitrates
            .iter()
            .map(|bitrate| moosicbox_dash::Representation {
                id: bitrate.to_string(),
                bandwidth: u64::from(*bitrate) * 1_000,
                codecs: format.codecs(),
            })
            .collect(),
    }
    .to_xml())
}

/// The initialization segment of `source` at `bitrate` kbps.
///
/// # Errors
///
/// * If the source can't be read or encoded
pub async fn init_segment(
    source: &MediaStreamSource,
    bitrate: u32,
) -> Result<Bytes, SegmentedError> {
    let header = encoding(source, bitrate).header().await?;
    Ok(Bytes::from(fmp4::init_segment(
        header.format,
        &header.timing,
        header.bitrate,
    )))
}

/// Media segment `number` (from 1) of `source` in `rendition`, once its
/// frames are encoded.
///
/// # Errors
///
/// * [`SegmentedError::NotFound`] if there is no segment `number`
/// * If the source can't be read or encoded
pub async fn media_segment(
    source: &MediaStreamSource,
    rendition: Rendition,
    number: u64,
) -> Result<Bytes, SegmentedError> {
    let encoding = encoding(source, rendition.bitrate);
    let (_, layout) = layout(&encoding, rendition.segment_duration).await?;
    let range = layout.frames(number).ok_or(SegmentedError::NotFound)?;
    let sequence = u32::try_from(number).map_err(|_| SegmentedError::NotFound)?;
    let last = range.end == layout.frame_count();
    let first = range.start;
    let frames = encoding.frames(range, last).await?;
    Ok(Bytes::from(fmp4::media_segment(sequence, first, &frames)))
}

/// The query strings of the addresses in playlists and manifests.
mod query {
    use std::fmt::Write as _;

    pub const BITRATE: &str = "bitrate";
    pub const BITRATES: &str = "bitrates";

    /// `query` without the parameters named `names` (in any case).
    pub fn without(query: &str, names: &[&str]) -> String {
        query
            .split('&')
            .filter(|parameter| !parameter.is_empty())
            .filter(|parameter| {
                let name = parameter.split('=').next().unwrap_or_default();
                !names.iter().any(|x| x.eq_ignore_ascii_case(name))
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    /// `query` asking for `bitrate` (kbps) instead of any bitrates it asked for.
    pub fn with_bitrate(query: &str, bitrate: u32) -> String {
        let mut query = without(query, &[BITRATE, BITRATES]);
        if !query.is_empty() {
            query.push('&');
        }
        let _ = write!(query, "{BITRATE}={bitrate}");
        query
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_api::models::{MediaRef, StreamFormat};
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn cuts_segments_of_whole_frames_closest_to_the_target() {
        // 6 seconds at 44.1 kHz is 258.4 frames
        let layout = SegmentLayout::new(1_000, 44_100, Duration::from_secs(6));

        assert_eq!(layout.count(), 4);
        assert_eq!(layout.frames(1), Some(0..258));
        assert_eq!(layout.frames(4), Some(774..1_000));
        assert_eq!(layout.frames(0), None);
        assert_eq!(layout.frames(5), None);
        assert_eq!(
            layout.samples().collect::<Vec<_>>(),
            [258 * 1_024, 258 * 1_024, 258 * 1_024, 226 * 1_024]
        );
    }

    #[test]
    fn a_short_remainder_joins_the_last_segment() {
        // 4 segments of 258 frames and 40 more, under a quarter of a segment
        let layout = SegmentLayout::new(4 * 258 + 40, 44_100, Duration::from_secs(6));

        assert_eq!(layout.count(), 4);
        assert_eq!(layout.frames(3), Some(516..774));
        assert_eq!(layout.frames(4), Some(774..1_072));
        assert_eq!(layout.frames(5), None);
        assert_eq!(layout.samples().sum::<u64>(), 1_072 * 1_024);

        // A track shorter than a quarter of a segment is still one segment
        let layout = SegmentLayout::new(10, 44_100, Duration::from_secs(6));
        assert_eq!(layout.count(), 1);
        assert_eq!(layout.frames(1), Some(0..10));
    }

    #[test]
    fn counts_the_frames_of_the_priming_and_the_audio() {
        let timing = |samples| Timing {
            priming: 2_048,
            samples,
        };

        assert_eq!(timing(Some(88_200)).frames(), Some(89));
        assert_eq!(timing(Some(10 * 1_024 - 2_048)).frames(), Some(10));
        assert_eq!(timing(None).frames(), None);
    }

    #[test]
    fn a_short_target_still_holds_a_frame() {
        let layout = SegmentLayout::new(3, 8_000, Duration::from_millis(1));

        assert_eq!(layout.count(), 3);
    }

    #[test]
    fn keys_the_same_library_id_in_two_profiles_apart() {
        use moosicbox_music_models::{ApiSource, TrackApiSource, id::Id};

        let library_track = |path: &str| MediaStreamSource::LocalFilePath {
            path: path.to_string(),
            format: StreamFormat::from_audio_format(AudioFormat::Aac)
                .unwrap_or_else(StreamFormat::unknown_audio),
            media: MediaRef::track(Id::Number(7), TrackApiSource::Api(ApiSource::library())),
        };
        let quality = PlaybackQuality::new(AudioFormat::Aac).with_bitrate(Some(320));

        assert_ne!(
            cache_key(&library_track("/music/a.flac"), quality),
            cache_key(&library_track("/other/b.flac"), quality)
        );
        assert_eq!(
            cache_key(&library_track("/music/a.flac"), quality),
            cache_key(&library_track("/music/a.flac"), quality)
        );
    }

    #[test]
    fn replaces_the_bitrates_in_a_query() {
        assert_eq!(
            query::with_bitrate("type=TRACK&id=1&bitrates=320,128&moosicboxProfile=x", 128),
            "type=TRACK&id=1&moosicboxProfile=x&bitrate=128"
        );
        assert_eq!(query::with_bitrate("Bitrate=1", 320), "bitrate=320");
        assert_eq!(query::with_bitrate("", 320), "bitrate=320");
    }

    #[test]
    fn reads_the_bitrates_a_request_lists() {
        assert_eq!(parse_bitrates(Some("320, 128,320")).unwrap(), [320, 128]);
        assert_eq!(parse_bitrates(None).unwrap(), default_bitrates());
        assert!(parse_bitrates(Some("")).is_err());
        assert!(parse_bitrates(Some("fast")).is_err());
        assert!(parse_bitrates(Some("0")).is_err());
    }

    #[test]
    fn refuses_segment_durations_out_of_range() {
        assert_eq!(
            parse_segment_duration(None).unwrap(),
            DEFAULT_SEGMENT_DURATION
        );
        assert_eq!(
            parse_segment_duration(Some(2.5)).unwrap(),
            Duration::from_millis(2_500)
        );
        assert!(parse_segment_duration(Some(0.5)).is_err());
        assert!(parse_segment_duration(Some(31.0)).is_err());
        assert!(parse_segment_duration(Some(f64::NAN)).is_err());
    }
}
