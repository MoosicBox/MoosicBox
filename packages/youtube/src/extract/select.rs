//! Choosing the format to play: a pure function of a video's formats, the
//! requested quality, and the preferred audio format.
//!
//! * Only formats the server can stream directly count: plain HTTPS, not DRM
//!   protected (HLS and DASH manifests, SABR-only formats without a URL, and
//!   storyboards are skipped)
//! * Without video (`VideoPreference::None`), audio-only formats win. Among
//!   them, the original audio track (the highest language preference) wins
//!   over dubs, the preferred codec over the other ([`PreferredAudioFormat`];
//!   `AUTO` prefers Opus, which beats AAC at every bitrate `YouTube` serves),
//!   and the plain variant over the dynamic-range-compressed ("DRC") one.
//!   Then the tier picks the best bitrate at or below its ceiling
//!   ([`tier_ceiling`]), or the lowest bitrate when every format is above it.
//! * With no audio-only format (some age-restricted videos only offer
//!   itag 18), the lowest muxed format is the fallback: its audio is
//!   demuxed
//! * With video wanted, the tallest muxed format the preference allows wins
//!   (only a muxed format carries both in one stream), falling back to the
//!   lowest muxed format, then to the audio rules

use std::cmp::Reverse;

use moosicbox_media_models::{AudioCodec, AudioQualityTier, MediaQualityRequest};
use moosicbox_youtube_models::{config::PreferredAudioFormat, extract::ExtractedFormat};

/// The highest audio bitrate (bits per second) `tier` asks for, if any.
///
/// `LOW` is lossy at up to 160 kbps, `STANDARD` at up to 320 kbps, and
/// the lossless tiers take the best `YouTube` has (it serves no lossless
/// audio).
#[must_use]
pub const fn tier_ceiling(tier: AudioQualityTier) -> Option<u32> {
    match tier {
        AudioQualityTier::Low => Some(160_000),
        AudioQualityTier::Standard => Some(320_000),
        AudioQualityTier::Lossless | AudioQualityTier::HiRes | AudioQualityTier::Highest => None,
    }
}

/// The format of `formats` to play for `request`, preferring `preferred`
/// among audio-only formats. `None` when no format can be streamed directly.
#[must_use]
pub fn select_format(
    formats: &[ExtractedFormat],
    request: MediaQualityRequest,
    preferred: PreferredAudioFormat,
) -> Option<&ExtractedFormat> {
    let playable: Vec<&ExtractedFormat> = formats
        .iter()
        .filter(|format| format.is_direct() && !format.url.is_empty())
        .collect();

    if request.video.wants_video() {
        let tallest = playable
            .iter()
            .copied()
            .filter(|format| {
                format.is_muxed()
                    && format
                        .height()
                        .is_some_and(|height| request.video.allows_height(height))
            })
            .max_by_key(|format| muxed_rank(format));
        if let Some(format) = tallest.or_else(|| lowest_muxed(&playable)) {
            return Some(format);
        }
    }

    let audio_only: Vec<&ExtractedFormat> = playable
        .iter()
        .copied()
        .filter(|format| format.is_audio_only())
        .collect();
    if audio_only.is_empty() {
        return lowest_muxed(&playable);
    }

    select_audio(audio_only, request.audio, preferred)
}

/// The best of the audio-only `formats` for `tier`.
fn select_audio(
    formats: Vec<&ExtractedFormat>,
    tier: AudioQualityTier,
    preferred: PreferredAudioFormat,
) -> Option<&ExtractedFormat> {
    let language = formats
        .iter()
        .map(|format| language_rank(format))
        .max()
        .unwrap_or(i32::MIN);
    let formats = keep(formats, |format| language_rank(format) == language);

    let codec = match preferred {
        PreferredAudioFormat::Auto | PreferredAudioFormat::Opus => AudioCodec::Opus,
        PreferredAudioFormat::Aac => AudioCodec::Aac,
    };
    let formats = keep(formats, |format| format.format.audio_codec() == Some(codec));
    let formats = keep(formats, |format| !format.is_drc);

    let bitrate = |format: &ExtractedFormat| format.audio_bitrate().unwrap_or(0);
    let rank = |format: &&ExtractedFormat| (bitrate(format), Reverse(format.itag));
    match tier_ceiling(tier) {
        Some(ceiling) => {
            let within = formats
                .iter()
                .copied()
                .filter(|format| bitrate(format) <= ceiling)
                .max_by_key(rank);
            within.or_else(|| {
                formats
                    .iter()
                    .copied()
                    .min_by_key(|format| (bitrate(format), format.itag))
            })
        }
        None => formats.into_iter().max_by_key(rank),
    }
}

/// `formats` narrowed to those `wanted` accepts, unless it accepts none.
fn keep(
    formats: Vec<&ExtractedFormat>,
    wanted: impl Fn(&ExtractedFormat) -> bool,
) -> Vec<&ExtractedFormat> {
    if formats.iter().any(|format| wanted(format)) {
        formats
            .into_iter()
            .filter(|format| wanted(format))
            .collect()
    } else {
        formats
    }
}

/// How much the audio's language is preferred (unknown ranks lowest).
fn language_rank(format: &ExtractedFormat) -> i32 {
    format.language_preference.unwrap_or(i32::MIN)
}

/// Taller, then better audio, then the lower itag.
fn muxed_rank(format: &ExtractedFormat) -> (u32, u32, Reverse<u32>) {
    (
        format.height().unwrap_or(0),
        format.audio_bitrate().unwrap_or(0),
        Reverse(format.itag),
    )
}

/// The shortest muxed format.
fn lowest_muxed<'a>(formats: &[&'a ExtractedFormat]) -> Option<&'a ExtractedFormat> {
    formats
        .iter()
        .copied()
        .filter(|format| format.is_muxed())
        .min_by_key(|format| {
            (
                format.height().unwrap_or(u32::MAX),
                format.audio_bitrate().unwrap_or(0),
                format.itag,
            )
        })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use moosicbox_media_models::{
        AudioStreamInfo, ContainerFormat, StreamFormat, VideoCodec, VideoPreference,
        VideoStreamInfo,
    };
    use moosicbox_youtube_models::extract::StreamProtocol;
    use pretty_assertions::assert_eq;

    use super::*;

    struct Spec {
        id: &'static str,
        codec: Option<AudioCodec>,
        kbps: Option<u32>,
        height: Option<u32>,
    }

    const fn audio(id: &'static str, codec: AudioCodec, kbps: u32) -> Spec {
        Spec {
            id,
            codec: Some(codec),
            kbps: Some(kbps),
            height: None,
        }
    }

    const fn muxed(id: &'static str, kbps: Option<u32>, height: u32) -> Spec {
        Spec {
            id,
            codec: Some(AudioCodec::Aac),
            kbps,
            height: Some(height),
        }
    }

    const fn video_only(id: &'static str, height: u32) -> Spec {
        Spec {
            id,
            codec: None,
            kbps: None,
            height: Some(height),
        }
    }

    fn format(spec: &Spec) -> ExtractedFormat {
        let container = match spec.codec {
            Some(AudioCodec::Opus) => ContainerFormat::WebM,
            _ => ContainerFormat::Mp4,
        };
        let itag = spec.id.split('-').next().unwrap().parse().unwrap();
        ExtractedFormat {
            format_id: spec.id.to_string(),
            itag,
            url: format!("https://example.com/{}", spec.id),
            protocol: StreamProtocol::Https,
            manifest_url: None,
            headers: BTreeMap::new(),
            format: StreamFormat {
                container,
                audio: spec.codec.map(|codec| AudioStreamInfo {
                    bitrate: spec.kbps.map(|kbps| kbps * 1_000),
                    ..AudioStreamInfo::new(codec)
                }),
                video: spec.height.map(|height| VideoStreamInfo {
                    height: Some(height),
                    ..VideoStreamInfo::new(VideoCodec::H264)
                }),
            },
            filesize: None,
            http_chunk_size: None,
            language: None,
            language_preference: Some(-1),
            is_drc: spec.id.ends_with("-drc"),
            has_drm: false,
            note: None,
            expires_at: None,
            available_at: None,
        }
    }

    fn formats(specs: &[Spec]) -> Vec<ExtractedFormat> {
        specs.iter().map(format).collect()
    }

    fn pick(
        formats: &[ExtractedFormat],
        request: impl Into<MediaQualityRequest>,
        preferred: PreferredAudioFormat,
    ) -> Option<&str> {
        select_format(formats, request.into(), preferred).map(|format| format.format_id.as_str())
    }

    fn youtube() -> Vec<ExtractedFormat> {
        formats(&[
            audio("139", AudioCodec::Aac, 49),
            audio("249", AudioCodec::Opus, 50),
            audio("250", AudioCodec::Opus, 66),
            audio("140-drc", AudioCodec::Aac, 130),
            audio("251-drc", AudioCodec::Opus, 132),
            audio("140", AudioCodec::Aac, 130),
            audio("251", AudioCodec::Opus, 131),
            video_only("137", 1080),
            muxed("18", None, 360),
        ])
    }

    #[test]
    fn tiers_cap_lossy_bitrates() {
        assert_eq!(tier_ceiling(AudioQualityTier::Low), Some(160_000));
        assert_eq!(tier_ceiling(AudioQualityTier::Standard), Some(320_000));
        for tier in [
            AudioQualityTier::Lossless,
            AudioQualityTier::HiRes,
            AudioQualityTier::Highest,
        ] {
            assert_eq!(tier_ceiling(tier), None);
        }
    }

    #[test]
    fn audio_prefers_the_configured_codec_and_skips_drc() {
        let formats = youtube();
        for tier in AudioQualityTier::ALL {
            assert_eq!(
                pick(&formats, tier, PreferredAudioFormat::Auto),
                Some("251")
            );
            assert_eq!(
                pick(&formats, tier, PreferredAudioFormat::Opus),
                Some("251")
            );
            assert_eq!(pick(&formats, tier, PreferredAudioFormat::Aac), Some("140"));
        }
    }

    #[test]
    fn a_missing_codec_falls_back_to_the_other() {
        let aac_only = formats(&[
            audio("139", AudioCodec::Aac, 49),
            audio("140", AudioCodec::Aac, 130),
        ]);
        assert_eq!(
            pick(
                &aac_only,
                AudioQualityTier::Highest,
                PreferredAudioFormat::Opus
            ),
            Some("140")
        );
        let drc_only = formats(&[audio("251-drc", AudioCodec::Opus, 132)]);
        assert_eq!(
            pick(
                &drc_only,
                AudioQualityTier::Highest,
                PreferredAudioFormat::Auto
            ),
            Some("251-drc")
        );
    }

    #[test]
    fn tiers_pick_the_best_at_or_below_their_ceiling() {
        let premium = formats(&[
            audio("250", AudioCodec::Opus, 66),
            audio("251", AudioCodec::Opus, 131),
            audio("774", AudioCodec::Opus, 256),
            audio("338", AudioCodec::Opus, 480),
        ]);
        let pick_tier = |tier| pick(&premium, tier, PreferredAudioFormat::Auto);
        assert_eq!(pick_tier(AudioQualityTier::Low), Some("251"));
        assert_eq!(pick_tier(AudioQualityTier::Standard), Some("774"));
        assert_eq!(pick_tier(AudioQualityTier::Lossless), Some("338"));
        assert_eq!(pick_tier(AudioQualityTier::Highest), Some("338"));

        // Every format above the ceiling: the lowest one.
        let rich = formats(&[
            audio("774", AudioCodec::Opus, 256),
            audio("338", AudioCodec::Opus, 480),
        ]);
        assert_eq!(
            pick(&rich, AudioQualityTier::Low, PreferredAudioFormat::Auto),
            Some("774")
        );
    }

    #[test]
    fn the_original_audio_track_wins_over_dubs() {
        let mut formats = formats(&[
            audio("251-0", AudioCodec::Opus, 140),
            audio("251-1", AudioCodec::Opus, 131),
            audio("140-1", AudioCodec::Aac, 130),
        ]);
        formats[0].language = Some("de".into());
        formats[1].language = Some("en".into());
        formats[1].language_preference = Some(10);
        formats[2].language = Some("en".into());
        formats[2].language_preference = Some(10);
        assert_eq!(
            pick(
                &formats,
                AudioQualityTier::Highest,
                PreferredAudioFormat::Auto
            ),
            Some("251-1")
        );
        assert_eq!(
            pick(
                &formats,
                AudioQualityTier::Highest,
                PreferredAudioFormat::Aac
            ),
            Some("140-1")
        );
    }

    #[test]
    fn without_audio_only_formats_the_lowest_muxed_one_plays() {
        let formats = formats(&[
            video_only("137", 1080),
            muxed("22", Some(192), 720),
            muxed("18", Some(96), 360),
        ]);
        assert_eq!(
            pick(
                &formats,
                AudioQualityTier::Highest,
                PreferredAudioFormat::Auto
            ),
            Some("18")
        );
    }

    #[test]
    fn formats_the_server_cant_stream_are_skipped() {
        let mut formats = youtube();
        for format in &mut formats {
            if format.itag == 251 {
                format.protocol = StreamProtocol::Hls;
            }
            if format.itag == 250 {
                format.has_drm = true;
            }
            if format.itag == 140 {
                format.url = String::new();
            }
        }
        assert_eq!(
            pick(
                &formats,
                AudioQualityTier::Highest,
                PreferredAudioFormat::Auto
            ),
            Some("249")
        );
        assert_eq!(
            pick(
                &formats,
                AudioQualityTier::Highest,
                PreferredAudioFormat::Aac
            ),
            Some("139")
        );

        let unplayable = formats
            .into_iter()
            .map(|mut format| {
                format.protocol = StreamProtocol::Hls;
                format
            })
            .collect::<Vec<_>>();
        assert_eq!(
            pick(
                &unplayable,
                AudioQualityTier::Highest,
                PreferredAudioFormat::Auto
            ),
            None
        );
        assert_eq!(
            pick(&[], AudioQualityTier::Highest, PreferredAudioFormat::Auto),
            None
        );
        // Video-only formats are never chosen for audio.
        assert_eq!(
            pick(
                &self::formats(&[video_only("137", 1080)]),
                AudioQualityTier::Highest,
                PreferredAudioFormat::Auto
            ),
            None
        );
    }

    #[test]
    fn video_requests_pick_the_tallest_allowed_muxed_format() {
        let formats = formats(&[
            audio("251", AudioCodec::Opus, 131),
            video_only("137", 1080),
            muxed("22", Some(192), 720),
            muxed("18", Some(96), 360),
        ]);
        let with = |video| {
            pick(
                &formats,
                MediaQualityRequest::audio_only(AudioQualityTier::Highest).with_video(video),
                PreferredAudioFormat::Auto,
            )
        };
        assert_eq!(with(VideoPreference::Best), Some("22"));
        assert_eq!(with(VideoPreference::MaxHeight(720)), Some("22"));
        assert_eq!(with(VideoPreference::MaxHeight(480)), Some("18"));
        // Nothing short enough: the lowest muxed format.
        assert_eq!(with(VideoPreference::MaxHeight(144)), Some("18"));

        // No muxed format at all: the audio rules.
        let audio_only = self::formats(&[audio("251", AudioCodec::Opus, 131)]);
        assert_eq!(
            pick(
                &audio_only,
                MediaQualityRequest::default().with_video(VideoPreference::Best),
                PreferredAudioFormat::Auto
            ),
            Some("251")
        );
    }
}
