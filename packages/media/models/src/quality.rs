//! What quality to resolve a source at.
//!
//! [`MediaQualityRequest`] replaces the FLAC-named `TrackAudioQuality`: an audio tier, and
//! whether (and how much) video to fetch. Players ask for [`VideoPreference::None`] until
//! video playback exists.

use std::str::FromStr;

use moosicbox_json_utils::{ParseError, ToValueType};
use serde::{Deserialize, Serialize};
use strum_macros::{AsRefStr, EnumString};

/// How good the audio should be. Each source maps the tiers onto what it offers, picking
/// the best it has at or below the tier.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    EnumString,
    AsRefStr,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum AudioQualityTier {
    /// Lossy at a low bitrate (around 96 to 160 kbps).
    Low,
    /// Lossy at a high bitrate (around 256 to 320 kbps).
    Standard,
    /// Lossless at CD quality (16-bit, 44.1 kHz).
    Lossless,
    /// Lossless high resolution (24-bit, up to 96 kHz).
    HiRes,
    /// The best the source has.
    #[default]
    Highest,
}

impl std::fmt::Display for AudioQualityTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

impl AudioQualityTier {
    /// Every tier, lowest first.
    pub const ALL: [Self; 5] = [
        Self::Low,
        Self::Standard,
        Self::Lossless,
        Self::HiRes,
        Self::Highest,
    ];

    /// Whether the tier asks for lossless audio.
    #[must_use]
    pub const fn is_lossless(self) -> bool {
        matches!(self, Self::Lossless | Self::HiRes | Self::Highest)
    }
}

impl ToValueType<AudioQualityTier> for &serde_json::Value {
    /// Reads a tier name from a JSON string.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not a tier's name
    fn to_value_type(self) -> Result<AudioQualityTier, ParseError> {
        let value = self
            .as_str()
            .ok_or_else(|| ParseError::ConvertType("AudioQualityTier".into()))?;
        value
            .parse()
            .map_err(|_| ParseError::ConvertType(format!("AudioQualityTier: {value}")))
    }
}

/// Whether to fetch video, and how much.
///
/// Written as `NONE`, `BEST`, or `MAX_HEIGHT:<pixels>` (in JSON and query strings alike).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VideoPreference {
    /// Audio only.
    #[default]
    None,
    /// Video no taller than this many pixels.
    MaxHeight(u32),
    /// The best video the source has.
    Best,
}

impl VideoPreference {
    /// Whether any video is wanted.
    #[must_use]
    pub const fn wants_video(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Whether a video stream `height` pixels tall is acceptable.
    #[must_use]
    pub const fn allows_height(self, height: u32) -> bool {
        match self {
            Self::None => false,
            Self::MaxHeight(max) => height <= max,
            Self::Best => true,
        }
    }
}

impl std::fmt::Display for VideoPreference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("NONE"),
            Self::MaxHeight(height) => write!(f, "MAX_HEIGHT:{height}"),
            Self::Best => f.write_str("BEST"),
        }
    }
}

/// A string that isn't `NONE`, `BEST`, or `MAX_HEIGHT:<pixels>`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Invalid video preference: '{0}'")]
pub struct ParseVideoPreferenceError(pub String);

impl FromStr for VideoPreference {
    type Err = ParseVideoPreferenceError;

    /// Parses `NONE`, `BEST`, or `MAX_HEIGHT:<pixels>`.
    ///
    /// # Errors
    ///
    /// * If the string is none of those
    /// * If the height isn't a whole number of pixels above 0
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "NONE" => Ok(Self::None),
            "BEST" => Ok(Self::Best),
            _ => value
                .strip_prefix("MAX_HEIGHT:")
                .and_then(|height| height.parse::<u32>().ok())
                .filter(|height| *height > 0)
                .map(Self::MaxHeight)
                .ok_or_else(|| ParseVideoPreferenceError(value.to_string())),
        }
    }
}

impl Serialize for VideoPreference {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for VideoPreference {
    /// Deserializes `"NONE"`, `"BEST"`, or `"MAX_HEIGHT:<pixels>"`.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not a video preference (see [`VideoPreference::from_str`])
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(feature = "openapi")]
impl utoipa::PartialSchema for VideoPreference {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        <String as utoipa::PartialSchema>::schema()
    }
}

#[cfg(feature = "openapi")]
impl utoipa::ToSchema for VideoPreference {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("VideoPreference")
    }
}

/// The quality to resolve a source at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MediaQualityRequest {
    /// The audio tier.
    pub audio: AudioQualityTier,
    /// Whether to fetch video.
    #[serde(default)]
    pub video: VideoPreference,
}

impl MediaQualityRequest {
    /// Audio at `audio`, no video: what players ask for.
    #[must_use]
    pub const fn audio_only(audio: AudioQualityTier) -> Self {
        Self {
            audio,
            video: VideoPreference::None,
        }
    }

    /// This request with `video`.
    #[must_use]
    pub const fn with_video(mut self, video: VideoPreference) -> Self {
        self.video = video;
        self
    }
}

impl From<AudioQualityTier> for MediaQualityRequest {
    fn from(value: AudioQualityTier) -> Self {
        Self::audio_only(value)
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test_log::test]
    fn tiers_order_lowest_first_and_name_themselves() {
        let mut sorted = AudioQualityTier::ALL;
        sorted.sort();
        assert_eq!(sorted, AudioQualityTier::ALL);
        assert_eq!(AudioQualityTier::default(), AudioQualityTier::Highest);
        for (tier, name, lossless) in [
            (AudioQualityTier::Low, "LOW", false),
            (AudioQualityTier::Standard, "STANDARD", false),
            (AudioQualityTier::Lossless, "LOSSLESS", true),
            (AudioQualityTier::HiRes, "HI_RES", true),
            (AudioQualityTier::Highest, "HIGHEST", true),
        ] {
            assert_eq!(tier.to_string(), name);
            assert_eq!(name.parse::<AudioQualityTier>().unwrap(), tier);
            assert_eq!(serde_json::to_string(&tier).unwrap(), format!("\"{name}\""));
            assert_eq!(tier.is_lossless(), lossless, "{tier}");
        }
        // The old names are not tiers.
        assert!("FLAC_HIGHEST_RES".parse::<AudioQualityTier>().is_err());
        assert!(serde_json::from_str::<AudioQualityTier>("\"FLAC_LOSSLESS\"").is_err());
    }

    #[test_log::test]
    fn tiers_read_from_json_strings() {
        let tier: AudioQualityTier = (&serde_json::json!("HI_RES")).to_value_type().unwrap();
        assert_eq!(tier, AudioQualityTier::HiRes);
        for invalid in [
            serde_json::json!("FLAC_HIGHEST_RES"),
            serde_json::json!(3),
            serde_json::Value::Null,
        ] {
            assert!(
                ToValueType::<AudioQualityTier>::to_value_type(&invalid).is_err(),
                "{invalid}"
            );
        }
    }

    #[test_log::test]
    fn video_preferences_read_and_write_as_strings() {
        for (preference, text) in [
            (VideoPreference::None, "NONE"),
            (VideoPreference::Best, "BEST"),
            (VideoPreference::MaxHeight(720), "MAX_HEIGHT:720"),
        ] {
            assert_eq!(preference.to_string(), text);
            assert_eq!(text.parse::<VideoPreference>().unwrap(), preference);
            let json = serde_json::to_string(&preference).unwrap();
            assert_eq!(json, format!("\"{text}\""));
            assert_eq!(
                serde_json::from_str::<VideoPreference>(&json).unwrap(),
                preference
            );
        }
        for invalid in [
            "",
            "none",
            "MAX_HEIGHT",
            "MAX_HEIGHT:",
            "MAX_HEIGHT:0",
            "MAX_HEIGHT:-1",
            "MAX_HEIGHT:7.5",
            "720",
        ] {
            assert_eq!(
                invalid.parse::<VideoPreference>(),
                Err(ParseVideoPreferenceError(invalid.into())),
                "{invalid}"
            );
        }
        let error = serde_json::from_str::<VideoPreference>("\"BIG\"").unwrap_err();
        assert!(error.to_string().contains("'BIG'"), "{error}");
        assert!(serde_json::from_str::<VideoPreference>("720").is_err());
    }

    #[test_log::test]
    fn video_preferences_bound_the_height() {
        assert!(!VideoPreference::None.wants_video());
        assert!(VideoPreference::Best.wants_video());
        assert!(VideoPreference::MaxHeight(480).wants_video());
        assert!(!VideoPreference::None.allows_height(144));
        assert!(VideoPreference::Best.allows_height(4320));
        assert!(VideoPreference::MaxHeight(720).allows_height(720));
        assert!(!VideoPreference::MaxHeight(720).allows_height(1080));
    }

    #[test_log::test]
    fn requests_default_to_the_best_audio_and_no_video() {
        let request = MediaQualityRequest::default();
        assert_eq!(
            request,
            MediaQualityRequest::audio_only(AudioQualityTier::Highest)
        );
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({"audio": "HIGHEST", "video": "NONE"})
        );
        // A request without video is audio only.
        assert_eq!(
            serde_json::from_str::<MediaQualityRequest>(r#"{"audio":"LOW"}"#).unwrap(),
            AudioQualityTier::Low.into()
        );
        let video = MediaQualityRequest::audio_only(AudioQualityTier::Standard)
            .with_video(VideoPreference::MaxHeight(360));
        let json = serde_json::to_string(&video).unwrap();
        assert_eq!(json, r#"{"audio":"STANDARD","video":"MAX_HEIGHT:360"}"#);
        assert_eq!(
            serde_json::from_str::<MediaQualityRequest>(&json).unwrap(),
            video
        );
        assert!(serde_json::from_str::<MediaQualityRequest>(r#"{"video":"NONE"}"#).is_err());
    }
}
