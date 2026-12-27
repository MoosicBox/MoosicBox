//! Live library scan status.
//!
//! Follows the server's scan events and shows their progress in the scan
//! status banner.

use hyperchad::renderer::View;
use moosicbox_app_native_ui::{ScanProgress, scan_status};
use moosicbox_ws::models::OutboundPayload;
use serde::Deserialize;

use crate::RENDERER;

/// The part of a server scan event the banner shows. The server's full
/// event type lives in the scan crate, which the app doesn't otherwise need.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
enum ScanEvent {
    Count {
        scanned: usize,
        total: usize,
    },
    Scanned {
        scanned: usize,
        total: usize,
    },
    Finished {
        scanned: usize,
        total: usize,
        // Older servers don't say
        #[serde(default)]
        skipped: usize,
        #[serde(default)]
        failed: usize,
    },
}

impl From<ScanEvent> for ScanProgress {
    fn from(event: ScanEvent) -> Self {
        match event {
            ScanEvent::Count { scanned, total } | ScanEvent::Scanned { scanned, total } => Self {
                scanned,
                total,
                skipped: 0,
                failed: 0,
                finished: false,
            },
            ScanEvent::Finished {
                scanned,
                total,
                skipped,
                failed,
            } => Self {
                scanned,
                total,
                skipped,
                failed,
                finished: true,
            },
        }
    }
}

/// Handles a message from the server, showing scan events in the banner.
pub async fn handle_ws_message(message: OutboundPayload) {
    let OutboundPayload::ScanEvent(event) = message else {
        return;
    };
    let event: ScanEvent = match serde_json::from_value(event.payload) {
        Ok(event) => event,
        Err(e) => {
            log::warn!("scans: unreadable scan event: {e:?}");
            return;
        }
    };

    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let view = View::builder()
        .with_fragments(scan_status(Some(event.into())))
        .build();
    if let Err(e) = crate::rights::render(renderer.as_ref(), view).await {
        log::error!("scans: failed to render scan status: {e:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_servers_scan_events() {
        let event: ScanEvent = serde_json::from_value(serde_json::json!({
            "type": "SCANNED",
            "scanned": 3,
            "total": 10,
            "task": { "type": "Local", "paths": ["/music"] },
        }))
        .unwrap();

        assert_eq!(
            ScanProgress::from(event),
            ScanProgress {
                scanned: 3,
                total: 10,
                skipped: 0,
                failed: 0,
                finished: false,
            }
        );

        let finished =
            |event| ScanProgress::from(serde_json::from_value::<ScanEvent>(event).unwrap());
        let expected = ScanProgress {
            scanned: 7,
            total: 10,
            skipped: 1,
            failed: 2,
            finished: true,
        };
        assert_eq!(
            finished(serde_json::json!({
                "type": "FINISHED",
                "scanned": 7,
                "total": 10,
                "skipped": 1,
                "failed": 2,
            })),
            expected
        );
        // As older servers send it
        assert_eq!(
            finished(serde_json::json!({ "type": "FINISHED", "scanned": 7, "total": 10 })),
            ScanProgress {
                skipped: 0,
                failed: 0,
                ..expected
            }
        );
    }
}
