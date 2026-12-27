//! Live download progress, and where each video's download is.
//!
//! Follows the server's download events: progress updates refresh a running
//! task's progress line, and state changes refresh the downloads list.
//!
//! The app also keeps where each video's download is ([`DownloadTracker`]),
//! loaded from the server's download tasks and downloaded videos, and kept
//! up to date by the same events, so the video rows and pages it renders
//! show it (queued, how far along, downloaded, or failed), and redraws them
//! as it changes.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use hyperchad::{renderer::View, template::Containers};
use moosicbox_app_native_ui::downloads::{
    DOWNLOADS_PAGE_SIZE, DownloadTab, VideoDownloadState, VideoDownloads, download_progress,
    downloaded_video_key, downloads_content, percent, video_download_controls,
};
use moosicbox_auth_models::DeviceRights;
use moosicbox_downloader::api::models::{
    ApiDownloadTask, ApiProfileProgressEvent, ApiProgressEvent,
};
use moosicbox_media_models::MediaRef;
use moosicbox_music_models::ApiSource;
use moosicbox_paging::Page;
use moosicbox_video_models::api::ApiVideo;
use moosicbox_ws::models::OutboundPayload;

use crate::{
    RENDERER, STATE, convert_state,
    routes::{CLIENT, RouteError, fetch_download_tasks, server_json},
};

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

/// What's known of one video's download.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackedVideo {
    /// The task downloading it, when it's a task's
    task_id: Option<u64>,
    /// Where its download is
    state: VideoDownloadState,
    /// Its size, once known
    total_bytes: Option<u64>,
}

/// What a download event changed of a video's download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    /// The download of the video the key names is where the state says
    /// now (nowhere: it can be downloaded again).
    Changed(MediaRef, Option<VideoDownloadState>),
    /// Nothing that shows.
    Unchanged,
    /// A task this tracker doesn't know, which the event didn't say the
    /// download of: what it has may be out of date.
    Unknown,
}

/// Where videos' downloads are, by the video they download, kept from the
/// server's download tasks and its downloaded videos, and from download
/// events.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadTracker {
    /// The video each video download task downloads
    tasks: BTreeMap<u64, MediaRef>,
    /// Each video's download
    videos: BTreeMap<MediaRef, TrackedVideo>,
}

impl DownloadTracker {
    /// The tracker of `tasks` (the current ones first, then the most recent
    /// ones: the first of a video's tasks is the one shown) and of the
    /// `downloaded` videos (the library's local files), downloaded whatever
    /// their tasks became.
    #[must_use]
    pub fn load(tasks: &[ApiDownloadTask], downloaded: &[ApiVideo]) -> Self {
        let mut tracker = Self::default();
        for task in tasks {
            let Some(key) = downloaded_video_key(&task.item) else {
                continue;
            };
            tracker.tasks.insert(task.id, key.clone());
            if tracker.videos.contains_key(&key) {
                continue;
            }
            if let Some(state) = VideoDownloadState::of_task(task) {
                tracker.videos.insert(
                    key,
                    TrackedVideo {
                        task_id: Some(task.id),
                        state,
                        total_bytes: task.total_bytes,
                    },
                );
            }
        }
        for video in downloaded {
            for source_id in video.sources.iter().filter(|id| !id.source.is_library()) {
                let key = MediaRef::video(source_id.id.clone(), source_id.source.clone());
                // A download running again shows as it goes
                let running = tracker.videos.get(&key).is_some_and(|tracked| {
                    matches!(
                        tracked.state,
                        VideoDownloadState::Queued | VideoDownloadState::Downloading { .. }
                    )
                });
                if !running {
                    tracker.videos.insert(
                        key,
                        TrackedVideo {
                            task_id: None,
                            state: VideoDownloadState::Downloaded,
                            total_bytes: None,
                        },
                    );
                }
            }
        }
        tracker
    }

    /// Where each video's download is.
    #[must_use]
    pub fn downloads(&self) -> VideoDownloads {
        self.videos
            .iter()
            .map(|(key, tracked)| (key.clone(), tracked.state.clone()))
            .collect()
    }

    /// Records `tasks`, just queued, answering with the videos whose
    /// downloads that changed. A task the tracker already heard of keeps
    /// what its events said: they may have come first.
    pub fn queued(&mut self, tasks: &[ApiDownloadTask]) -> Vec<(MediaRef, VideoDownloadState)> {
        let mut changed = vec![];
        for task in tasks {
            let Some(key) = downloaded_video_key(&task.item) else {
                continue;
            };
            if self.tasks.insert(task.id, key.clone()).is_some() {
                continue;
            }
            let Some(state) = VideoDownloadState::of_task(task) else {
                continue;
            };
            self.videos.insert(
                key.clone(),
                TrackedVideo {
                    task_id: Some(task.id),
                    state: state.clone(),
                    total_bytes: task.total_bytes,
                },
            );
            changed.push((key, state));
        }
        changed
    }

    /// Applies a download event, answering with what it changed.
    ///
    /// A task's state moves its video's download: pending is queued,
    /// started is downloading, finished is downloaded, failed says why, and
    /// cancelled forgets it. Its size and how much of it is read say how
    /// far along it is, in whole percents (a change of less shows nothing).
    pub fn apply(&mut self, event: &ApiProgressEvent) -> Applied {
        match event {
            ApiProgressEvent::State {
                task_id,
                state,
                item,
                error,
            } => {
                let key = match item.as_deref().map(downloaded_video_key) {
                    Some(Some(key)) => key,
                    // Another kind of download
                    Some(None) => return Applied::Unchanged,
                    None => match self.tasks.get(task_id) {
                        Some(key) => key.clone(),
                        None => return Applied::Unknown,
                    },
                };
                self.tasks.insert(*task_id, key.clone());
                let task = ApiDownloadTask {
                    id: *task_id,
                    state: state.clone(),
                    item: item
                        .as_deref()
                        .cloned()
                        .unwrap_or_else(|| placeholder_item(&key)),
                    file_path: String::new(),
                    progress: 0.0,
                    bytes: 0,
                    total_bytes: None,
                    speed: None,
                    error: error.clone(),
                    outcome: None,
                };
                let total_bytes = self.videos.get(&key).and_then(|x| x.total_bytes);
                let Some(state) = VideoDownloadState::of_task(&task) else {
                    return if self.videos.remove(&key).is_some() {
                        Applied::Changed(key, None)
                    } else {
                        Applied::Unchanged
                    };
                };
                let tracked = TrackedVideo {
                    task_id: Some(*task_id),
                    state,
                    total_bytes,
                };
                self.track(key, tracked)
            }
            ApiProgressEvent::Size { task_id, bytes } => {
                if let Some(tracked) = self.tracked_task(*task_id) {
                    tracked.total_bytes = *bytes;
                }
                Applied::Unchanged
            }
            ApiProgressEvent::BytesRead { task_id, total, .. } => {
                let Some(key) = self.tasks.get(task_id).cloned() else {
                    return Applied::Unknown;
                };
                let Some(tracked) = self.videos.get(&key) else {
                    return Applied::Unchanged;
                };
                // `total` is how much of it is read so far
                #[allow(clippy::cast_precision_loss)]
                let percent = tracked
                    .total_bytes
                    .filter(|size| *size > 0)
                    .map(|size| percent(*total as f64 / size as f64 * 100.0));
                let tracked = TrackedVideo {
                    state: VideoDownloadState::Downloading { percent },
                    ..tracked.clone()
                };
                self.track(key, tracked)
            }
            ApiProgressEvent::Speed { .. } => Applied::Unchanged,
        }
    }

    /// The video download task `task_id` downloads, while it's that task's.
    fn tracked_task(&mut self, task_id: u64) -> Option<&mut TrackedVideo> {
        let key = self.tasks.get(&task_id)?;
        self.videos
            .get_mut(key)
            .filter(|tracked| tracked.task_id == Some(task_id))
    }

    /// Where the download of the video `key` names is, if it's known.
    pub fn state_of(&self, key: &MediaRef) -> Option<VideoDownloadState> {
        self.videos.get(key).map(|tracked| tracked.state.clone())
    }

    /// Keeps `tracked` as the download of the video `key` names, answering
    /// whether that shows.
    fn track(&mut self, key: MediaRef, tracked: TrackedVideo) -> Applied {
        let state = tracked.state.clone();
        match self.videos.insert(key.clone(), tracked) {
            Some(previous) if previous.state == state => Applied::Unchanged,
            _ => Applied::Changed(key, Some(state)),
        }
    }
}

/// A stand-in for what a task downloads, when an event didn't say: only
/// its state matters.
fn placeholder_item(key: &MediaRef) -> moosicbox_downloader::api::models::ApiDownloadItem {
    moosicbox_downloader::api::models::ApiDownloadItem::Video {
        source: key.api_source().into(),
        video_id: key.id.clone(),
        quality: moosicbox_downloader::AudioQualityTier::Highest,
        channel_id: None,
        channel: None,
        title: String::new(),
        contains_cover: false,
    }
}

/// The tracker, and the server and profile it was loaded for.
#[derive(Default)]
struct Tracked {
    tracker: DownloadTracker,
    loaded_for: Option<String>,
}

static TRACKED: LazyLock<Mutex<Tracked>> = LazyLock::new(Mutex::default);

/// Held while videos' download controls are redrawn, so redraws land in the
/// order they read the tracker: events arrive on tasks of their own, and a
/// download that fails at once can have its "started" and "failed" redrawn
/// together.
static REDRAWING: LazyLock<switchy_async::sync::Mutex<()>> =
    LazyLock::new(|| switchy_async::sync::Mutex::new(()));

/// The server and profile videos' downloads are kept for.
fn server_key(host: &str) -> String {
    format!("{host} {}", moosicbox_app_native_ui::server::profile())
}

/// How many download tasks or videos one request asks for while loading.
const LOAD_PAGE_SIZE: u32 = 500;

/// The most pages loading asks for: more than any downloads page shows.
const LOAD_PAGES: u32 = 20;

/// Fetches every download task (the current ones first, then the most
/// recent ones) and every downloaded video, a page at a time.
async fn fetch_tracked(host: &str) -> Result<DownloadTracker, RouteError> {
    let mut tasks = vec![];
    for page in 0..LOAD_PAGES {
        let found: Page<ApiDownloadTask> = server_json(
            CLIENT
                .get(&format!("{host}/downloader/download-tasks"))
                .query_param("offset", &(page * LOAD_PAGE_SIZE).to_string())
                .query_param("limit", &LOAD_PAGE_SIZE.to_string()),
        )
        .await?;
        let more = found.has_more() && !found.is_empty();
        tasks.extend(found.into_items());
        if !more {
            break;
        }
    }

    let mut downloaded = vec![];
    for page in 0..LOAD_PAGES {
        let found: Page<ApiVideo> = match server_json(
            CLIENT
                .get(&format!("{host}/video-api/videos"))
                .query_param("apiSource", ApiSource::library().as_ref())
                .query_param("downloaded", "true")
                .query_param("offset", &(page * LOAD_PAGE_SIZE).to_string())
                .query_param("limit", &LOAD_PAGE_SIZE.to_string()),
        )
        .await
        {
            Ok(found) => found,
            // A server that keeps no downloaded videos still has its tasks
            Err(e) => {
                log::debug!("downloads: no downloaded videos: {e:?}");
                break;
            }
        };
        let more = found.has_more() && !found.is_empty();
        downloaded.extend(found.into_items());
        if !more {
            break;
        }
    }

    Ok(DownloadTracker::load(&tasks, &downloaded))
}

/// Where each video's download is on the server at `host`, loading it the
/// first time it's asked of the server and profile. When it can't be
/// loaded, nothing is known (and it's loaded again next time). Only a device
/// with full rights may know.
pub async fn video_downloads(host: &str) -> VideoDownloads {
    if STATE.rights() < DeviceRights::Full {
        return VideoDownloads::default();
    }
    let key = server_key(host);
    {
        let tracked = TRACKED.lock().unwrap_or_else(PoisonError::into_inner);
        if tracked.loaded_for.as_deref() == Some(key.as_str()) {
            return tracked.tracker.downloads();
        }
    }

    match fetch_tracked(host).await {
        Ok(tracker) => {
            let downloads = tracker.downloads();
            *TRACKED.lock().unwrap_or_else(PoisonError::into_inner) = Tracked {
                tracker,
                loaded_for: Some(key),
            };
            downloads
        }
        Err(e) => {
            log::warn!("downloads: couldn't load where videos' downloads are: {e:?}");
            VideoDownloads::default()
        }
    }
}

/// Forgets where videos' downloads are, so they're loaded again from the
/// server the next time they're asked for.
pub fn forget_video_downloads() {
    TRACKED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .loaded_for = None;
}

/// Records `tasks`, just queued, answering with the download controls of
/// their videos to show again (see [`DownloadTracker::queued`]).
#[must_use]
pub fn record_queued(tasks: &[ApiDownloadTask]) -> Containers {
    let changed = TRACKED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .tracker
        .queued(tasks);
    changed
        .iter()
        .flat_map(|(key, state)| video_download_controls(key, Some(state)))
        .collect()
}

/// Records `tasks`, just queued (see [`DownloadTracker::queued`]), and
/// redraws their videos' download controls as they are now.
pub async fn show_queued(tasks: &[ApiDownloadTask]) {
    let changed = TRACKED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .tracker
        .queued(tasks);
    redraw_controls(changed.into_iter().map(|(key, _)| key)).await;
}

/// Redraws the download controls of the videos `keys` name, as the tracker
/// has them when they're drawn (see [`REDRAWING`]).
async fn redraw_controls(keys: impl IntoIterator<Item = MediaRef>) {
    let mut keys = keys.into_iter().peekable();
    if keys.peek().is_none() {
        return;
    }
    let _redrawing = REDRAWING.lock().await;
    let markup = {
        let tracked = TRACKED.lock().unwrap_or_else(PoisonError::into_inner);
        keys.flat_map(|key| {
            let state = tracked.tracker.state_of(&key);
            video_download_controls(&key, state.as_ref())
        })
        .collect::<Containers>()
    };
    if !markup.is_empty() {
        render(markup).await;
    }
}

/// The download event `message` carries, if it carries one of this app's
/// profile: other profiles' downloads have ids of their own.
fn download_event(message: OutboundPayload) -> Option<ApiProgressEvent> {
    let OutboundPayload::DownloadEvent(event) = message else {
        return None;
    };
    let event = serde_json::from_value::<ApiProfileProgressEvent>(event.payload)
        .inspect_err(|e| log::warn!("downloads: unreadable download event: {e:?}"))
        .ok()?;
    event
        .profile
        .is_none_or(|profile| profile == moosicbox_app_native_ui::server::profile())
        .then_some(event.event)
}

/// Videos whose download controls an event changed, until they're redrawn
/// ([`handle_ws_message`]).
static CHANGED: LazyLock<Mutex<BTreeSet<MediaRef>>> = LazyLock::new(Mutex::default);

/// Notes a message from the server as it arrives, in the order the server
/// sent it: where its download event leaves a video's download, and a
/// running download's progress. (Messages are then handled on tasks of
/// their own, in no set order: a download that starts and fails at once
/// would otherwise be heard failing, then starting.)
///
/// # Panics
///
/// * If the progress lock is poisoned
pub async fn track_ws_message(message: OutboundPayload) {
    let Some(event) = download_event(message) else {
        return;
    };

    let applied = TRACKED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .tracker
        .apply(&event);
    match applied {
        Applied::Changed(key, _) => {
            CHANGED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key);
        }
        Applied::Unknown => forget_video_downloads(),
        Applied::Unchanged => {}
    }

    match event {
        ApiProgressEvent::Size { task_id, bytes } => {
            update(task_id, |progress| progress.total_bytes = bytes);
        }
        ApiProgressEvent::Speed {
            task_id,
            bytes_per_second,
        } => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            update(task_id, |progress| {
                progress.speed = Some(bytes_per_second as u64);
            });
        }
        // `read` is the latest chunk; `total` is how much is read so far
        ApiProgressEvent::BytesRead { task_id, total, .. } => {
            update(task_id, |progress| progress.bytes = total as u64);
        }
        ApiProgressEvent::State { task_id, .. } => {
            PROGRESS.lock().unwrap().remove(&task_id);
        }
    }
}

/// Handles a message from the server once [`track_ws_message`] noted it:
/// redraws the download controls it changed (as they are by now), the
/// downloads list when a task changed state, and a running task's progress.
pub async fn handle_ws_message(message: OutboundPayload) {
    let Some(event) = download_event(message) else {
        return;
    };

    let changed = core::mem::take(&mut *CHANGED.lock().unwrap_or_else(PoisonError::into_inner));
    redraw_controls(changed).await;

    let task_id = match event {
        ApiProgressEvent::Size { task_id, .. }
        | ApiProgressEvent::Speed { task_id, .. }
        | ApiProgressEvent::BytesRead { task_id, .. } => task_id,
        ApiProgressEvent::State { .. } => {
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

/// Renders `markup` in place of the elements with its elements' IDs.
pub async fn render(markup: Containers) {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    if let Err(e) = crate::rights::render(
        renderer.as_ref(),
        View::builder().with_fragments(markup).build(),
    )
    .await
    {
        log::error!("downloads: failed to render: {e:?}");
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_downloader::{
        AudioQualityTier, DownloadApiSource,
        api::models::{ApiDownloadItem, ApiDownloadTaskState},
    };
    use moosicbox_music_models::{ApiSources, id::Id};
    use moosicbox_video_models::VideoSource;

    use super::*;

    fn tube() -> ApiSource {
        ApiSource::register("DownloadTrackerTube", "Download Tracker Tube")
    }

    fn key(id: &str) -> MediaRef {
        MediaRef::video(Id::from(id), tube())
    }

    fn item(id: &str) -> ApiDownloadItem {
        ApiDownloadItem::Video {
            source: DownloadApiSource::Api(tube()),
            video_id: Id::from(id),
            quality: AudioQualityTier::Highest,
            channel_id: None,
            channel: None,
            title: format!("Video {id}"),
            contains_cover: true,
        }
    }

    #[test]
    fn events_of_other_profiles_downloads_are_not_this_ones() {
        let event = |profile: Option<String>| {
            let event = ApiProfileProgressEvent {
                profile,
                event: ApiProgressEvent::Size {
                    task_id: 1,
                    bytes: Some(2),
                },
            };
            download_event(OutboundPayload::DownloadEvent(
                moosicbox_ws::models::DownloadEventPayload {
                    payload: serde_json::to_value(event).unwrap(),
                },
            ))
        };
        let own = moosicbox_app_native_ui::server::profile();
        assert!(matches!(
            event(Some(own.clone())),
            Some(ApiProgressEvent::Size {
                task_id: 1,
                bytes: Some(2)
            })
        ));
        assert!(event(Some(format!("not {own}"))).is_none());
        // A server that doesn't say has the one queue
        assert!(event(None).is_some());
    }

    fn task(task_id: u64, id: &str, state: ApiDownloadTaskState) -> ApiDownloadTask {
        ApiDownloadTask {
            id: task_id,
            state,
            item: item(id),
            file_path: format!("/downloads/{id}.opus"),
            progress: 0.0,
            bytes: 0,
            total_bytes: None,
            speed: None,
            error: None,
            outcome: None,
        }
    }

    fn state_event(
        task_id: u64,
        id: Option<&str>,
        state: ApiDownloadTaskState,
    ) -> ApiProgressEvent {
        ApiProgressEvent::State {
            task_id,
            state,
            item: id.map(|id| Box::new(item(id))),
            error: None,
        }
    }

    fn changed(id: &str, state: Option<VideoDownloadState>) -> Applied {
        Applied::Changed(key(id), state)
    }

    /// A video's download goes from queued, through how far along it is in
    /// whole percents, to downloaded, as its task's events say.
    #[test]
    fn a_download_is_queued_then_downloading_then_downloaded() {
        let mut tracker = DownloadTracker::default();

        assert_eq!(
            tracker.apply(&state_event(1, Some("a"), ApiDownloadTaskState::Pending)),
            changed("a", Some(VideoDownloadState::Queued))
        );
        assert_eq!(
            tracker.apply(&state_event(1, Some("a"), ApiDownloadTaskState::Started)),
            changed("a", Some(VideoDownloadState::Downloading { percent: None }))
        );
        assert_eq!(
            tracker.apply(&ApiProgressEvent::Size {
                task_id: 1,
                bytes: Some(1000),
            }),
            Applied::Unchanged
        );
        // `total` is how much is read so far; `read` only the latest chunk
        assert_eq!(
            tracker.apply(&ApiProgressEvent::BytesRead {
                task_id: 1,
                read: 100,
                total: 250,
            }),
            changed(
                "a",
                Some(VideoDownloadState::Downloading { percent: Some(25) })
            )
        );
        // Less than a percent more shows nothing new
        assert_eq!(
            tracker.apply(&ApiProgressEvent::BytesRead {
                task_id: 1,
                read: 5,
                total: 255,
            }),
            Applied::Unchanged
        );
        assert_eq!(
            tracker.apply(&ApiProgressEvent::Speed {
                task_id: 1,
                bytes_per_second: 10.0,
            }),
            Applied::Unchanged
        );
        // Without an item, the task is known by its id
        assert_eq!(
            tracker.apply(&state_event(1, None, ApiDownloadTaskState::Finished)),
            changed("a", Some(VideoDownloadState::Downloaded))
        );
        assert_eq!(
            tracker.downloads().get(&key("a")),
            Some(&VideoDownloadState::Downloaded)
        );
    }

    /// A failed download says why and which task retries it; retried, it's
    /// queued again; cancelled, it can be downloaded again.
    #[test]
    fn a_failed_download_says_why_until_it_is_retried_or_cancelled() {
        let mut tracker = DownloadTracker::default();
        tracker.apply(&state_event(2, Some("b"), ApiDownloadTaskState::Started));

        assert_eq!(
            tracker.apply(&ApiProgressEvent::State {
                task_id: 2,
                state: ApiDownloadTaskState::Error,
                item: Some(Box::new(item("b"))),
                error: Some("The video has no audio-only stream to download".into()),
            }),
            changed(
                "b",
                Some(VideoDownloadState::Failed {
                    task_id: 2,
                    error: Some("The video has no audio-only stream to download".into()),
                })
            )
        );
        assert_eq!(
            tracker.apply(&state_event(2, Some("b"), ApiDownloadTaskState::Pending)),
            changed("b", Some(VideoDownloadState::Queued))
        );
        assert_eq!(
            tracker.apply(&state_event(2, Some("b"), ApiDownloadTaskState::Cancelled)),
            changed("b", None)
        );
        assert_eq!(tracker.downloads().get(&key("b")), None);
        // Cancelling what isn't shown changes nothing
        assert_eq!(
            tracker.apply(&state_event(2, Some("b"), ApiDownloadTaskState::Cancelled)),
            Applied::Unchanged
        );
    }

    /// Events of tasks it doesn't know, that don't say what they download,
    /// say it's out of date; another kind of download changes nothing.
    #[test]
    fn unknown_tasks_say_it_is_out_of_date() {
        let mut tracker = DownloadTracker::default();
        assert_eq!(
            tracker.apply(&state_event(9, None, ApiDownloadTaskState::Started)),
            Applied::Unknown
        );
        assert_eq!(
            tracker.apply(&ApiProgressEvent::BytesRead {
                task_id: 9,
                read: 1,
                total: 1,
            }),
            Applied::Unknown
        );
        assert_eq!(
            tracker.apply(&ApiProgressEvent::State {
                task_id: 10,
                state: ApiDownloadTaskState::Started,
                item: Some(Box::new(ApiDownloadItem::AlbumCover {
                    source: DownloadApiSource::Api(tube()),
                    artist_id: Id::Number(1),
                    artist: "Artist".into(),
                    album_id: Id::Number(2),
                    title: "Album".into(),
                    contains_cover: true,
                })),
                error: None,
            }),
            Applied::Unchanged
        );
    }

    /// Loaded, each video shows its newest task (the current ones listed
    /// first), and the library's downloaded videos are downloaded unless
    /// they're downloading again.
    #[test]
    fn loading_shows_each_videos_task_and_the_downloaded_videos() {
        let failed = ApiDownloadTask {
            error: Some("The download folder's disk is full".into()),
            ..task(4, "c", ApiDownloadTaskState::Error)
        };
        let running = ApiDownloadTask {
            progress: 40.0,
            total_bytes: Some(100),
            ..task(5, "d", ApiDownloadTaskState::Started)
        };
        let tasks = [
            running,
            task(6, "a", ApiDownloadTaskState::Pending),
            failed,
            task(3, "a", ApiDownloadTaskState::Finished),
            task(2, "e", ApiDownloadTaskState::Cancelled),
        ];
        let library_video = |id: u64, source_id: &str| ApiVideo {
            video_id: Id::Number(id),
            source: VideoSource::Local,
            sources: ApiSources::default().with_source(tube(), Id::from(source_id)),
            api_source: ApiSource::library(),
            ..ApiVideo::default()
        };

        let tracker =
            DownloadTracker::load(&tasks, &[library_video(7, "f"), library_video(8, "d")]);
        let downloads = tracker.downloads();

        assert_eq!(downloads.get(&key("a")), Some(&VideoDownloadState::Queued));
        assert_eq!(
            downloads.get(&key("c")),
            Some(&VideoDownloadState::Failed {
                task_id: 4,
                error: Some("The download folder's disk is full".into()),
            })
        );
        assert_eq!(
            downloads.get(&key("d")),
            Some(&VideoDownloadState::Downloading { percent: Some(40) }),
            "downloading again"
        );
        assert_eq!(downloads.get(&key("e")), None, "cancelled");
        assert_eq!(
            downloads.get(&key("f")),
            Some(&VideoDownloadState::Downloaded)
        );

        // A row of a source's video finds its download by the video
        let video = ApiVideo {
            video_id: Id::from("f"),
            source: VideoSource::Api(tube()),
            api_source: tube(),
            ..ApiVideo::default()
        };
        assert_eq!(
            downloads.state(&video),
            Some(&VideoDownloadState::Downloaded)
        );
        // A library video that is a file is downloaded
        assert_eq!(
            downloads.state(&library_video(7, "f")),
            Some(&VideoDownloadState::Downloaded)
        );
    }

    /// Queued tasks show as queued, unless their events came first.
    #[test]
    fn queued_tasks_show_unless_their_events_came_first() {
        let mut tracker = DownloadTracker::default();
        tracker.apply(&state_event(12, Some("h"), ApiDownloadTaskState::Started));

        let changed = tracker.queued(&[
            task(11, "g", ApiDownloadTaskState::Pending),
            task(12, "h", ApiDownloadTaskState::Pending),
        ]);

        assert_eq!(changed, vec![(key("g"), VideoDownloadState::Queued)]);
        assert_eq!(
            tracker.downloads().get(&key("h")),
            Some(&VideoDownloadState::Downloading { percent: None })
        );
    }

    /// A download that starts and fails at once, its answer arriving last:
    /// what's redrawn is where it is now (failed), never an earlier state.
    #[test]
    fn what_is_redrawn_is_where_the_download_is_now() {
        let mut tracker = DownloadTracker::default();
        tracker.apply(&state_event(5, Some("e"), ApiDownloadTaskState::Started));
        tracker.apply(&state_event(5, Some("e"), ApiDownloadTaskState::Error));
        assert_eq!(
            tracker.queued(&[task(5, "e", ApiDownloadTaskState::Pending)]),
            vec![]
        );

        assert!(matches!(
            tracker.state_of(&key("e")),
            Some(VideoDownloadState::Failed { task_id: 5, .. })
        ));
        assert_eq!(tracker.state_of(&key("unknown")), None);
    }
}
