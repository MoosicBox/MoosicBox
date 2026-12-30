//! Media playlists: the segments of one rendition.

use std::fmt::Write as _;

use moosicbox_video_pipeline_models::Timestamp;

use crate::{
    VERSION,
    error::Error,
    text::{quoted, uri_line},
};

/// The segments of one rendition of a whole title (video on demand).
///
/// Every segment is fragmented MP4 that starts with a keyframe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaPlaylist {
    /// The init segment (`EXT-X-MAP`).
    pub init_uri: String,
    /// The segments in order.
    pub segments: Vec<Segment>,
}

/// One segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// The segment's file.
    pub uri: String,
    /// How long it lasts.
    pub duration: Timestamp,
}

impl Segment {
    /// The segment at `uri` that lasts `duration`.
    #[must_use]
    pub fn new(uri: impl Into<String>, duration: Timestamp) -> Self {
        Self {
            uri: uri.into(),
            duration,
        }
    }
}

impl MediaPlaylist {
    /// The text of the playlist.
    ///
    /// # Errors
    ///
    /// * If there are no segments, or one lasts no time or less, or is too long
    /// * If a URI is empty, or has characters a playlist cannot hold
    pub fn render(&self) -> Result<String, Error> {
        if self.segments.is_empty() {
            return Err(Error::Invalid("a rendition without segments"));
        }
        let mut entries = String::new();
        let mut target = 1;
        for segment in &self.segments {
            let micros = segment
                .duration
                .as_duration()
                .and_then(|x| u64::try_from((x.as_nanos() + 500) / 1_000).ok())
                .filter(|x| *x != 0)
                .ok_or(Error::Invalid("a segment's duration is not positive"))?;
            // Durations may exceed the target by less than half a second
            target = target.max((micros + 500_000) / 1_000_000);
            // Writing to a string does not fail
            let _ = writeln!(
                entries,
                "#EXTINF:{}.{:06},\n{}",
                micros / 1_000_000,
                micros % 1_000_000,
                uri_line("segment URI", &segment.uri)?
            );
        }
        let init = quoted("init segment URI", &self.init_uri)?;
        Ok(format!(
            "#EXTM3U\n\
             #EXT-X-VERSION:{VERSION}\n\
             #EXT-X-TARGETDURATION:{target}\n\
             #EXT-X-MEDIA-SEQUENCE:0\n\
             #EXT-X-PLAYLIST-TYPE:VOD\n\
             #EXT-X-INDEPENDENT-SEGMENTS\n\
             #EXT-X-MAP:URI=\"{init}\"\n\
             {entries}\
             #EXT-X-ENDLIST\n"
        ))
    }
}
