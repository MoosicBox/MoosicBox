//! Download progress event handling and WebSocket broadcasting.
//!
//! This module initializes event listeners for download progress and broadcasts download events
//! to connected WebSocket clients. Events are throttled to avoid overwhelming clients with updates.

use std::{collections::BTreeMap, sync::Mutex, time::Duration};

use moosicbox_downloader::{
    api::models::ApiProfileProgressEvent,
    queue::{ProgressEvent, ProgressListenerRefFut},
};

use crate::WS_SERVER_HANDLE;

/// The bytes of a download read since clients last heard of them.
struct Unsent {
    throttle: throttle::Throttle,
    read: usize,
}

/// Takes note of `read` bytes of `profile`'s download `task_id`. Returns how many to tell
/// clients of, once it's time to.
fn accept(
    unsent: &Mutex<BTreeMap<(String, u64), Unsent>>,
    profile: &str,
    task_id: u64,
    read: usize,
) -> Option<usize> {
    let mut unsent = unsent.lock().unwrap();
    let download = unsent
        .entry((profile.to_string(), task_id))
        .or_insert_with(|| Unsent {
            throttle: throttle::Throttle::new(Duration::from_millis(200), 1),
            read: 0,
        });
    download.read += read;
    let ready = download.throttle.accept().is_ok();
    let bytes = ready.then(|| std::mem::take(&mut download.read));
    drop(unsent);
    bytes
}

/// Initializes download progress event listeners.
///
/// Sets up throttled event handlers that broadcast each profile's download progress (bytes read,
/// completion, etc.) to connected WebSocket clients. Each download's progress is throttled to a
/// maximum of one update per 200ms to prevent excessive message traffic.
///
/// # Panics
///
/// * If the throttling mutex lock is poisoned
#[cfg_attr(feature = "profiling", profiling::function)]
pub fn init() {
    let unsent = Mutex::new(BTreeMap::new());

    moosicbox_downloader::add_progress_listener(Box::new(move |profile, event| {
        let mut event = event.clone();
        match &mut event {
            ProgressEvent::BytesRead { task, read, .. } => {
                let Some(bytes) = accept(&unsent, profile, task.id, *read) else {
                    return Box::pin(async {});
                };
                *read = bytes;
            }
            // It starts, or it's over
            ProgressEvent::State { task, .. } => {
                unsent
                    .lock()
                    .unwrap()
                    .remove(&(profile.to_string(), task.id));
            }
            ProgressEvent::Size { .. } | ProgressEvent::Speed { .. } => {}
        }
        let event = ApiProfileProgressEvent {
            profile: Some(profile.to_string()),
            event: event.into(),
        };

        Box::pin(async move {
            // Downloads left unfinished go on before the server is up: nobody listens yet
            let Some(handle) = WS_SERVER_HANDLE.read().await.clone() else {
                return;
            };

            if let Err(err) = moosicbox_ws::send_download_event(&handle, None, event).await {
                log::error!("Failed to broadcast download event: {err:?}");
            }
        }) as ProgressListenerRefFut
    }));
}
