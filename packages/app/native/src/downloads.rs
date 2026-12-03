//! Live download progress.
//!
//! Follows the server's download events: progress updates refresh a running
//! task's progress line, and state changes refresh the downloads list.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use hyperchad::{renderer::View, template::Containers};
use moosicbox_app_native_ui::downloads::{
    DOWNLOADS_PAGE_SIZE, DownloadTab, download_progress, downloads_content,
};
use moosicbox_downloader::api::models::ApiProgressEvent;
use moosicbox_ws::models::OutboundPayload;

use crate::{RENDERER, STATE, convert_state, routes::fetch_download_tasks};

/// How often a running task's progress line is redrawn.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// What's known about a running download from its events.
#[derive(Default)]
struct Progress {
    bytes: u64,
    total_bytes: Option<u64>,
    speed: Option<u64>,
    rendered: Option<Instant>,
}

static PROGRESS: LazyLock<Mutex<BTreeMap<u64, Progress>>> = LazyLock::new(Mutex::default);
static VIEWED: Mutex<(DownloadTab, u32)> = Mutex::new((DownloadTab::Current, DOWNLOADS_PAGE_SIZE));

/// Remembers which downloads tab was last shown, and how many of its tasks,
/// so state changes refresh it.
///
/// # Panics
///
/// * If the viewed tab lock is poisoned
pub fn set_viewed(tab: DownloadTab, limit: u32) {
    *VIEWED.lock().unwrap() = (tab, limit);
}

/// Handles a message from the server, acting on download events.
///
/// # Panics
///
/// * If the progress lock is poisoned
pub async fn handle_ws_message(message: OutboundPayload) {
    let OutboundPayload::DownloadEvent(event) = message else {
        return;
    };
    let event: ApiProgressEvent = match serde_json::from_value(event.payload) {
        Ok(event) => event,
        Err(e) => {
            log::warn!("downloads: unreadable download event: {e:?}");
            return;
        }
    };

    let task_id = match event {
        ApiProgressEvent::Size { task_id, bytes } => {
            update(task_id, |progress| progress.total_bytes = bytes);
            task_id
        }
        ApiProgressEvent::Speed {
            task_id,
            bytes_per_second,
        } => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            update(task_id, |progress| {
                progress.speed = Some(bytes_per_second as u64);
            });
            task_id
        }
        ApiProgressEvent::BytesRead {
            task_id,
            read,
            total,
        } => {
            update(task_id, |progress| {
                progress.bytes = read as u64;
                progress.total_bytes = Some(total as u64);
            });
            task_id
        }
        ApiProgressEvent::State { task_id, .. } => {
            PROGRESS.lock().unwrap().remove(&task_id);
            refresh_downloads().await;
            return;
        }
    };

    if let Some(markup) = due_progress(task_id) {
        render(markup).await;
    }
}

/// Applies an event to what's known about a running download.
fn update(task_id: u64, update: impl FnOnce(&mut Progress)) {
    update(PROGRESS.lock().unwrap().entry(task_id).or_default());
}

/// The progress line to redraw for a running task, unless it was redrawn
/// within the last [`PROGRESS_INTERVAL`].
fn due_progress(task_id: u64) -> Option<Containers> {
    let mut progress_by_task = PROGRESS.lock().unwrap();
    let progress = progress_by_task.get_mut(&task_id)?;
    if progress
        .rendered
        .is_some_and(|rendered| rendered.elapsed() < PROGRESS_INTERVAL)
    {
        return None;
    }
    progress.rendered = Some(Instant::now());
    let (bytes, total_bytes, speed) = (progress.bytes, progress.total_bytes, progress.speed);
    drop(progress_by_task);

    Some(download_progress(task_id, bytes, total_bytes, speed))
}

/// Redraws the downloads list in the last viewed tab, since a task moved
/// between tabs or changed state.
async fn refresh_downloads() {
    let state = convert_state(&STATE).await;
    let Some(connection) = &state.connection else {
        return;
    };
    let (tab, limit) = *VIEWED.lock().unwrap();

    let markup = match fetch_download_tasks(&connection.api_url, tab, 0, limit).await {
        Ok(tasks) => downloads_content(&connection.api_url, &tasks, tab),
        Err(e) => {
            log::error!("downloads: failed to refresh downloads: {e:?}");
            return;
        }
    };

    render(markup).await;
}

async fn render(markup: Containers) {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    if let Err(e) = renderer
        .render(View::builder().with_fragments(markup).build())
        .await
    {
        log::error!("downloads: failed to render: {e:?}");
    }
}
