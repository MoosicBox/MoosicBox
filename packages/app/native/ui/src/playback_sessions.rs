//! Playback session management UI components.
//!
//! This module provides UI templates for listing playback sessions and for
//! switching between, renaming and deleting them, and scheduling their start.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_media_models::Playable as _;
use moosicbox_session_models::ApiSession;

use crate::{
    PLAYBACK_SESSIONS_CONTENT_ID, confirm_delete_url, media, public_img,
    schedules::session_schedules,
};

const ICON_SIZE: u16 = 20;
const PREVIEW_TRACKS: usize = 4;
const PREVIEW_COVER_SIZE: u16 = 40;

/// Renders the playback sessions list content.
///
/// Each session shows how many tracks are left, whether it's playing, and a
/// preview of what's next. Clicking a session makes it the current one.
#[must_use]
pub fn playback_sessions(
    host: &str,
    sessions: &[ApiSession],
    current_session_id: Option<u64>,
) -> Containers {
    container! {
        div id=(PLAYBACK_SESSIONS_CONTENT_ID) gap=10 padding-y=10 {
            @if sessions.is_empty() {
                "No playback sessions"
            }
            @for session in sessions {
                (session_card(host, session, current_session_id == Some(session.session_id)))
            }
        }
    }
}

/// Renders a session: a button that selects it, its rename field, its delete
/// button, and a preview of its upcoming items (tracks and videos alike).
fn session_card(host: &str, session: &ApiSession, current: bool) -> Containers {
    let session_url = format!("/playback-sessions?id={}", session.session_id);
    let confirm_delete = confirm_delete_url(
        &format!("Delete the playback session \"{}\"?", session.name),
        &session_url,
    );
    let upcoming = session
        .playlist
        .items
        .iter()
        .skip(usize::from(session.position.unwrap_or(0)))
        .collect::<Vec<_>>();
    let preview = &upcoming[..upcoming.len().min(PREVIEW_TRACKS)];

    container! {
        div
            gap=5
            padding=10
            border-radius=10
            background=(if current { "#282828" } else { "#181818" })
        {
            div direction=row gap=10 align-items=center {
                button
                    flex=1
                    direction=row
                    gap=5
                    align-items=center
                    hx-post=(format!("/playback-sessions/select?id={}", session.session_id))
                {
                    image
                        width=(ICON_SIZE)
                        height=(ICON_SIZE)
                        src=(public_img!("speaker-white.svg"));
                    (session.name)
                    @if current {
                        image
                            width=(ICON_SIZE)
                            height=(ICON_SIZE)
                            src=(public_img!("checkmark-white.svg"));
                    }
                    @if session.playing {
                        image
                            width=(ICON_SIZE)
                            height=(ICON_SIZE)
                            src=(public_img!("audio-white.svg"));
                    }
                }
                input
                    type=text
                    name="name"
                    value=(session.name)
                    width=150
                    hx-patch=(session_url)
                    hx-trigger="change";
                button hx-get=(confirm_delete) width=(ICON_SIZE) height=(ICON_SIZE) {
                    image
                        width=(ICON_SIZE)
                        height=(ICON_SIZE)
                        src=(public_img!("trash-white.svg"));
                }
            }
            (session_schedules(session))
            div { (queued_tracks_label(upcoming.len())) }
            @for item in preview {
                div direction=row gap=10 align-items=center {
                    (media::artwork_link(host, item, PREVIEW_COVER_SIZE))
                    (item.title())
                }
            }
        }
    }
}

/// Describes how many tracks are left in a session's queue.
fn queued_tracks_label(count: usize) -> String {
    match count {
        1 => "1 track queued".to_string(),
        count => format!("{count} tracks queued"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_tracks_label_pluralizes() {
        assert_eq!(queued_tracks_label(0), "0 tracks queued");
        assert_eq!(queued_tracks_label(1), "1 track queued");
        assert_eq!(queued_tracks_label(12), "12 tracks queued");
    }

    #[test]
    fn the_preview_shows_upcoming_tracks_and_videos() {
        let video = moosicbox_video_models::api::ApiVideo {
            title: "A Video".into(),
            thumbnails: vec![moosicbox_video_models::Thumbnail::new(
                "https://i.example/v.jpg",
            )],
            ..Default::default()
        };
        let track = moosicbox_music_models::api::ApiTrack {
            title: "A Song".into(),
            ..Default::default()
        };
        let session = ApiSession {
            session_id: 1,
            name: "Session".into(),
            position: Some(1),
            playlist: moosicbox_session_models::ApiSessionPlaylist {
                session_playlist_id: 1,
                items: vec![
                    track.clone().into(),
                    video.into(),
                    track.clone().into(),
                    track.clone().into(),
                    track.clone().into(),
                    track.into(),
                ],
            },
            ..Default::default()
        };

        let html: String = playback_sessions("http://host", &[session], Some(1))
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(html.contains("5 tracks queued"), "{html}");
        assert!(html.contains("A Video"), "{html}");
        assert!(
            html.contains("http://host/files/videos/0/") && !html.contains("i.example"),
            "{html}"
        );
        assert_eq!(html.matches("A Song").count(), 3, "four upcoming: {html}");
    }
}
