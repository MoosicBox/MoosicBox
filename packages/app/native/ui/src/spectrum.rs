//! The spectrum visualizer: a canvas the app draws the playing audio's
//! frequency spectrum on, live.
//!
//! The canvas grows into the room its column leaves it, and reports its size
//! to the app ([`Action::ShowSpectrum`]) when it's shown, when it's resized,
//! and whenever the app asks who's showing it (the [`SPECTRUM_PING_EVENT`]
//! event), so the app measures the audio only while a visualizer is on
//! screen.

#![allow(clippy::module_name_repetitions)]

use hyperchad::{
    actions::{
        ActionType,
        logic::{CalcValue, get_height_px_self, get_width_px_self},
    },
    template::{Containers, container},
};
use serde::{Deserialize, Serialize};

use crate::Action;

/// DOM element ID of the spectrum visualizer's canvas.
pub const SPECTRUM_ID: &str = "spectrum";
/// The least height of the spectrum visualizer in pixels (three rows in a
/// terminal), however little room its column has.
pub const SPECTRUM_MIN_HEIGHT: u16 = 48;
/// The most height of the spectrum visualizer in pixels, however much room
/// its column has.
pub const SPECTRUM_MAX_HEIGHT: u16 = 320;
/// The event the app emits to ask shown visualizers to report themselves.
pub const SPECTRUM_PING_EVENT: &str = "spectrum-ping";
/// Colour of the spectrum's bars: the app's accent.
pub const SPECTRUM_BAR_COLOR: &str = "#8af";
/// Colour of the spectrum's peak markers.
pub const SPECTRUM_PEAK_COLOR: &str = "#e5e5e5";
/// Colour of the spectrum's resting bars, when nothing is measured.
pub const SPECTRUM_IDLE_COLOR: &str = "#3a3a3a";

/// One of the visualizer's sizes, as it reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Dimension {
    /// How wide it is.
    Width,
    /// How tall it is.
    Height,
}

/// Renders the spectrum visualizer, growing into the room its column leaves
/// it.
#[must_use]
pub fn spectrum() -> Containers {
    container! {
        canvas
            id=(SPECTRUM_ID)
            width=100%
            flex=1
            min-height=(SPECTRUM_MIN_HEIGHT)
            max-height=(SPECTRUM_MAX_HEIGHT)
            fx-immediate=(report_shown())
            fx-resize=(report_shown())
            fx-global-spectrum-ping=(report_shown())
        {}
    }
}

/// Tells the app the visualizer is shown, and how big it is.
fn report_shown() -> ActionType {
    ActionType::Multi(vec![
        report(Dimension::Width, get_width_px_self()),
        report(Dimension::Height, get_height_px_self()),
    ])
}

/// Tells the app the visualizer's `dimension` is `size`.
fn report(dimension: Dimension, size: CalcValue) -> ActionType {
    ActionType::Parameterized {
        action: Box::new(Action::ShowSpectrum { dimension }.into()),
        value: size.into(),
    }
}

#[cfg(test)]
mod tests {
    use hyperchad::{actions::ActionTrigger, transformer::Container};

    use super::*;

    fn canvas() -> Container {
        let mut containers = spectrum();
        assert_eq!(containers.len(), 1);
        containers.remove(0)
    }

    #[test_log::test]
    fn is_a_canvas_sized_to_its_column() {
        let html = canvas().to_string();
        assert!(html.contains("<canvas"), "{html}");
        assert!(html.contains(&format!("\"{SPECTRUM_ID}\"")), "{html}");
    }

    #[test_log::test]
    fn reports_itself_when_shown_resized_and_asked() {
        let triggers: Vec<_> = canvas()
            .actions
            .into_iter()
            .map(|action| action.trigger)
            .collect();

        assert_eq!(
            triggers,
            vec![
                ActionTrigger::Immediate,
                ActionTrigger::Resize,
                ActionTrigger::Event(SPECTRUM_PING_EVENT.to_string()),
            ]
        );
    }

    #[test_log::test]
    fn reports_its_size_to_the_app() {
        assert_eq!(
            report_shown(),
            ActionType::Multi(vec![
                ActionType::Parameterized {
                    action: Box::new(
                        Action::ShowSpectrum {
                            dimension: Dimension::Width
                        }
                        .into()
                    ),
                    value: get_width_px_self().into(),
                },
                ActionType::Parameterized {
                    action: Box::new(
                        Action::ShowSpectrum {
                            dimension: Dimension::Height
                        }
                        .into()
                    ),
                    value: get_height_px_self().into(),
                },
            ])
        );
    }
}
