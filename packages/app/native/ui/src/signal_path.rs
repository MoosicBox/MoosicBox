//! Audio Signal Path indicator dot, anchored popover, and full-details modal.
//!
//! Displays a Roon-style live status dot in the player footer next to the track info.
//! Clicking the dot opens a compact anchored popover showing the meaningful signal hops
//! from origin bytes to output device, with a button to open a larger scrollable modal
//! containing every internal pipeline stage and telemetry detail.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_audio_pipeline_models::{SignalPath, SignalQuality, SignalStage, SignalStageKind};

use crate::{FOOTER_HEIGHT, modal, public_img};

/// DOM element ID for the live signal-path indicator dot in the footer.
pub const SIGNAL_PATH_DOT_ID: &str = "signal-path-dot";

/// How wide the player bar's place for the signal path dot is.
pub const SIGNAL_PATH_DOT_SLOT_WIDTH: u16 = 24;
/// DOM element ID for the anchored floating signal-path popover.
pub const SIGNAL_PATH_POPOVER_ID: &str = "signal-path-popover";
/// DOM element ID for the inner content of the anchored popover.
pub const SIGNAL_PATH_POPOVER_CONTENT_ID: &str = "signal-path-popover-content";
/// DOM element ID for the centered full-details signal-path modal.
pub const SIGNAL_PATH_MODAL_ID: &str = "signal-path-modal";
/// DOM element ID for the inner content of the full-details modal.
pub const SIGNAL_PATH_MODAL_CONTENT_ID: &str = "signal-path-modal-content";

/// Returns `(fill_hex, ring_hex, badge_bg_hex)` for the given signal quality and live state.
#[must_use]
pub const fn quality_colors(
    live: bool,
    quality: SignalQuality,
) -> (&'static str, &'static str, &'static str) {
    if !live {
        return ("#555555", "#2c2c2c", "#2a2a2a");
    }
    match quality {
        SignalQuality::Idle => ("#555555", "#2c2c2c", "#2a2a2a"),
        SignalQuality::Lossless => ("#22c55e", "#14532d", "#14532d"),
        SignalQuality::Enhanced => ("#38bdf8", "#0c4a6e", "#0c4a6e"),
        SignalQuality::HighQuality => ("#f59e0b", "#78350f", "#78350f"),
    }
}

/// Renders the initial footer indicator dot slot (loads its live state immediately).
///
/// The outer trigger `<button>` stays mounted across partial updates so its
/// `toggle_visibility()` action on `#signal-path-popover` is never reverted when
/// the inner `#signal-path-dot` indicator updates.
#[must_use]
pub fn signal_path_dot_slot(playing: bool) -> Containers {
    let quality = if playing {
        SignalQuality::Enhanced
    } else {
        SignalQuality::Idle
    };
    container! {
        div width=(SIGNAL_PATH_DOT_SLOT_WIDTH) height=16 direction=row align-items=center {
            div width=0 height=0 hx-get="/signal-path-dot" hx-trigger="load" {}
            button
                #signal-path-trigger
                width=16
                height=16
                margin-left=8
                direction=row
                align-items=center
                justify-content=center
                cursor=pointer
                hx-get="/signal-path"
                fx-click=fx { element_by_id(SIGNAL_PATH_POPOVER_ID).toggle_visibility() }
            {
                (signal_path_dot(playing, quality))
            }
        }
    }
}

/// Renders the live signal-path indicator dot inside `#signal-path-dot`.
///
/// Sized to a compact single-row (`16×16`) circular dot so it sits cleanly
/// beside the track info without expanding across multiple terminal rows.
#[must_use]
pub fn signal_path_dot(live: bool, quality: SignalQuality) -> Containers {
    let (fill, _, _) = quality_colors(live, quality);
    container! {
        div
            id=(SIGNAL_PATH_DOT_ID)
            width=16
            height=16
            border-radius=100%
            background=(fill)
        {}
    }
}

/// Renders the anchored floating popover above the footer dot (initially hidden).
///
/// Keeps the header close button and `"Full details..."` button outside the
/// dynamically swapped `#signal-path-popover-content` so live playback refreshes
/// never unmount the action owners of `#signal-path-popover` or `#signal-path-modal`.
#[must_use]
pub fn signal_path_popover_shell() -> Containers {
    container! {
        div
            id=(SIGNAL_PATH_POPOVER_ID)
            visibility=hidden
            position=fixed
            bottom=(FOOTER_HEIGHT)
            left=16
            width=420
            max-height=460
            background=#141414
            border="1, #333"
            border-radius=10
            padding=14
            gap=8
            overflow-y=auto
        {
            div direction=row align-items=center justify-content=space-between {
                div font-size=15 { "Signal Path" }
                button
                    padding=4
                    border-radius=5
                    background=#222
                    cursor=pointer
                    fx-click=fx { element_by_id(SIGNAL_PATH_POPOVER_ID).hide() }
                {
                    image width=12 height=12 src=(public_img!("cross-white.svg"));
                }
            }
            div id=(SIGNAL_PATH_POPOVER_CONTENT_ID) {
                "Loading signal path..."
            }
            div direction=row justify-content=end padding-top=4 {
                button
                    padding-x=10
                    padding-y=5
                    border-radius=5
                    background=#242424
                    border="1, #3a3a3a"
                    cursor=pointer
                    hx-get="/signal-path?full=true"
                    fx-click=fx {
                        element_by_id(SIGNAL_PATH_POPOVER_ID).hide();
                        element_by_id(SIGNAL_PATH_MODAL_ID).show();
                    }
                {
                    "Full details..."
                }
            }
        }
    }
}

/// Renders the compact anchored popover content with meaningful signal hops.
#[must_use]
pub fn signal_path_popover_content(path: &SignalPath) -> Containers {
    let (dot_fill, _, badge_bg) = quality_colors(path.live, path.quality);
    let summary_stages: Vec<&SignalStage> = path.stages.iter().filter(|s| s.summary).collect();
    let stages: Vec<&SignalStage> = if summary_stages.is_empty() {
        path.stages.iter().collect()
    } else {
        summary_stages
    };
    let status_label = if path.live {
        path.quality.label()
    } else {
        "Not Playing"
    };

    container! {
        div id=(SIGNAL_PATH_POPOVER_CONTENT_ID) gap=8 {
            div direction=row align-items=center gap=8 {
                div width=10 height=10 border-radius=100% background=(dot_fill) {}
                div
                    padding-x=6
                    padding-y=2
                    border-radius=5
                    background=(badge_bg)
                    font-size=11
                {
                    (status_label)
                }
                div color=#888 font-size=11 {
                    (path.playback_target)
                }
            }
            @if let Some(fmt) = &path.format_summary {
                div color=#e5e5e5 font-size=12 {
                    (fmt)
                }
            }
            @if let Some(track) = &path.track_summary {
                div color=#aaa font-size=11 white-space=preserve text-overflow=ellipsis {
                    (track)
                }
            }
            @if stages.is_empty() {
                div color=#888 padding-y=10 {
                    "No active audio pipeline."
                }
            } @else {
                div gap=2 padding-y=4 {
                    @for (idx, stage) in stages.iter().enumerate() {
                        @if idx > 0 {
                            div padding-left=10 color=#555 { "│" }
                        }
                        (signal_stage_row(stage, false))
                    }
                }
            }
        }
    }
}

/// Renders the centered, scrollable full-details signal-path modal shell.
#[must_use]
pub fn signal_path_modal() -> Containers {
    modal(
        SIGNAL_PATH_MODAL_ID,
        &container! { h1 { "Audio Signal Path" } },
        &container! {
            div id=(SIGNAL_PATH_MODAL_CONTENT_ID) {
                "Loading full signal path..."
            }
        },
    )
}

/// Renders the full-details signal-path modal content showing every internal stage
/// and all key-value telemetry metadata.
#[must_use]
pub fn signal_path_modal_content(path: &SignalPath) -> Containers {
    let (dot_fill, _, badge_bg) = quality_colors(path.live, path.quality);
    let status_label = if path.live {
        path.quality.label()
    } else {
        "Not Playing"
    };

    container! {
        div id=(SIGNAL_PATH_MODAL_CONTENT_ID) gap=10 padding-y=8 {
            div direction=row align-items=center gap=8 {
                div width=12 height=12 border-radius=100% background=(dot_fill) {}
                div
                    padding-x=8
                    padding-y=3
                    border-radius=5
                    background=(badge_bg)
                    font-size=12
                {
                    (status_label)
                }
                div color=#aaa font-size=12 {
                    (path.playback_target)
                }
            }
            @if let Some(fmt) = &path.format_summary {
                div color=#e5e5e5 font-size=13 {
                    (fmt)
                }
            }
            @if let Some(track) = &path.track_summary {
                div color=#ccc font-size=13 {
                    (track)
                }
            }
            @if path.stages.is_empty() {
                div color=#888 padding-y=12 {
                    "No active audio pipeline. Start playback to inspect the full signal chain."
                }
            } @else {
                div gap=4 {
                    @for (idx, stage) in path.stages.iter().enumerate() {
                        @if idx > 0 {
                            div padding-left=12 color=#555 { "│" }
                        }
                        (signal_stage_row(stage, true))
                    }
                }
            }
        }
    }
}

fn signal_stage_row(stage: &SignalStage, full: bool) -> Containers {
    let accent = stage_accent(stage.kind);
    container! {
        div
            padding-x=10
            padding-y=6
            border-radius=6
            background=#1c1c1c
            border="1, #2a2a2a"
            gap=3
        {
            div direction=row align-items=center justify-content=space-between gap=8 {
                div direction=row align-items=center gap=6 {
                    div width=8 height=8 border-radius=100% background=(accent) {}
                    div font-size=13 color=#fff { (stage.title) }
                }
                @if let Some(badge) = &stage.badge {
                    div
                        padding-x=5
                        padding-y=1
                        border-radius=4
                        background=#2a2a2a
                        color=#ccc
                        font-size=10
                    {
                        (badge)
                    }
                }
            }
            div padding-left=14 color=#aaa font-size=12 {
                (stage.subtitle)
            }
            @if full && !stage.details.is_empty() {
                div padding-left=14 padding-top=3 gap=2 {
                    @for (key, value) in &stage.details {
                        div direction=row gap=6 font-size=11 {
                            div color=#777 { (key) ":" }
                            div color=#bbb { (value) }
                        }
                    }
                }
            }
        }
    }
}

const fn stage_accent(kind: SignalStageKind) -> &'static str {
    match kind {
        SignalStageKind::Origin => "#22c55e",
        SignalStageKind::Server => "#a855f7",
        SignalStageKind::Transport => "#38bdf8",
        SignalStageKind::Demux | SignalStageKind::Decode => "#60a5fa",
        SignalStageKind::Convert | SignalStageKind::Dsp => "#f59e0b",
        SignalStageKind::Output => "#10b981",
    }
}
