//! The now playing page.
//!
//! Shows the current item's artwork and details large (a track's album
//! cover, artist and album; a video's thumbnail and channel), a live spectrum
//! of what's playing filling the room left, the player's controls, a track's
//! lyrics when it has any, and the upcoming items. The page takes the player
//! bar's place, so it's built from the player bar's own pieces: the session
//! updates that keep the player bar current keep this page current too.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_media_models::ApiMediaItem;
use moosicbox_music_models::{AlbumVersionQuality, api::ApiTrack};
use moosicbox_session_models::ApiUpdateSession;
use moosicbox_video_models::api::ApiVideo;

use crate::{
    FOOTER_ICON_SIZE,
    albums::{album_cover_img_from_track, album_page_url},
    artists::artist_source_page_url,
    formatting::AlbumVersionQualityFormat as _,
    is_playing,
    lyrics::lyrics_slot,
    media,
    play_queue::play_queue_content,
    playback_quality_button, player_current_progress_from_state, player_page,
    schedules::sleep_timer_button,
    seek_bar,
    signal_path::signal_path_dot_slot,
    spectrum::spectrum,
    state::State,
    transport_controls, volume,
};

/// URL of the now playing page.
pub const NOW_PLAYING_URL: &str = "/now-playing";
/// DOM element ID for the now playing page's artwork and details.
pub const NOW_PLAYING_TRACK_ID: &str = "now-playing-track";
/// Size of the now playing page's artwork in pixels.
pub const NOW_PLAYING_ART_SIZE: u16 = 256;

/// Renders the now playing page.
#[must_use]
pub fn now_playing(state: &State) -> Containers {
    player_page(
        state,
        &container! {
            div direction=row height=100% {
                div flex=1 align-items=center gap=15 padding=20 overflow-y=auto {
                    (now_playing_track(state))
                    div width=100% max-width=600 flex=1 gap=10 {
                        (spectrum())
                        (seek_bar())
                        div direction=row justify-content=center {
                            (player_current_progress_from_state(state))
                        }
                        (transport_controls(state))
                        div direction=row justify-content=center align-items=center {
                            (volume(state, FOOTER_ICON_SIZE))
                            (playback_quality_button())
                            (sleep_timer_button())
                            (signal_path_dot_slot(is_playing(state)))
                        }
                    }
                }
                (lyrics_slot())
                div width=calc(min(450, 35%)) height=100% background=#282a2b {
                    (play_queue_content(state))
                }
            }
        },
    )
}

/// Renders the current item's artwork and details: its title, and links to
/// a track's artist and album, or to a video's channel.
#[must_use]
pub fn now_playing_track(state: &State) -> Containers {
    let item = state
        .player
        .playback
        .as_ref()
        .and_then(crate::state::PlaybackState::current_item);
    let host = state.connection.as_ref().map(|x| x.api_url.as_str());

    if let (Some(host), Some(item)) = (host, item) {
        match item {
            ApiMediaItem::Track(track) => track_details(host, track),
            ApiMediaItem::Video(video) => video_details(host, video),
        }
    } else {
        container! {
            div id=(NOW_PLAYING_TRACK_ID) color=#aaa { "Nothing is playing" }
        }
    }
}

/// Renders the now playing page's parts that a session update changes, for
/// when the page is shown: a new item brings its details, and loads its
/// lyrics.
#[must_use]
pub fn now_playing_updated(state: &State, update: &ApiUpdateSession) -> Containers {
    if update.position.is_some() || update.playlist.is_some() {
        let mut markup = now_playing_track(state);
        markup.extend(lyrics_slot());
        markup
    } else {
        container! {}
    }
}

/// Renders `track`'s artwork and details.
fn track_details(host: &str, track: &ApiTrack) -> Containers {
    let album_url = album_page_url(
        &track.album_id.to_string(),
        false,
        Some(&track.api_source),
        Some(&track.track_source),
        track.sample_rate,
        track.bit_depth,
    );
    let artist_url = artist_source_page_url(&track.artist_id.to_string(), &track.api_source);
    let quality = track_quality(track);
    let size = NOW_PLAYING_ART_SIZE;

    container! {
        div id=(NOW_PLAYING_TRACK_ID) align-items=center gap=8 text-align=center {
            anchor href=(album_url) width=(size) height=(size) margin-bottom=10 {
                (album_cover_img_from_track(host, track, size))
            }
            div font-size=24 { (track.title) }
            anchor href=(artist_url) color=#ccc { (track.artist) }
            anchor href=(album_url) color=#aaa { (track.album) }
            @if !quality.is_empty() {
                div color=#888 font-size=12 { (quality) }
            }
        }
    }
}

/// Renders `video`'s thumbnail and details: its title (both opening its
/// page) and its channel. It plays as audio (spec/media M5), so it shows
/// like a track.
fn video_details(host: &str, video: &ApiVideo) -> Containers {
    let item = ApiMediaItem::Video(video.clone());
    let channel_url = media::subtitle_page_url(&item);
    let size = NOW_PLAYING_ART_SIZE;

    container! {
        div id=(NOW_PLAYING_TRACK_ID) align-items=center gap=8 text-align=center {
            div width=(size) height=(size) margin-bottom=10 {
                (media::artwork_link(host, &item, size))
            }
            anchor href=(media::video_url(video)) font-size=24 { (video.title) }
            @if let Some(channel) = video.channel_name() {
                (media::optional_link(channel, channel_url.as_deref()))
            }
            // What it plays as is known once its stream is resolved
            div
                color=#888
                font-size=12
                hx-get=(media::video_quality_url(video))
                hx-trigger="load"
                hx-swap="children"
            {
                "Video"
            }
        }
    }
}

/// Describes `track`'s audio quality, like "FLAC 96 kHz 24-bit".
fn track_quality(track: &ApiTrack) -> String {
    AlbumVersionQuality {
        format: track.format,
        bit_depth: track.bit_depth,
        sample_rate: track.sample_rate,
        channels: track.channels,
        source: track.track_source.clone(),
    }
    .into_formatted()
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::api::ApiTrack;
    use moosicbox_session_models::RepeatMode;

    use super::*;
    use crate::state::{PlaybackState, PlayerState};

    fn state(position: u16, buffering: bool) -> State {
        let track = |title: &str| ApiTrack {
            title: title.into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration: 200.0,
            ..ApiTrack::default()
        };
        State {
            connection: Some(moosicbox_app_models::Connection {
                name: "Test".into(),
                api_url: "http://host".into(),
                profile: None,
                token: None,
            }),
            player: PlayerState {
                playback: Some(PlaybackState {
                    session_id: 1,
                    playing: true,
                    position,
                    seek: 12.0,
                    volume: 1.0,
                    items: vec![
                        track("First").into(),
                        track("Second").into(),
                        track("Third").into(),
                    ],
                    repeat: RepeatMode::Off,
                    shuffle: false,
                    buffering,
                }),
            },
            ..State::default()
        }
    }

    fn html(containers: &Containers) -> String {
        containers.iter().map(ToString::to_string).collect()
    }

    #[test_log::test]
    fn shows_the_current_track_and_the_upcoming_ones() {
        let page = html(&now_playing(&state(1, false)));

        assert!(page.contains(NOW_PLAYING_TRACK_ID));
        assert!(page.contains("Second"));
        assert!(page.contains(crate::play_queue::PLAY_QUEUE_CONTENT_ID));
        let third = moosicbox_media_models::Playable::media_ref(&ApiTrack::default());
        assert!(page.contains(&crate::play_queue::queue_item_id(2, &third)));
        assert!(!page.contains("Loading…"));
    }

    #[test_log::test]
    fn takes_the_player_bars_place() {
        let page = html(&now_playing(&state(0, false)));

        for id in [
            "player-play-button",
            "player-current-progress",
            "visualization",
            crate::REPEAT_BUTTON_ID,
            crate::MUTE_BUTTON_ID,
        ] {
            assert_eq!(
                page.matches(&format!("\"{id}\"")).count(),
                1,
                "{id} is on the page once"
            );
        }
        assert!(!page.contains("player-current-playing"));
    }

    #[test_log::test]
    fn shows_the_spectrum_of_whats_playing() {
        let page = html(&now_playing(&state(0, false)));
        let id = crate::spectrum::SPECTRUM_ID;
        assert_eq!(page.matches(&format!("\"{id}\"")).count(), 1);
    }

    #[test_log::test]
    fn says_when_the_track_is_loading() {
        assert!(html(&now_playing(&state(0, true))).contains("Loading…"));
    }

    #[test_log::test]
    fn loads_the_tracks_lyrics() {
        let page = html(&now_playing(&state(0, false)));
        assert!(page.contains(crate::lyrics::LYRICS_URL));
    }

    #[test_log::test]
    fn a_new_track_updates_the_details() {
        let update = ApiUpdateSession {
            position: Some(2),
            ..ApiUpdateSession::default()
        };
        let html = html(&now_playing_updated(&state(2, false), &update));
        assert!(html.contains("Third"));
        assert!(html.contains(crate::lyrics::LYRICS_URL), "loads its lyrics");

        let update = ApiUpdateSession {
            seek: Some(3.0),
            ..ApiUpdateSession::default()
        };
        assert_eq!(now_playing_updated(&state(2, false), &update), vec![]);
    }

    #[test_log::test]
    fn links_the_artist_where_the_track_is_from() {
        let html = html(&now_playing_track(&state(0, false)));
        let url = artist_source_page_url("0", &ApiTrack::default().api_source);
        assert!(
            html.contains(&url) || html.contains(&url.replace('&', "&amp;")),
            "{url} in {html}"
        );
    }

    #[test_log::test]
    fn shows_a_playing_video_with_its_thumbnail_and_channel() {
        let mut state = state(0, false);
        let video = ApiVideo {
            video_id: moosicbox_music_models::id::Id::String("v".into()),
            title: "A Video".into(),
            channel: Some(moosicbox_video_models::ChannelRef::new(
                moosicbox_music_models::id::Id::String("c".into()),
                "A Channel",
            )),
            thumbnails: vec![moosicbox_video_models::Thumbnail::new(
                "https://i.example/v.jpg",
            )],
            api_source: moosicbox_music_models::ApiSource::library(),
            ..ApiVideo::default()
        };
        state.player.playback.as_mut().unwrap().items[0] = video.into();

        let html = html(&now_playing_track(&state));
        assert!(
            html.contains("A Video") && html.contains("A Channel"),
            "{html}"
        );
        assert!(
            html.contains("http://host/files/videos/v/") && !html.contains("i.example"),
            "{html}"
        );
        assert!(
            html.contains("/channels?channelId=c&amp;source=Library"),
            "{html}"
        );
        assert!(!html.contains("Nothing is playing"));
        // Its quality loads in place of "Video"
        assert!(html.contains("Video"), "{html}");
        assert!(
            html.contains("/video-quality?videoId=v&amp;source=Library"),
            "{html}"
        );
    }

    #[test_log::test]
    fn says_when_nothing_is_playing() {
        let html = html(&now_playing_track(&State::default()));
        assert!(html.contains("Nothing is playing"));
    }
}
