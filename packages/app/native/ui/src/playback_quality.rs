//! Playback quality UI components.
//!
//! This module provides the dialog for choosing the audio format playback is
//! transcoded to.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_music_models::{AudioFormat, PlaybackQuality};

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

/// Renders the playback quality choices, highlighting the current one.
#[must_use]
pub fn playback_quality(current: Option<PlaybackQuality>) -> Containers {
    let current = current.unwrap_or_default().format;

    container! {
        div id=(PLAYBACK_QUALITY_CONTENT_ID) gap=5 padding-y=10 {
            @for format in FORMATS {
                button
                    padding=10
                    border-radius=5
                    background=(if *format == current { "#333" } else { "transparent" })
                    hx-post=(format!("/playback-quality?format={format}"))
                {
                    (format_label(*format))
                }
            }
        }
    }
}

/// Names a format for the quality picker.
fn format_label(format: AudioFormat) -> String {
    match format {
        AudioFormat::Source => "Source (no transcoding)".to_string(),
        format => format.to_string(),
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
}
