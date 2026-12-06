//! Serializable tip-to-tail audio signal path summary for UI inspection.
//!
//! Represents every stage audio bytes travel through — from origin (local file,
//! Tidal, Qobuz) through optional server transcoding, transport, demux/decode,
//! DSP/resampling/gain, and finally the physical output device.

use alloc::{collections::BTreeMap, string::String, vec::Vec};

/// Overall signal fidelity classification, used for the live indicator dot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum SignalQuality {
    /// Nothing playing or playback is paused.
    #[default]
    Idle,
    /// Lossless source with no lossy transcoding, resampling, or DSP alteration.
    Lossless,
    /// Lossless source with DSP/processing (resampling, channel map, gain, crossfade).
    Enhanced,
    /// Lossy source or lossy transcoding along the path (MP3, AAC, Opus).
    HighQuality,
}

impl SignalQuality {
    /// Short human-readable label for badges and tooltips.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Lossless => "Lossless",
            Self::Enhanced => "Enhanced",
            Self::HighQuality => "High Quality",
        }
    }
}

/// Role of a single stage in the tip-to-tail signal chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum SignalStageKind {
    /// Raw audio origin (local file, Tidal, Qobuz, etc.).
    Origin,
    /// Server-side processing (passthrough or transcoding before HTTP delivery).
    Server,
    /// Byte transport (local file I/O or HTTP range stream + cache).
    Transport,
    /// Container demuxer (FLAC, MP4, Ogg, MP3, ...).
    Demux,
    /// Codec decoder producing PCM frames.
    Decode,
    /// Automatic format conversion (resampler, channel map, sample format).
    Convert,
    /// DSP / mixing / sequencing / volume gain.
    Dsp,
    /// Physical or network audio output sink.
    Output,
}

/// One stage in the audio signal path.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct SignalStage {
    /// Stage role.
    pub kind: SignalStageKind,
    /// Concise stage name (e.g. `"Tidal Source"`, `"Rubato Resampler"`).
    pub title: String,
    /// Compact technical subtitle (e.g. `"FLAC · 44.1 kHz · 16-bit · Stereo"`).
    pub subtitle: String,
    /// Optional short status badge (e.g. `"LOSSLESS"`, `"CACHED"`, `"RESAMPLED"`).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub badge: Option<String>,
    /// Whether this stage is shown in the compact popover summary (true) or only
    /// in the expanded full-details modal (false).
    pub summary: bool,
    /// Detailed key-value telemetry for the full-details inspector modal.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "BTreeMap::is_empty")
    )]
    pub details: BTreeMap<String, String>,
}

impl SignalStage {
    /// Creates a new signal stage included in the compact popover summary.
    #[must_use]
    pub fn new(
        kind: SignalStageKind,
        title: impl Into<String>,
        subtitle: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            title: title.into(),
            subtitle: subtitle.into(),
            badge: None,
            summary: true,
            details: BTreeMap::new(),
        }
    }

    /// Attaches a short status badge.
    #[must_use]
    pub fn with_badge(mut self, badge: impl Into<String>) -> Self {
        self.badge = Some(badge.into());
        self
    }

    /// Marks whether this stage appears in the compact popover (`true`) or only
    /// in the expanded full-details modal (`false`).
    #[must_use]
    pub const fn with_summary(mut self, summary: bool) -> Self {
        self.summary = summary;
        self
    }

    /// Adds a key-value detail entry.
    #[must_use]
    pub fn with_detail(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.details.insert(key.into(), value.into());
        self
    }
}

/// Complete tip-to-tail audio signal path for the active playback session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct SignalPath {
    /// True when audio is actively playing (not paused or stopped).
    pub live: bool,
    /// Overall fidelity classification for the indicator dot.
    pub quality: SignalQuality,
    /// Where playback is currently running (e.g. `"This device (Bundled)"` or `"MoosicBox Server"`).
    pub playback_target: String,
    /// Currently playing track summary (`"Title — Artist"`), if any.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub track_summary: Option<String>,
    /// Compact technical format summary (e.g. `"FLAC 44.1 kHz / 16-bit → 48 kHz / F32"`).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub format_summary: Option<String>,
    /// Ordered tip-to-tail stages from raw origin bytes to output device(s).
    pub stages: Vec<SignalStage>,
}
