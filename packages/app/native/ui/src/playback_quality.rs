//! Playback quality UI components.
//!
//! This module provides the dialog for choosing the audio format playback is
//! transcoded to, and the bitrate (MP3, AAC, Opus) or compression level (FLAC) to
//! encode it at.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_music_models::{AudioFormat, MAX_COMPRESSION_LEVEL, PlaybackQuality};

use crate::modal;

/// DOM element ID for the playback quality modal.
pub const PLAYBACK_QUALITY_ID: &str = "playback-quality";
/// DOM element ID for the playback quality modal content.
pub const PLAYBACK_QUALITY_CONTENT_ID: &str = "playback-quality-content";

/// The formats playback can be transcoded to in this build, plus the source
/// format untouched.
const FORMATS: &[AudioFormat] = &[
    AudioFormat::Source,
    #[cfg(feature = "flac")]
    AudioFormat::Flac,
    #[cfg(feature = "opus")]
    AudioFormat::Opus,
    #[cfg(feature = "aac")]
    AudioFormat::Aac,
    #[cfg(feature = "mp3")]
    AudioFormat::Mp3,
];

/// Renders the playback quality modal, which loads its choices on open.
#[must_use]
pub fn playback_quality_modal() -> Containers {
    modal(
        PLAYBACK_QUALITY_ID,
        &container! { h1 { "Playback Quality" } },
        &container! {
            div id=(PLAYBACK_QUALITY_CONTENT_ID) hx-get="/playback-quality" hx-trigger="load" {
                "Loading..."
            }
        },
    )
}

/// Renders the playback quality choices, highlighting the current ones: the
/// formats, then the current format's bitrates or compression levels.
#[must_use]
pub fn playback_quality(current: Option<PlaybackQuality>) -> Containers {
    let current = current.unwrap_or_default();
    let format = current.format;
    let bitrates = format.bitrates();

    container! {
        div id=(PLAYBACK_QUALITY_CONTENT_ID) gap=5 padding-y=10 {
            @for choice in FORMATS {
                (quality_choice(
                    &format_label(*choice),
                    *choice == format,
                    &format!("format={choice}"),
                ))
            }
            @if !bitrates.is_empty() {
                (setting_heading("Bitrate"))
                (default_choice(format, current.bitrate.is_none()))
                @for bitrate in bitrates {
                    (quality_choice(
                        &format!("{bitrate} kbps"),
                        current.bitrate == Some(*bitrate),
                        &format!("format={format}&bitrate={bitrate}"),
                    ))
                }
            }
            @if format.has_compression_level() {
                (setting_heading("Compression level"))
                (default_choice(format, current.compression_level.is_none()))
                @for level in 0..=MAX_COMPRESSION_LEVEL {
                    (quality_choice(
                        &compression_label(level),
                        current.compression_level == Some(level),
                        &format!("format={format}&compressionLevel={level}"),
                    ))
                }
            }
        }
    }
}

/// A heading above a format's settings.
fn setting_heading(label: &str) -> Containers {
    container! {
        h2 padding-top=10 { (label) }
    }
}

/// The choice of `format` at its encoder's default settings.
fn default_choice(format: AudioFormat, selected: bool) -> Containers {
    quality_choice("Default", selected, &format!("format={format}"))
}

/// One choice in the picker, which posts `query` to choose it.
fn quality_choice(label: &str, selected: bool, query: &str) -> Containers {
    container! {
        button
            padding=10
            border-radius=5
            background=[selected.then_some("#333")]
            hx-post=(format!("/playback-quality?{query}"))
        {
            (label)
        }
    }
}

/// Names a FLAC compression level, noting the ends of the range.
fn compression_label(level: u8) -> String {
    match level {
        0 => "0 (fastest)".to_string(),
        MAX_COMPRESSION_LEVEL => format!("{MAX_COMPRESSION_LEVEL} (smallest)"),
        level => level.to_string(),
    }
}

/// Names a format for the quality picker.
fn format_label(format: AudioFormat) -> String {
    // Not a `match`: without any format feature, `Source` is the only variant
    if matches!(format, AudioFormat::Source) {
        "Source (no transcoding)".to_string()
    } else {
        format.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_is_always_offered_first() {
        assert_eq!(FORMATS.first(), Some(&AudioFormat::Source));
        assert_eq!(format_label(AudioFormat::Source), "Source (no transcoding)");
    }

    /// The `hx-post` targets of every choice in the picker, in order, with
    /// whether each is highlighted.
    fn choices(current: Option<PlaybackQuality>) -> Vec<(String, bool)> {
        let picker = playback_quality(current);
        assert_eq!(picker.len(), 1);
        picker[0]
            .children
            .iter()
            .filter_map(|child| match &child.route {
                Some(hyperchad::transformer::models::Route::Post { route, .. }) => {
                    Some((route.clone(), child.background.is_some()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn source_has_no_settings() {
        let choices = choices(None);
        assert_eq!(choices.len(), FORMATS.len());
        assert_eq!(
            choices.first(),
            Some(&("/playback-quality?format=SOURCE".to_string(), true))
        );
    }

    #[cfg(feature = "mp3")]
    #[test]
    fn a_lossy_format_offers_its_bitrates() {
        let current = PlaybackQuality::new(AudioFormat::Mp3).with_bitrate(Some(192));
        let choices = choices(Some(current));
        let settings = &choices[FORMATS.len()..];
        assert_eq!(
            settings,
            [
                ("/playback-quality?format=MP3".to_string(), false),
                (
                    "/playback-quality?format=MP3&bitrate=128".to_string(),
                    false
                ),
                ("/playback-quality?format=MP3&bitrate=192".to_string(), true),
                (
                    "/playback-quality?format=MP3&bitrate=256".to_string(),
                    false
                ),
                (
                    "/playback-quality?format=MP3&bitrate=320".to_string(),
                    false
                ),
            ]
        );
    }

    #[cfg(feature = "flac")]
    #[test]
    fn flac_offers_compression_levels() {
        let choices = choices(Some(PlaybackQuality::new(AudioFormat::Flac)));
        let settings = &choices[FORMATS.len()..];
        assert_eq!(settings.len(), 1 + usize::from(MAX_COMPRESSION_LEVEL) + 1);
        assert_eq!(
            settings[0],
            ("/playback-quality?format=FLAC".to_string(), true)
        );
        assert_eq!(
            settings[9],
            (
                "/playback-quality?format=FLAC&compressionLevel=8".to_string(),
                false
            )
        );
        assert_eq!(compression_label(0), "0 (fastest)");
        assert_eq!(compression_label(8), "8 (smallest)");
    }
}
