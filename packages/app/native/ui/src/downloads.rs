//! Download management UI components.
//!
//! This module provides UI templates for displaying download tasks, progress tracking,
//! and download history.

#![allow(clippy::module_name_repetitions)]

use std::collections::BTreeMap;

use hyperchad::template::{Containers, container};
use moosicbox_downloader::{
    DownloadApiSource, DownloadOutcome,
    api::models::{ApiDownloadItem, ApiDownloadTask, ApiDownloadTaskState},
};
use moosicbox_media_models::{ArtworkRef, MediaRef, Playable as _};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_paging::Page;
use moosicbox_video_models::{ChannelSort, ChannelTab, VideoSource, api::ApiVideo};
use strum::{AsRefStr, EnumString};

use crate::{
    Action, DARK_BACKGROUND, DialogChoice, OnClick, action_button, action_link,
    albums::{album_cover_url, album_page_url, encode_query_value},
    artists::artist_cover_url,
    confirm_dialog_with_details,
    formatting::format_size,
    media::{artwork_ref_img, channel_page_url, media_element_id, video_origin, video_page_url},
    page, public_img,
    state::State,
    tab_link, toast_with_link,
    video_library::DOWNLOADED_VIDEOS_URL,
};

/// The downloads page.
pub const DOWNLOADS_URL: &str = "/downloads";

/// The route that downloads what its query names (`POST`): a video
/// (`videoId`), every video of a video playlist (`videoPlaylistId`) or of a
/// channel's tab (`channelId`, `tab` and `sort`), an album or a track.
pub const DOWNLOAD_URL: &str = "/download";

/// The route that asks to confirm downloading many videos at once
/// (`GET`, with [`DOWNLOAD_URL`]'s query), saying how many.
pub const CONFIRM_DOWNLOAD_URL: &str = "/download/confirm";

/// The route that downloads a failed download task (`taskId`) again.
pub const RETRY_DOWNLOAD_URL: &str = "/downloads/retry";

/// Where a video's download is, as its rows and its page show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoDownloadState {
    /// Waiting its turn.
    Queued,
    /// Downloading: `percent` done, once its size is known.
    Downloading {
        /// How much of it is downloaded, out of 100
        percent: Option<u8>,
    },
    /// Downloaded: it plays from its file.
    Downloaded,
    /// Failed, saying why, until it's tried again.
    Failed {
        /// The task that failed, which retrying downloads again
        task_id: u64,
        /// Why it failed
        error: Option<String>,
    },
}

impl VideoDownloadState {
    /// Where `task`'s download is; `None` once it's cancelled (it can be
    /// downloaded again).
    #[must_use]
    pub fn of_task(task: &ApiDownloadTask) -> Option<Self> {
        Some(match task.state {
            ApiDownloadTaskState::Pending | ApiDownloadTaskState::Paused => Self::Queued,
            ApiDownloadTaskState::Started => Self::Downloading {
                percent: task
                    .total_bytes
                    .is_some_and(|total| total > 0)
                    .then(|| percent(task.progress)),
            },
            ApiDownloadTaskState::Finished => Self::Downloaded,
            ApiDownloadTaskState::Error => Self::Failed {
                task_id: task.id,
                error: task.error.clone(),
            },
            ApiDownloadTaskState::Cancelled => return None,
        })
    }
}

/// `progress` (out of 100) as a whole percent.
#[must_use]
pub const fn percent(progress: f64) -> u8 {
    // Clamped to 0..=100 first, so it always fits
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let percent = progress.clamp(0.0, 100.0).floor() as u8;
    percent
}

/// The video `video_id` of `source`, as its download names it.
#[must_use]
pub fn video_download_key(source: &ApiSource, video_id: &Id) -> MediaRef {
    MediaRef::video(video_id.clone(), source.clone())
}

/// The video a download downloads, if it's a source's video.
#[must_use]
pub fn downloaded_video_key(item: &ApiDownloadItem) -> Option<MediaRef> {
    match item {
        ApiDownloadItem::Video {
            source: DownloadApiSource::Api(source),
            video_id,
            ..
        } => Some(video_download_key(source, video_id)),
        _ => None,
    }
}

/// Whether `video` is a downloaded file: a library video that is local.
fn is_downloaded_file(video: &ApiVideo) -> bool {
    video.api_source.is_library() && video.source == VideoSource::Local
}

/// What `video`'s download is named by: the source's video it downloads
/// (see [`video_origin`]), or itself for a video that is a downloaded file.
/// `None` for a video that can't be downloaded.
#[must_use]
pub fn video_download_target(video: &ApiVideo) -> Option<MediaRef> {
    if is_downloaded_file(video) {
        return Some(video.media_ref());
    }
    video_origin(video).map(|(source, id)| video_download_key(&source, &id))
}

/// Where each video's download is, by the video it downloads (see
/// [`video_download_key`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoDownloads(BTreeMap<MediaRef, VideoDownloadState>);

impl VideoDownloads {
    /// Where `video`'s download is: a video that is a downloaded file is
    /// downloaded, and a source's video is as its download is, if it has one.
    #[must_use]
    pub fn state(&self, video: &ApiVideo) -> Option<&VideoDownloadState> {
        if is_downloaded_file(video) {
            return Some(&VideoDownloadState::Downloaded);
        }
        self.0.get(&video_download_target(video)?)
    }

    /// Where the download of the video `key` names is, if it has one.
    #[must_use]
    pub fn get(&self, key: &MediaRef) -> Option<&VideoDownloadState> {
        self.0.get(key)
    }
}

impl FromIterator<(MediaRef, VideoDownloadState)> for VideoDownloads {
    fn from_iter<T: IntoIterator<Item = (MediaRef, VideoDownloadState)>>(iter: T) -> Self {
        Self(iter.into_iter().collect())
    }
}

/// The URL that downloads the video `key` names.
#[must_use]
pub fn video_download_url(key: &MediaRef) -> String {
    format!("{DOWNLOAD_URL}?{}", video_download_query(key))
}

/// The query naming the video `key` names to [`DOWNLOAD_URL`].
#[must_use]
pub fn video_download_query(key: &MediaRef) -> String {
    format!(
        "source={}&videoId={}",
        key.api_source(),
        encode_query_value(&key.id.to_string()),
    )
}

/// The action that downloads the video `key` names ([`Action::Download`]).
#[must_use]
pub fn video_download_action(key: &MediaRef) -> Action {
    Action::Download {
        query: video_download_query(key),
    }
}

/// How the action downloading `query` ([`Action::Download`]) appears in
/// rendered HTML.
#[cfg(test)]
pub(crate) fn rendered_download_action(query: &str) -> String {
    format!(
        r"\&quot;type\&quot;:\&quot;Download\&quot;,\&quot;query\&quot;:\&quot;{}\&quot;",
        query.replace('&', "&amp;")
    )
}

/// The URL that downloads the failed task `task_id` again.
#[must_use]
pub fn retry_download_url(task_id: u64) -> String {
    format!("{RETRY_DOWNLOAD_URL}?taskId={task_id}")
}

/// The query naming every video of the video playlist `playlist_id` of
/// `source` to [`DOWNLOAD_URL`] and [`CONFIRM_DOWNLOAD_URL`].
#[must_use]
pub fn video_playlist_download_query(playlist_id: &Id, source: &ApiSource) -> String {
    format!(
        "source={source}&videoPlaylistId={}",
        encode_query_value(&playlist_id.to_string()),
    )
}

/// The query naming every video of the channel `channel_id`'s `tab` of
/// `source`, sorted as `sort` says, to [`DOWNLOAD_URL`] and
/// [`CONFIRM_DOWNLOAD_URL`].
#[must_use]
pub fn channel_tab_download_query(
    channel_id: &Id,
    source: &ApiSource,
    tab: ChannelTab,
    sort: Option<ChannelSort>,
) -> String {
    let sort = sort.map_or_default(|sort| format!("&sort={sort}"));
    format!(
        "source={source}&channelId={}&tab={tab}{sort}",
        encode_query_value(&channel_id.to_string()),
    )
}

/// The URL that asks to confirm downloading every video `query` names.
#[must_use]
pub fn confirm_download_url(query: &str) -> String {
    format!("{CONFIRM_DOWNLOAD_URL}?{query}")
}

/// DOM element ID of the download control a row shows for the video `key`
/// names ([`video_download_icon`]).
#[must_use]
pub fn video_download_icon_id(key: &MediaRef) -> String {
    media_element_id("download", key)
}

/// DOM element ID of the download button a video's page shows for it
/// ([`video_download_button`]).
#[must_use]
pub fn video_download_button_id(key: &MediaRef) -> String {
    media_element_id("download-button", key)
}

/// How tall a row's download control is.
pub const ROW_DOWNLOAD_ICON_SIZE: u16 = 16;

/// Renders the download control a row shows beside its play and queue
/// buttons, for the video `key` names.
///
/// It's `size` pixels tall and shows where its download is: a button that
/// downloads it, "Queued" or how far it is (opening the downloads), a check
/// that opens the downloaded videos, or a button that tries again.
#[must_use]
pub fn video_download_icon(
    key: &MediaRef,
    state: Option<&VideoDownloadState>,
    size: u16,
) -> Containers {
    let id = video_download_icon_id(key);

    match state {
        None => container! {
            button id=(id) width=(size) height=(size) fx-click=(video_download_action(key)) {
                image width=(size) height=(size) src=(public_img!("download-white.svg"));
            }
        },
        Some(VideoDownloadState::Queued) => row_download_link(&id, size, "Queued"),
        Some(VideoDownloadState::Downloading { percent }) => row_download_link(
            &id,
            size,
            &percent.map_or_else(
                || "Downloading".to_string(),
                |percent| format!("{percent}%"),
            ),
        ),
        Some(VideoDownloadState::Downloaded) => container! {
            anchor id=(id) href=(DOWNLOADED_VIDEOS_URL) width=(size) height=(size) {
                image width=(size) height=(size) src=(public_img!("checkmark-white.svg"));
            }
        },
        Some(VideoDownloadState::Failed { task_id, .. }) => container! {
            button
                id=(id)
                height=(size)
                color=#f77
                font-size=12
                hx-post=(retry_download_url(*task_id))
            {
                "Retry"
            }
        },
    }
}

/// Renders a row's download control while its download is waiting or
/// running: `label` (where it is), opening the downloads.
fn row_download_link(id: &str, size: u16, label: &str) -> Containers {
    container! {
        anchor id=(id) href=(DOWNLOADS_URL) height=(size) justify-content=center color=#aaa font-size=12 {
            (label)
        }
    }
}

/// Renders `video`'s download control (see [`video_download_icon`]) from
/// where `downloads` says its download is. Nothing for a video that can't be
/// downloaded.
#[must_use]
pub fn video_download_icon_for(
    video: &ApiVideo,
    downloads: &VideoDownloads,
    size: u16,
) -> Containers {
    video_download_target(video).map_or_else(
        || container! {},
        |key| video_download_icon(&key, downloads.state(video), size),
    )
}

/// Renders the download button a video's page shows among its actions for
/// the video `key` names.
///
/// It shows where its download is: "Download", how far it is (opening the
/// downloads), "Downloaded" (opening the downloaded videos), or "Retry
/// download" with why it failed.
#[must_use]
pub fn video_download_button(key: &MediaRef, state: Option<&VideoDownloadState>) -> Containers {
    let icon = public_img!("download.svg");
    let button = match state {
        None => action_button("Download", icon, video_download_action(key)),
        Some(VideoDownloadState::Queued) => action_link("Queued", icon, DOWNLOADS_URL),
        Some(VideoDownloadState::Downloading { percent }) => {
            let label = percent.map_or_else(
                || "Downloading".to_string(),
                |percent| format!("Downloading {percent}%"),
            );
            action_link(&label, icon, DOWNLOADS_URL)
        }
        Some(VideoDownloadState::Downloaded) => action_link(
            "Downloaded",
            public_img!("checkmark.svg"),
            DOWNLOADED_VIDEOS_URL,
        ),
        Some(VideoDownloadState::Failed { task_id, .. }) => action_button(
            "Retry download",
            icon,
            OnClick::Post(retry_download_url(*task_id)),
        ),
    };
    let error = match state {
        Some(VideoDownloadState::Failed { error, .. }) => {
            Some(error.as_deref().unwrap_or("The download failed"))
        }
        _ => None,
    };

    container! {
        div id=(video_download_button_id(key)) direction=row align-items=center gap=8 {
            (button)
            @if let Some(error) = error {
                div color=#f77 font-size=12 max-width=260 { (error) }
            }
        }
    }
}

/// The download controls of the video `key` names, where its download is
/// now (`state`): its rows' and its page's, to show again wherever a page
/// has them.
#[must_use]
pub fn video_download_controls(key: &MediaRef, state: Option<&VideoDownloadState>) -> Containers {
    let mut controls = video_download_icon(key, state, ROW_DOWNLOAD_ICON_SIZE);
    controls.extend(video_download_button(key, state));
    controls
}

/// Renders the dialog shown while the videos to download are counted,
/// before [`confirm_download_all`] asks to confirm downloading them.
#[must_use]
pub fn counting_dialog() -> Containers {
    crate::dialog(&container! {
        h2 { "Counting the videos\u{2026}" }
        div color=#aaa { "A long list takes a moment." }
    })
}

/// Renders the dialog that confirms downloading `count` videos of `what`.
///
/// `what` is like "“The Playlist”", and confirming posts `query` to
/// [`DOWNLOAD_URL`]. When there are more than were counted (`more`), it
/// says it downloads the first `count`. With nothing to download, it says
/// so.
#[must_use]
pub fn confirm_download_all(what: &str, count: usize, more: bool, query: &str) -> Containers {
    if count == 0 {
        return confirm_dialog_with_details(
            "Nothing to download",
            &format!("{what} has no videos to download."),
            vec![DialogChoice::Dismiss("OK")],
        );
    }
    let videos = if count == 1 {
        "1 video".to_string()
    } else {
        format!("{count} videos")
    };
    let question = if more {
        format!("Download the first {videos} of {what}?")
    } else if count == 1 {
        format!("Download the video of {what}?")
    } else {
        format!("Download all {videos} of {what}?")
    };
    let confirm = format!("Download {videos}");

    confirm_dialog_with_details(
        &question,
        "Their audio is saved on the server, and they play from there. Follow them in \
         Downloads, then find them in Library \u{2192} Videos.",
        vec![
            DialogChoice::Dismiss("Cancel"),
            DialogChoice::Post(&confirm, format!("{DOWNLOAD_URL}?{query}")),
        ],
    )
}

/// What's downloading now that `tasks` are queued, as its toast says: the
/// title of the one thing, or how many videos or tracks.
#[must_use]
pub fn downloading_message(tasks: &[ApiDownloadTask]) -> String {
    let videos = tasks
        .iter()
        .filter(|task| matches!(task.item, ApiDownloadItem::Video { .. }))
        .count();
    let tracks = tasks
        .iter()
        .filter(|task| matches!(task.item, ApiDownloadItem::Track { .. }))
        .count();
    let title = tasks.iter().find_map(|task| match &task.item {
        ApiDownloadItem::Video { title, .. } | ApiDownloadItem::Track { title, .. } => Some(title),
        ApiDownloadItem::AlbumCover { .. } | ApiDownloadItem::ArtistCover { .. } => None,
    });

    match (videos, tracks, title) {
        (0, 0, _) if tasks.is_empty() => "Nothing new to download".to_string(),
        (0, 0, _) => "Downloading the artwork".to_string(),
        (1, 0, Some(title)) | (0, 1, Some(title)) => {
            format!("Downloading \u{201c}{title}\u{201d}")
        }
        (videos, 0, _) => format!("Downloading {videos} videos"),
        (0, tracks, _) => format!("Downloading {tracks} tracks"),
        (videos, tracks, _) => format!("Downloading {} items", videos + tracks),
    }
}

/// Renders the toast saying `tasks` are downloading, linking to the
/// downloads.
#[must_use]
pub fn downloading_toast(tasks: &[ApiDownloadTask]) -> Containers {
    toast_with_link(&downloading_message(tasks), "View downloads", DOWNLOADS_URL)
}

/// Download page tab selection.
#[derive(Debug, PartialEq, Eq, Clone, Copy, EnumString, AsRefStr)]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum DownloadTab {
    /// Currently active download tasks.
    Current,
    /// Historical download tasks.
    History,
}

impl std::fmt::Display for DownloadTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

/// Renders the button for what can be done with a download task: retry it
/// once it failed or was cancelled, or cancel it while it waits or runs.
fn task_button(task: &ApiDownloadTask) -> Containers {
    let (label, route) = match task.state {
        ApiDownloadTaskState::Error | ApiDownloadTaskState::Cancelled => ("Retry", "retry"),
        ApiDownloadTaskState::Pending
        | ApiDownloadTaskState::Started
        | ApiDownloadTaskState::Paused => ("Cancel", "cancel"),
        ApiDownloadTaskState::Finished => return container! {},
    };

    container! {
        button hx-post=(format!("/downloads/{route}?taskId={}", task.id)) {
            (label)
        }
    }
}

/// DOM element ID for where a download task's file is saved, on its card.
#[must_use]
pub fn download_file_id(task_id: u64) -> String {
    format!("download-task-{task_id}-file")
}

/// DOM element ID for a download task's progress line.
#[must_use]
pub fn download_progress_id(task_id: u64) -> String {
    format!("download-task-{task_id}-progress")
}

/// Renders a running download's progress: how much of how much is
/// downloaded, the percent, and the speed, updated live as it runs.
#[must_use]
pub fn download_progress(
    task_id: u64,
    bytes: u64,
    total_bytes: Option<u64>,
    speed: Option<u64>,
) -> Containers {
    let total = total_bytes.filter(|total| *total > 0);
    #[allow(clippy::cast_precision_loss)]
    let progress = total.map(|total| bytes as f64 / total as f64 * 100.0);
    let parts = [
        Some(total.map_or_else(
            || format_size(bytes),
            |total| format!("{} of {}", format_size(bytes), format_size(total)),
        )),
        progress.map(|progress| format!("{}%", percent(progress))),
        speed.map(|speed| format!("{}/s", format_size(speed))),
    ];

    container! {
        div id=(download_progress_id(task_id)) color=#aaa {
            (parts.into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} "))
        }
    }
}

/// Renders where a download task is, under its title: its progress while
/// it runs, its size once it's done, or why it failed.
fn task_status(task: &ApiDownloadTask) -> Containers {
    match task.state {
        ApiDownloadTaskState::Started => {
            download_progress(task.id, task.bytes, task.total_bytes, task.speed)
        }
        ApiDownloadTaskState::Finished => container! {
            div color=#aaa {
                (match task.outcome {
                    Some(DownloadOutcome::Replaced) => "Downloaded again",
                    Some(DownloadOutcome::Skipped) => "Already downloaded",
                    Some(DownloadOutcome::Downloaded) | None => "Downloaded",
                })
                @if task.bytes > 0 {
                    (format!(" \u{b7} {}", format_size(task.bytes)))
                }
            }
        },
        ApiDownloadTaskState::Error => container! {
            div color=#f77 { (task.error.as_deref().unwrap_or("The download failed")) }
        },
        ApiDownloadTaskState::Pending => container! { div color=#aaa { "Queued" } },
        ApiDownloadTaskState::Paused => container! { div color=#aaa { "Paused" } },
        ApiDownloadTaskState::Cancelled => container! { div color=#aaa { "Cancelled" } },
    }
}

/// Renders an album's cover `size` pixels wide. See [`crate::cover_img`].
fn album_cover_img(
    host: &str,
    album_id: &Id,
    source: &ApiSource,
    contains_cover: bool,
    size: u16,
) -> Containers {
    crate::cover_img(
        size,
        contains_cover
            .then_some(|pixels| album_cover_url(host, album_id, source, true, pixels, pixels)),
    )
}

/// Renders the thumbnail of the video `video_id` from `source` `size`
/// pixels wide, from the server, when it has one. See [`crate::cover_img`].
fn video_thumbnail_img(
    host: &str,
    video_id: &Id,
    source: ApiSource,
    contains_cover: bool,
    size: u16,
) -> Containers {
    let artwork = contains_cover.then(|| ArtworkRef::video(video_id.clone(), source));
    artwork_ref_img(host, artwork.as_ref(), size)
}

/// Renders an artist's cover `size` pixels wide. See [`crate::cover_img`].
fn artist_cover_img(
    host: &str,
    artist_id: &Id,
    source: &ApiSource,
    contains_cover: bool,
    size: u16,
) -> Containers {
    crate::cover_img(
        size,
        contains_cover
            .then_some(|pixels| artist_cover_url(host, artist_id, source, true, pixels, pixels)),
    )
}

/// The edge length of a download task's cover.
const TASK_COVER_SIZE: u16 = 80;

/// Renders a download task's cover, linking to what it downloads.
fn task_cover(host: &str, item: &ApiDownloadItem) -> Containers {
    let size = TASK_COVER_SIZE;
    let album_url = |album_id: &Id, source: &DownloadApiSource| {
        album_page_url(
            &album_id.to_string(),
            false,
            Some(&source.into()),
            None,
            None,
            None,
        )
    };
    let (href, cover) = match item {
        ApiDownloadItem::Track {
            source,
            album_id,
            contains_cover,
            ..
        }
        | ApiDownloadItem::AlbumCover {
            source,
            album_id,
            contains_cover,
            ..
        } => (
            album_url(album_id, source),
            album_cover_img(host, album_id, &source.into(), *contains_cover, size),
        ),
        ApiDownloadItem::ArtistCover {
            source,
            artist_id,
            album_id,
            contains_cover,
            ..
        } => (
            album_url(album_id, source),
            artist_cover_img(host, artist_id, &source.into(), *contains_cover, size),
        ),
        ApiDownloadItem::Video {
            source,
            video_id,
            contains_cover,
            ..
        } => (
            video_page_url(video_id, &source.into()),
            video_thumbnail_img(host, video_id, source.into(), *contains_cover, size),
        ),
    };

    container! {
        div {
            anchor href=(href) { (cover) }
        }
    }
}

/// Renders what a download task downloads, in a line.
fn task_title(task: &ApiDownloadTask) -> Containers {
    match &task.item {
        ApiDownloadItem::Track {
            source,
            track_id,
            title,
            ..
        } => container! {
            "Track (" (track_id.to_string()) ") - " (title) " - " (task.state.to_string()) " - " (source.as_ref())
        },
        ApiDownloadItem::AlbumCover {
            album_id, title, ..
        } => container! {
            "Album (" (album_id.to_string()) ") cover - " (title) " - " (task.state.to_string())
        },
        ApiDownloadItem::ArtistCover {
            artist_id,
            album_id,
            title,
            ..
        } => container! {
            "Artist (" (artist_id.to_string()) ") (album_id: " (album_id.to_string()) ") cover - " (title) " - " (task.state.to_string())
        },
        ApiDownloadItem::Video {
            source,
            video_id,
            channel_id,
            channel,
            title,
            ..
        } => container! {
            "Video (" (video_id.to_string()) ") - " (title)
            @if let Some(channel) = channel {
                " - "
                @if let Some(channel_id) = channel_id {
                    anchor href=(channel_page_url(channel_id, &source.into())) { (channel) }
                } @else {
                    (channel)
                }
            }
            " - " (task.state.to_string()) " - " (source.as_ref())
        },
    }
}

/// Renders a download task's card: its cover, what it downloads, where it's
/// saved, and where it is (see [`task_status`]), with what can be done
/// with it.
fn download_task(host: &str, task: &ApiDownloadTask) -> Containers {
    container! {
        div
            direction=row
            gap=20
            background=#111
            align-items=center
            padding-x=18
            padding-y=20
            border-radius=6
        {
            (task_cover(host, &task.item))
            // Takes the card's room and no more, whatever it holds
            div flex=1 gap=5 overflow-x=hidden {
                div direction=row align-items=center gap=10 {
                    div { (task_title(task)) }
                    (task_button(task))
                }
                // One line, cut short at the card's edge: a server's path is
                // long and has no spaces to wrap at
                div
                    id=(download_file_id(task.id))
                    overflow-x=hidden
                    white-space=preserve
                    text-overflow=ellipsis
                {
                    (task.file_path)
                }
                (task_status(task))
            }
        }
    }
}

/// Renders the downloads page content.
///
/// Displays download tasks with tabs for current and historical tasks.
#[must_use]
pub fn downloads_page_content(
    host: &str,
    tasks: &Page<ApiDownloadTask>,
    active_tab: DownloadTab,
) -> Containers {
    container! {
        div
            padding-x=30
            padding-y=15
            background=(DARK_BACKGROUND)
            direction=row
            align-items=center
        {
            h1 { "Downloads" }
        }
        div padding-x=30 padding-y=5 {
            div direction=row gap=5 {
                (tab_link(
                    &format!("{DOWNLOADS_URL}?tab={}", DownloadTab::Current),
                    "Current Tasks",
                    active_tab == DownloadTab::Current,
                ))
                (tab_link(
                    &format!("{DOWNLOADS_URL}?tab={}", DownloadTab::History),
                    "History",
                    active_tab == DownloadTab::History,
                ))
                div flex=1 direction=row justify-content=end align-items=center gap=15 {
                    anchor href=(DOWNLOADED_VIDEOS_URL) color=#aaa { "Downloaded videos \u{2192}" }
                    @if active_tab == DownloadTab::History && !tasks.is_empty() {
                        button
                            hx-post="/downloads/clear-history"
                            border-radius=5
                            background=#26292b
                            border="1, #3a3d40"
                            padding-x=10
                            padding-y=5
                        {
                            "Clear history"
                        }
                    }
                }
            }
            (downloads_content(host, tasks, active_tab))
        }
    }
}

/// How many more download tasks "Show more" shows.
pub const DOWNLOADS_PAGE_SIZE: u32 = 30;

/// Renders the list of download tasks in `tab`, with a link to show more
/// when there are more.
#[must_use]
pub fn downloads_content(
    host: &str,
    tasks: &Page<ApiDownloadTask>,
    tab: DownloadTab,
) -> Containers {
    container! {
        div
            #downloads-content
            background=#333
            gap=10
            padding=10
            border-radius=10
            border-top-left-radius=0
        {
            @if tasks.is_empty() {
                "No download tasks"
            } @else {
                @for task in tasks.iter() {
                    (download_task(host, task))
                }
                @if tasks.has_more() {
                    anchor
                        href={(DOWNLOADS_URL)"?tab="(tab)"&limit="(tasks.limit() + DOWNLOADS_PAGE_SIZE)}
                        color=#aaa
                    {
                        "Show more"
                    }
                }
            }
        }
    }
}

/// Renders the complete downloads page within the application layout.
#[must_use]
pub fn downloads(
    state: &State,
    tasks: &Page<ApiDownloadTask>,
    active_tab: DownloadTab,
) -> Containers {
    let Some(connection) = &state.connection else {
        return container! {};
    };

    page(
        state,
        &downloads_page_content(&connection.api_url, tasks, active_tab),
    )
}

#[cfg(test)]
mod tests {
    use moosicbox_downloader::{DownloadApiSource, api::models::ApiDownloadTask};
    use moosicbox_music_models::{ApiSource, id::Id};

    use super::*;

    fn render(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    fn video_task(channel: Option<(&str, &str)>) -> ApiDownloadTask {
        ApiDownloadTask {
            id: 4,
            state: ApiDownloadTaskState::Started,
            item: ApiDownloadItem::Video {
                source: DownloadApiSource::Api(ApiSource::register(
                    "DownloadsUiTube",
                    "Downloads UI Tube",
                )),
                video_id: Id::from("dQw4w9WgXcQ"),
                quality: moosicbox_downloader::AudioQualityTier::Highest,
                channel_id: channel.map(|(id, _)| Id::from(id)),
                channel: channel.map(|(_, name)| name.to_string()),
                title: "Never Gonna Give You Up".to_string(),
                contains_cover: true,
            },
            file_path: "/downloads/Rick_Astley/Never_Gonna_Give_You_Up_dQw4w9WgXcQ.opus"
                .to_string(),
            progress: 50.0,
            bytes: 1024 * 1024,
            total_bytes: Some(2 * 1024 * 1024),
            error: None,
            outcome: None,
            speed: None,
        }
    }

    #[test_log::test]
    fn a_video_download_shows_its_title_channel_file_and_progress() {
        let html = render(&download_task(
            "http://host",
            &video_task(Some(("UC1", "Rick Astley"))),
        ));
        assert!(
            html.contains(
                r#"Video (dQw4w9WgXcQ) - Never Gonna Give You Up - <a href="/channels?channelId=UC1&amp;source=DownloadsUiTube">Rick Astley</a> - started"#
            ),
            "{html}"
        );
        // Its thumbnail opens its page
        assert!(
            html.contains(
                r#"<a href="/videos?videoId=dQw4w9WgXcQ&amp;source=DownloadsUiTube"><img"#
            ),
            "{html}"
        );
        // Its file, on one line cut short at the card's edge
        assert!(
            html.contains(&format!(
                r#"<div id="{}" sx-overflow-x="hidden" sx-text-overflow="ellipsis" sx-white-space="preserve">/downloads/Rick_Astley/Never_Gonna_Give_You_Up_dQw4w9WgXcQ.opus<"#,
                download_file_id(4)
            )),
            "{html}"
        );
        // Its Cancel button sits beside what it downloads
        assert!(
            html.contains("hx-post=\"/downloads/cancel?taskId=4\""),
            "{html}"
        );
        assert!(
            html.contains(r#"href="/channels?channelId=UC1&amp;source=DownloadsUiTube""#),
            "{html}"
        );
        assert!(html.contains(&download_progress_id(4)), "{html}");
        // Its thumbnail comes from the server.
        assert!(
            html.contains("http://host/files/videos/dQw4w9WgXcQ/80x80?source=DownloadsUiTube&amp;"),
            "{html}"
        );

        // Without a thumbnail, the placeholder.
        let mut bare = video_task(None);
        if let ApiDownloadItem::Video { contains_cover, .. } = &mut bare.item {
            *contains_cover = false;
        }
        let html = render(&download_task("http://host", &bare));
        assert!(!html.contains("/files/videos/"), "{html}");
        assert!(html.contains("album.svg"), "{html}");

        // Without a channel, there's nothing to link to.
        let html = render(&download_task("http://host", &video_task(None)));
        assert!(
            html.contains("Video (dQw4w9WgXcQ) - Never Gonna Give You Up - started"),
            "{html}"
        );
        assert!(!html.contains("/channels?"), "{html}");
    }

    fn tube() -> ApiSource {
        ApiSource::register("DownloadsUiTube", "Downloads UI Tube")
    }

    fn key() -> MediaRef {
        video_download_key(&tube(), &Id::from("v 1"))
    }

    #[test_log::test]
    fn a_videos_download_is_named_by_the_sources_video_it_downloads() {
        let from_source = ApiVideo {
            video_id: Id::from("v 1"),
            source: VideoSource::Api(tube()),
            api_source: tube(),
            ..ApiVideo::default()
        };
        assert_eq!(video_download_target(&from_source), Some(key()));
        let downloads =
            std::iter::once((key(), VideoDownloadState::Queued)).collect::<VideoDownloads>();
        assert_eq!(
            downloads.state(&from_source),
            Some(&VideoDownloadState::Queued)
        );

        // A library video added from the source is that video's download
        let added = ApiVideo {
            video_id: Id::Number(4),
            source: VideoSource::Api(tube()),
            sources: moosicbox_music_models::ApiSources::default()
                .with_source(tube(), Id::from("v 1")),
            api_source: ApiSource::library(),
            ..ApiVideo::default()
        };
        assert_eq!(video_download_target(&added), Some(key()));
        assert_eq!(downloads.state(&added), Some(&VideoDownloadState::Queued));

        // A local file is downloaded, whatever's known
        let file = ApiVideo {
            source: VideoSource::Local,
            ..added.clone()
        };
        assert_eq!(
            VideoDownloads::default().state(&file),
            Some(&VideoDownloadState::Downloaded)
        );
        // A library video from nowhere can't be downloaded
        let nowhere = ApiVideo {
            sources: moosicbox_music_models::ApiSources::default(),
            ..added
        };
        assert_eq!(video_download_target(&nowhere), None);
        assert_eq!(
            render(&video_download_icon_for(&nowhere, &downloads, 16)),
            ""
        );
    }

    #[test_log::test]
    fn a_rows_download_control_shows_where_its_download_is() {
        let id = "id=\"download-video-downloadsuitube-v-1\"";
        let icon =
            |state: Option<&VideoDownloadState>| render(&video_download_icon(&key(), state, 16));

        let download = icon(None);
        assert!(download.contains(id), "{download}");
        assert!(
            download.contains(&rendered_download_action(
                "source=DownloadsUiTube&videoId=v%201"
            )),
            "{download}"
        );
        assert!(!download.contains("hx-post"), "{download}");
        assert!(download.contains("download-white.svg"), "{download}");

        let queued = icon(Some(&VideoDownloadState::Queued));
        assert!(
            queued.contains(id) && queued.contains(">Queued<"),
            "{queued}"
        );
        assert!(!queued.contains("hx-post"), "{queued}");
        // Waiting or running, it opens the downloads
        assert!(queued.contains("href=\"/downloads\""), "{queued}");

        let running = icon(Some(&VideoDownloadState::Downloading { percent: Some(42) }));
        assert!(
            running.contains(id) && running.contains(">42%<"),
            "{running}"
        );
        assert!(running.contains("href=\"/downloads\""), "{running}");
        let starting = icon(Some(&VideoDownloadState::Downloading { percent: None }));
        assert!(starting.contains(">Downloading<"), "{starting}");

        let done = icon(Some(&VideoDownloadState::Downloaded));
        assert!(done.contains(id), "{done}");
        assert!(done.contains("checkmark-white.svg"), "{done}");
        assert!(
            done.contains("href=\"/library-videos?downloaded=true\""),
            "the check opens the downloaded videos: {done}"
        );

        let failed = icon(Some(&VideoDownloadState::Failed {
            task_id: 7,
            error: Some("No room".into()),
        }));
        assert!(
            failed.contains(id) && failed.contains(">Retry<"),
            "{failed}"
        );
        assert!(
            failed.contains("hx-post=\"/downloads/retry?taskId=7\""),
            "{failed}"
        );
    }

    #[test_log::test]
    fn a_video_pages_download_button_shows_where_its_download_is() {
        let id = "id=\"download-button-video-downloadsuitube-v-1\"";
        let button =
            |state: Option<&VideoDownloadState>| render(&video_download_button(&key(), state));

        let download = button(None);
        assert!(
            download.contains(id) && download.contains(">Download<"),
            "{download}"
        );
        assert!(
            download.contains(&rendered_download_action(
                "source=DownloadsUiTube&videoId=v%201"
            )),
            "{download}"
        );

        let running = button(Some(&VideoDownloadState::Downloading { percent: Some(7) }));
        assert!(running.contains("Downloading 7%"), "{running}");
        assert!(running.contains("href=\"/downloads\""), "{running}");
        let queued = button(Some(&VideoDownloadState::Queued));
        assert!(
            queued.contains(">Queued<") && queued.contains("href=\"/downloads\""),
            "{queued}"
        );

        let done = button(Some(&VideoDownloadState::Downloaded));
        assert!(done.contains(">Downloaded<"), "{done}");
        assert!(
            done.contains("href=\"/library-videos?downloaded=true\""),
            "{done}"
        );

        let failed = button(Some(&VideoDownloadState::Failed {
            task_id: 9,
            error: Some("The video has no audio-only stream to download".into()),
        }));
        assert!(failed.contains("Retry download"), "{failed}");
        assert!(
            failed.contains("hx-post=\"/downloads/retry?taskId=9\""),
            "{failed}"
        );
        assert!(
            failed.contains("The video has no audio-only stream to download"),
            "it says why: {failed}"
        );
        let unexplained = button(Some(&VideoDownloadState::Failed {
            task_id: 9,
            error: None,
        }));
        assert!(unexplained.contains("The download failed"), "{unexplained}");

        // Its controls redraw both
        let both = render(&video_download_controls(&key(), None));
        assert!(
            both.contains("download-video-") && both.contains("download-button-video-"),
            "{both}"
        );
    }

    #[test_log::test]
    fn a_tasks_state_is_where_its_videos_download_is() {
        let task = |state, total_bytes, progress| ApiDownloadTask {
            state,
            total_bytes,
            progress,
            ..video_task(None)
        };
        assert_eq!(
            VideoDownloadState::of_task(&task(ApiDownloadTaskState::Pending, None, 0.0)),
            Some(VideoDownloadState::Queued)
        );
        assert_eq!(
            VideoDownloadState::of_task(&task(ApiDownloadTaskState::Started, Some(10), 55.9)),
            Some(VideoDownloadState::Downloading { percent: Some(55) })
        );
        assert_eq!(
            VideoDownloadState::of_task(&task(ApiDownloadTaskState::Started, None, 0.0)),
            Some(VideoDownloadState::Downloading { percent: None })
        );
        assert_eq!(
            VideoDownloadState::of_task(&task(ApiDownloadTaskState::Finished, None, 100.0)),
            Some(VideoDownloadState::Downloaded)
        );
        assert_eq!(
            VideoDownloadState::of_task(&ApiDownloadTask {
                error: Some("why".into()),
                ..task(ApiDownloadTaskState::Error, None, 0.0)
            }),
            Some(VideoDownloadState::Failed {
                task_id: 4,
                error: Some("why".into())
            })
        );
        assert_eq!(
            VideoDownloadState::of_task(&task(ApiDownloadTaskState::Cancelled, None, 0.0)),
            None
        );
        assert_eq!(percent(-3.0), 0);
        assert_eq!(percent(250.0), 100);
        assert_eq!(
            downloaded_video_key(&video_task(None).item),
            Some(video_download_key(&tube(), &Id::from("dQw4w9WgXcQ")))
        );
    }

    #[test_log::test]
    fn finished_and_failed_tasks_say_their_size_and_why() {
        let finished = render(&download_task(
            "http://host",
            &ApiDownloadTask {
                state: ApiDownloadTaskState::Finished,
                bytes: 3 * 1024 * 1024,
                total_bytes: Some(3 * 1024 * 1024),
                progress: 100.0,
                ..video_task(None)
            },
        ));
        assert!(finished.contains("Downloaded · 3.0 MiB"), "{finished}");

        let failed = render(&download_task(
            "http://host",
            &ApiDownloadTask {
                state: ApiDownloadTaskState::Error,
                error: Some("The download folder's disk is full".into()),
                ..video_task(None)
            },
        ));
        assert!(
            failed.contains("The download folder's disk is full"),
            "{failed}"
        );
        assert!(failed.contains(">Retry<"), "{failed}");

        let progress = render(&download_progress(4, 512, Some(2048), Some(1024)));
        assert!(
            progress.contains("512 B of 2.0 KiB · 25% · 1.0 KiB/s"),
            "{progress}"
        );
        let unknown = render(&download_progress(4, 512, None, None));
        assert!(unknown.contains(">512 B<"), "{unknown}");
    }

    #[test_log::test]
    fn a_task_says_what_became_of_its_file_and_can_be_cancelled_until_it_ends() {
        for (outcome, label) in [
            (None, "Downloaded"),
            (Some(DownloadOutcome::Downloaded), "Downloaded"),
            (Some(DownloadOutcome::Replaced), "Downloaded again"),
            (Some(DownloadOutcome::Skipped), "Already downloaded"),
        ] {
            let task = ApiDownloadTask {
                state: ApiDownloadTaskState::Finished,
                outcome,
                bytes: 0,
                ..video_task(None)
            };
            let status = render(&task_status(&task));
            assert!(status.contains(&format!(">{label}<")), "{status}");
            assert_eq!(render(&task_button(&task)), "");
        }
        for state in [
            ApiDownloadTaskState::Pending,
            ApiDownloadTaskState::Started,
            ApiDownloadTaskState::Paused,
        ] {
            let task = ApiDownloadTask {
                state,
                ..video_task(None)
            };
            let button = render(&task_button(&task));
            assert!(button.contains("/downloads/cancel?taskId="), "{button}");
        }
    }

    #[test_log::test]
    fn downloading_says_what_and_links_to_the_downloads() {
        let video = video_task(None);
        assert_eq!(
            downloading_message(std::slice::from_ref(&video)),
            "Downloading \u{201c}Never Gonna Give You Up\u{201d}"
        );
        assert_eq!(
            downloading_message(&[video.clone(), video.clone(), video.clone()]),
            "Downloading 3 videos"
        );
        assert_eq!(downloading_message(&[]), "Nothing new to download");
        let track = ApiDownloadTask {
            item: ApiDownloadItem::Track {
                source: DownloadApiSource::Api(tube()),
                track_id: Id::Number(1),
                quality: moosicbox_downloader::AudioQualityTier::Highest,
                artist_id: Id::Number(2),
                artist: "Artist".into(),
                album_id: Id::Number(3),
                album: "Album".into(),
                title: "Song".into(),
                contains_cover: false,
            },
            ..video.clone()
        };
        let cover = ApiDownloadTask {
            item: ApiDownloadItem::AlbumCover {
                source: DownloadApiSource::Api(tube()),
                artist_id: Id::Number(2),
                artist: "Artist".into(),
                album_id: Id::Number(3),
                title: "Album".into(),
                contains_cover: true,
            },
            ..video.clone()
        };
        assert_eq!(
            downloading_message(&[track.clone(), track.clone(), cover.clone()]),
            "Downloading 2 tracks"
        );
        assert_eq!(downloading_message(&[track, video]), "Downloading 2 items");
        assert_eq!(downloading_message(&[cover]), "Downloading the artwork");

        let toast = render(&downloading_toast(&[]));
        assert!(toast.contains("id=\"toast\""), "{toast}");
        assert!(toast.contains("View downloads"), "{toast}");
        assert!(toast.contains("href=\"/downloads\""), "{toast}");
    }

    #[test_log::test]
    fn downloading_many_asks_to_confirm_how_many() {
        let query = video_playlist_download_query(&Id::from("PL 1"), &tube());
        assert_eq!(query, "source=DownloadsUiTube&videoPlaylistId=PL%201");
        assert_eq!(
            confirm_download_url(&query),
            "/download/confirm?source=DownloadsUiTube&videoPlaylistId=PL%201"
        );
        assert_eq!(
            channel_tab_download_query(
                &Id::from("UC1"),
                &tube(),
                ChannelTab::Videos,
                Some(ChannelSort::Popular)
            ),
            "source=DownloadsUiTube&channelId=UC1&tab=VIDEOS&sort=POPULAR"
        );

        let all = render(&confirm_download_all(
            "\u{201c}The Playlist\u{201d}",
            42,
            false,
            &query,
        ));
        assert!(
            all.contains("Download all 42 videos of “The Playlist”?"),
            "{all}"
        );
        assert!(all.contains(">Download 42 videos<"), "{all}");
        assert!(
            all.contains("hx-post=\"/download?source=DownloadsUiTube&amp;videoPlaylistId=PL%201\""),
            "{all}"
        );
        assert!(all.contains(">Cancel<"), "{all}");

        let first = render(&confirm_download_all("it", 500, true, &query));
        assert!(
            first.contains("Download the first 500 videos of it?"),
            "{first}"
        );
        let one = render(&confirm_download_all("it", 1, false, &query));
        assert!(one.contains("Download the video of it?"), "{one}");
        assert!(one.contains(">Download 1 video<"), "{one}");
        let none = render(&confirm_download_all("it", 0, false, &query));
        assert!(none.contains("it has no videos to download."), "{none}");
        assert!(!none.contains("hx-post"), "{none}");

        assert!(render(&counting_dialog()).contains("Counting the videos"));
    }
}
