//! Download management UI components.
//!
//! This module provides UI templates for displaying download tasks, progress tracking,
//! and download history.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_downloader::api::models::{ApiDownloadItem, ApiDownloadTask, ApiDownloadTaskState};
use moosicbox_media_models::ArtworkRef;
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_paging::Page;
use strum::{AsRefStr, EnumString};

use crate::{
    DARK_BACKGROUND,
    albums::{album_cover_url, album_page_url},
    artists::artist_cover_url,
    formatting::format_size,
    media::{artwork_ref_img, channel_page_url, video_page_url},
    page,
    state::State,
    tab_link,
};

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
        ApiDownloadTaskState::Pending | ApiDownloadTaskState::Started => ("Cancel", "cancel"),
        ApiDownloadTaskState::Paused | ApiDownloadTaskState::Finished => return container! {},
    };

    container! {
        button hx-post=(format!("/downloads/{route}?taskId={}", task.id)) {
            (label)
        }
    }
}

/// DOM element ID for a download task's progress line.
#[must_use]
pub fn download_progress_id(task_id: u64) -> String {
    format!("download-task-{task_id}-progress")
}

/// Renders a running download's progress: bytes downloaded, percent, and
/// speed, updated live as the download runs.
#[must_use]
pub fn download_progress(
    task_id: u64,
    bytes: u64,
    total_bytes: Option<u64>,
    speed: Option<u64>,
) -> Containers {
    #[allow(clippy::cast_precision_loss)]
    let percent = total_bytes
        .filter(|total| *total > 0)
        .map_or(0.0, |total| bytes as f64 / total as f64 * 100.0);

    container! {
        div id=(download_progress_id(task_id)) {
            @if let Some(total_bytes) = total_bytes {
                (format!("{}/{} MiB - ", format_size(bytes), format_size(total_bytes)))
            }
            (format!("{percent:.0}%"))
            @if let Some(speed) = speed {
                (format!(" - {} KiB/s", format_size(speed)))
            }
        }
    }
}

/// Renders a download task's progress from the task as last fetched.
fn download_task_progress(task: &ApiDownloadTask) -> Containers {
    download_progress(task.id, task.bytes, task.total_bytes, task.speed)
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

/// Renders a download task card with cover art, title, and progress information.
///
/// Displays different information based on the download item type (track, album cover,
/// artist cover, or video).
#[allow(clippy::too_many_lines)]
fn download_task(host: &str, task: &ApiDownloadTask) -> Containers {
    let item = &task.item;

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
            @let cover_size = 80;
            @match item {
                ApiDownloadItem::Track { source, track_id, album_id, title, contains_cover, .. } => {
                    div {
                        anchor href=(album_page_url(&album_id.to_string(), false, Some(&source.into()), None, None, None)) {
                            (album_cover_img(host, album_id, &source.into(), *contains_cover, cover_size))
                        }
                    }
                    div gap=5 {
                        div {
                            "Track (" (track_id.to_string()) ") - " (title) " - " (task.state.to_string()) " - " (source.as_ref())
                            (task_button(task))
                        }
                        div {
                            (task.file_path)
                        }
                        div {
                            @if task.state == ApiDownloadTaskState::Started {
                                (download_task_progress(task))
                            }
                        }
                    }
                }
                ApiDownloadItem::AlbumCover { source, album_id, title, contains_cover, .. } => {
                    div {
                        anchor href=(album_page_url(&album_id.to_string(), false, Some(&source.into()), None, None, None)) {
                            (album_cover_img(host, album_id, &source.into(), *contains_cover, cover_size))
                        }
                    }
                    div gap=5 {
                        div {
                            "Album (" (album_id.to_string()) ") cover - " (title) " - " (task.state.to_string())
                            (task_button(task))
                        }
                        div {
                            (task.file_path)
                        }
                        div {
                            @if task.state == ApiDownloadTaskState::Started {
                                (download_task_progress(task))
                            }
                        }
                    }
                }
                ApiDownloadItem::Video { source, video_id, channel_id, channel, title, contains_cover, .. } => {
                    div {
                        anchor href=(video_page_url(video_id, &source.into())) {
                            (video_thumbnail_img(host, video_id, source.into(), *contains_cover, cover_size))
                        }
                    }
                    div gap=5 {
                        div {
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
                            (task_button(task))
                        }
                        div {
                            (task.file_path)
                        }
                        div {
                            @if task.state == ApiDownloadTaskState::Started {
                                (download_task_progress(task))
                            }
                        }
                    }
                }
                ApiDownloadItem::ArtistCover { source, artist_id, album_id, title, contains_cover, .. } => {
                    div {
                        anchor href=(album_page_url(&album_id.to_string(), false, Some(&source.into()), None, None, None)) {
                            (artist_cover_img(host, artist_id, &source.into(), *contains_cover, cover_size))
                        }
                    }
                    div gap=5 {
                        div {
                            "Artist (" (artist_id.to_string()) ") (album_id: " (album_id.to_string()) ") cover - " (title) " - " (task.state.to_string())
                            (task_button(task))
                        }
                        div {
                            (task.file_path)
                        }
                        div {
                            @if task.state == ApiDownloadTaskState::Started {
                                (download_task_progress(task))
                            }
                        }
                    }
                }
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
                    &format!("/downloads?tab={}", DownloadTab::Current),
                    "Current Tasks",
                    active_tab == DownloadTab::Current,
                ))
                (tab_link(
                    &format!("/downloads?tab={}", DownloadTab::History),
                    "History",
                    active_tab == DownloadTab::History,
                ))
                @if active_tab == DownloadTab::History && !tasks.is_empty() {
                    div flex=1 direction=row justify-content=end align-items=center {
                        button
                            hx-post="/downloads/clear-history"
                            border-radius=5
                            background=#111
                            border="2, #222"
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
                        href={"/downloads?tab="(tab)"&limit="(tasks.limit() + DOWNLOADS_PAGE_SIZE)}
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
        assert!(
            html.contains("/downloads/Rick_Astley/Never_Gonna_Give_You_Up_dQw4w9WgXcQ.opus"),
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
}
