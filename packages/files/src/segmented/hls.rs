//! HLS playlists: a multivariant playlist of a track's bitrates, and a media
//! playlist of one bitrate's fMP4 segments.

use std::fmt::Write as _;

use super::{SegmentLayout, query};

/// The codec every variant is in (AAC-LC).
const CODECS: &str = "mp4a.40.2";

/// The multivariant playlist listing `bitrates` (kbps), each a media playlist
/// at `media.m3u8` with the request's `query` and its bitrate.
#[must_use]
pub fn master_playlist(bitrates: &[u32], request_query: &str) -> String {
    let mut playlist = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    for bitrate in bitrates {
        let average = u64::from(*bitrate) * 1_000;
        // The container adds a little to the audio's bitrate
        let peak = average + average / 20;
        let _ = writeln!(
            playlist,
            "#EXT-X-STREAM-INF:BANDWIDTH={peak},AVERAGE-BANDWIDTH={average},CODECS=\"{CODECS}\""
        );
        let _ = writeln!(
            playlist,
            "media.m3u8?{}",
            query::with_bitrate(request_query, *bitrate)
        );
    }
    playlist
}

/// The media playlist of `layout`'s segments at `bitrate` (kbps): `init.mp4`
/// and the numbered `.m4s` segments, each with the request's `query`.
#[must_use]
pub fn media_playlist(layout: &SegmentLayout, bitrate: u32, request_query: &str) -> String {
    let suffix = format!("?{}", query::with_bitrate(request_query, bitrate));
    // Every segment's duration, rounded up to whole seconds, fits in the target
    let target = layout
        .durations()
        .map(|duration| duration.as_secs() + u64::from(duration.subsec_nanos() > 0))
        .max()
        .unwrap_or(1)
        .max(1);

    let mut playlist = String::from("#EXTM3U\n#EXT-X-VERSION:7\n");
    let _ = writeln!(playlist, "#EXT-X-TARGETDURATION:{target}");
    playlist.push_str("#EXT-X-MEDIA-SEQUENCE:1\n");
    playlist.push_str("#EXT-X-PLAYLIST-TYPE:VOD\n");
    playlist.push_str("#EXT-X-INDEPENDENT-SEGMENTS\n");
    let _ = writeln!(playlist, "#EXT-X-MAP:URI=\"init.mp4{suffix}\"");
    for (duration, number) in layout.durations().zip(1..) {
        let _ = writeln!(playlist, "#EXTINF:{:.6},", duration.as_secs_f64());
        let _ = writeln!(playlist, "{number}.m4s{suffix}");
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    playlist
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn lists_a_media_playlist_per_bitrate() {
        let playlist = master_playlist(&[320, 128], "type=TRACK&id=1&bitrates=320,128");

        assert_eq!(
            playlist,
            "#EXTM3U\n\
             #EXT-X-VERSION:7\n\
             #EXT-X-INDEPENDENT-SEGMENTS\n\
             #EXT-X-STREAM-INF:BANDWIDTH=336000,AVERAGE-BANDWIDTH=320000,CODECS=\"mp4a.40.2\"\n\
             media.m3u8?type=TRACK&id=1&bitrate=320\n\
             #EXT-X-STREAM-INF:BANDWIDTH=134400,AVERAGE-BANDWIDTH=128000,CODECS=\"mp4a.40.2\"\n\
             media.m3u8?type=TRACK&id=1&bitrate=128\n"
        );
    }

    #[test]
    fn lists_the_segments_of_one_bitrate() {
        // 5 frames of 1024 samples at 1024 Hz, in segments of 2 frames
        let layout = SegmentLayout::new(5, 1_024, Duration::from_secs(2));

        let playlist = media_playlist(&layout, 128, "type=TRACK&id=1");

        assert_eq!(
            playlist,
            "#EXTM3U\n\
             #EXT-X-VERSION:7\n\
             #EXT-X-TARGETDURATION:2\n\
             #EXT-X-MEDIA-SEQUENCE:1\n\
             #EXT-X-PLAYLIST-TYPE:VOD\n\
             #EXT-X-INDEPENDENT-SEGMENTS\n\
             #EXT-X-MAP:URI=\"init.mp4?type=TRACK&id=1&bitrate=128\"\n\
             #EXTINF:2.000000,\n\
             1.m4s?type=TRACK&id=1&bitrate=128\n\
             #EXTINF:2.000000,\n\
             2.m4s?type=TRACK&id=1&bitrate=128\n\
             #EXTINF:1.000000,\n\
             3.m4s?type=TRACK&id=1&bitrate=128\n\
             #EXT-X-ENDLIST\n"
        );
    }
}
