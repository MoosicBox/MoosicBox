//! Event handlers for application state changes and playback updates.
//!
//! This module contains event listeners that respond to changes in the application state,
//! such as playback session updates, audio zone changes, and server connection updates.
//! These handlers update the UI in response to state changes and manage the current
//! playback session selection.

use hyperchad::renderer::{Renderer, View};
use moosicbox_app_native_ui::state::State;
use moosicbox_audio_zone_models::ApiAudioZoneWithSession;
use moosicbox_auth_models::DeviceRights;
use moosicbox_music_models::api::ApiTrack;
use moosicbox_player::{Playback, PlayerError};
use moosicbox_session_models::{
    ApiConnection, ApiPlaybackTarget, ApiSession, ApiUpdateSession, ApiUpdateSessionPlaylist,
    UpdateSession,
};
use moosicbox_ws::models::{InboundPayload, OutboundPayload, UpdateSessionPayload};

use crate::{RENDERER, STATE, STATE_LOCK, convert_state};

/// Handles updates to the current playback sessions.
///
/// This function is called when the list of active playback sessions changes. The current
/// session stays current while it exists; when it's gone, the next one becomes current
/// ([`session_to_show`]), and without any, the player is emptied. The change reaches the
/// page as fragments; the current page is never reloaded.
pub async fn current_sessions_updated(sessions: Vec<ApiSession>) {
    log::trace!("current_sessions_updated: {sessions:?}");

    let session_id = *STATE.current_session_id.read().await;

    if let Some(session) = session_to_show(sessions, session_id) {
        log::debug!(
            "current_sessions_updated: session {session_id:?} was current, now {}",
            session.session_id
        );
        set_current_session(session).await;
    } else {
        log::debug!("current_sessions_updated: no sessions");
        STATE.current_session_id.write().await.take();
        empty_player().await;
        update_playlist_sessions().await;
    }
}

/// The session to have as the current one: the `current` one while it exists, else the one
/// after it, else the first.
fn session_to_show(sessions: Vec<ApiSession>, current: Option<u64>) -> Option<ApiSession> {
    // Sessions are listed in the order they were made, which is that of their ids
    let index = current
        .and_then(|current| sessions.iter().position(|x| x.session_id >= current))
        .unwrap_or(0);
    sessions.into_iter().nth(index)
}

/// Shows that there's no session, so nothing plays.
async fn empty_player() {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let state = convert_state(&STATE).await;
    let view = View::builder()
        .with_fragments(moosicbox_app_native_ui::player_emptied(&state))
        .build();
    if let Err(e) = crate::rights::render(renderer.as_ref(), view).await {
        log::error!("Failed to empty the player: {e:?}");
    }
    if let Err(e) = renderer.emit_event("unplay-track".to_string(), None).await {
        log::error!("Failed to emit event: {e:?}");
    }
    show_signal_path(renderer.as_ref()).await;

    #[cfg(feature = "_canvas")]
    crate::visualization::check_visualization_update().await;
}

/// Handles updates to the connection list.
///
/// This function refreshes the audio zone and sessions display when the list of
/// server connections changes.
pub async fn connections_updated(_connections: Vec<ApiConnection>) {
    log::trace!("connections_updated");

    refresh_audio_zone_with_sessions().await;
}

/// Handles updates to audio zones and their associated sessions.
///
/// This function refreshes the audio zone and sessions display when audio zone
/// configuration or session assignments change.
pub async fn audio_zone_with_sessions_updated(_zones: Vec<ApiAudioZoneWithSession>) {
    log::trace!("audio_zone_with_sessions_updated");

    refresh_audio_zone_with_sessions().await;
}

async fn refresh_audio_zone_with_sessions() {
    log::trace!("refresh_audio_zone_with_sessions");

    // Snapshot and drop RwLock guards before awaiting UI rendering so we never
    // hold state read locks across `.await` (which deadlocks Tokio's fair
    // RwLock when a concurrent writer arrives).
    let zones = STATE.current_audio_zones.read().await.clone();
    let connections = STATE.current_connections.read().await.clone();

    update_audio_zones(&zones, &connections).await;
}

async fn update_audio_zones(zones: &[ApiAudioZoneWithSession], connections: &[ApiConnection]) {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let container = crate::routes::outputs_panel(zones, connections).await;
    let view = View::builder().with_fragments(container).build();
    let response = crate::rights::render(renderer.as_ref(), view).await;
    if let Err(e) = response {
        log::error!("Failed to render: {e:?}");
    }
}

/// Handles playback session updates and refreshes the UI.
///
/// This function is called when a playback session is updated (e.g., play/pause, track change,
/// volume adjustment). It spawns a task to render the updated UI partials and updates the
/// visualization if the canvas feature is enabled.
pub async fn handle_playback_update(update: ApiUpdateSession) {
    handle_playback_update_for_state(STATE.clone(), update).await;
}

// Only the visualization's update is awaited, and only with a canvas
#[cfg_attr(not(feature = "_canvas"), allow(clippy::unused_async))]
async fn handle_playback_update_for_state(
    app_state: moosicbox_app_state::AppState,
    update: ApiUpdateSession,
) {
    moosicbox_logging::debug_or_trace!(
        ("handle_playback_update"),
        ("handle_playback_update: update={update:?}")
    );

    switchy_async::runtime::Handle::current().spawn_with_name(
        "moosicbox_app: handle_playback_update: render partials",
        async move {
            if let Some(session) = app_state.get_current_session().await {
                if session.session_id == update.session_id {
                    let state = convert_state(&app_state).await;

                    handle_session_update(&state, &update, &session).await;
                } else if update.position.is_some() || update.playlist.is_some() {
                    update_playlist_sessions().await;
                }
            } else {
                log::debug!("handle_playback_update: no session");
            }
        },
    );

    #[cfg(feature = "_canvas")]
    if STATE_LOCK.get().is_some() {
        crate::visualization::check_visualization_update().await;
    }
}

async fn is_local_app_playback(state: &moosicbox_app_state::AppState, playback_id: u64) -> bool {
    let players = state.active_players.read().await;
    players.iter().any(|entry| {
        entry
            .player
            .playback
            .read()
            .ok()
            .and_then(|playback| playback.as_ref().map(|p| p.id))
            == Some(playback_id)
    })
}

async fn handle_local_playback_event(
    state: &moosicbox_app_state::AppState,
    update: UpdateSession,
    playback_id: u64,
) {
    let api_update: ApiUpdateSession = update.clone().into();
    state.apply_session_update(&api_update).await;
    handle_playback_update_for_state(state.clone(), api_update).await;

    if is_local_app_playback(state, playback_id).await
        && let Some(handle) = state.ws_handle.read().await.clone()
        && let Err(e) = state.send_ws_message(
            &handle,
            InboundPayload::UpdateSession(UpdateSessionPayload { payload: update }),
            false,
        )
    {
        log::error!("Failed to propagate UpdateSession ws message: {e:?}");
    }
}

/// Playback event listener that handles session update events.
///
/// This function is registered as a callback with the playback system and is invoked
/// when playback events occur (e.g., play, pause, seek, track change). It spawns
/// an async task to apply the update to application state, refresh the UI, and
/// propagate local player updates to the server.
pub fn on_playback_event(update: &UpdateSession, current: &Playback) {
    log::debug!("on_playback_event: received update, spawning task to handle update={update:?}");

    let Some(state) = STATE_LOCK.get().cloned() else {
        return;
    };
    let update = update.to_owned();
    let playback_id = current.id;

    switchy_async::runtime::Handle::current().spawn_with_name(
        "moosicbox_app: handle_playback_event",
        async move {
            handle_local_playback_event(&state, update, playback_id).await;
        },
    );
}

/// Playback error listener: shows what one of this app's own players couldn't do. What a
/// server's player couldn't comes from the server (see [`handle_ws_message`]).
pub fn on_playback_error(playback: &Playback, error: &PlayerError) {
    if matches!(error, PlayerError::Cancelled) {
        return;
    }
    let Some(state) = STATE_LOCK.get().cloned() else {
        return;
    };
    let playback_id = playback.id;
    let message = error.to_string();

    switchy_async::runtime::Handle::current().spawn_with_name(
        "moosicbox_app: show playback error",
        async move {
            if is_local_app_playback(&state, playback_id).await {
                show_playback_error(&message).await;
            }
        },
    );
}

/// Handles a message from the server: shows what a player of the profile in use couldn't do,
/// and why the server refused a message.
pub async fn handle_ws_message(message: OutboundPayload) {
    let error = match message {
        OutboundPayload::PlaybackError(error) => error.payload,
        OutboundPayload::Refused(refused) => {
            crate::actions::show(moosicbox_app_native_ui::toast(&refused.payload.message)).await;
            return;
        }
        _ => return,
    };
    if error.profile == crate::profile().await {
        show_playback_error(&error.message).await;
    }
}

async fn show_playback_error(message: &str) {
    crate::actions::show(moosicbox_app_native_ui::toast(&format!(
        "Playback failed: {message}"
    )))
    .await;
}

pub async fn set_current_session(session: ApiSession) {
    log::debug!("set_current_session: setting current session to session={session:?}");
    STATE
        .current_session_id
        .write()
        .await
        .replace(session.session_id);

    let update = ApiUpdateSession {
        session_id: session.session_id,
        profile: STATE.profile.read().await.clone().unwrap(),
        playback_target: ApiPlaybackTarget::AudioZone { audio_zone_id: 0 },
        play: None,
        stop: None,
        name: Some(session.name.clone()),
        active: Some(session.active),
        playing: Some(session.playing),
        position: session.position,
        seek: session.seek,
        volume: session.volume,
        playlist: Some(ApiUpdateSessionPlaylist {
            session_playlist_id: session.playlist.session_playlist_id,
            items: session.playlist.items.clone(),
        }),
        quality: None,
        media_quality: Some(session.media_quality),
        repeat: Some(session.repeat),
        shuffle: Some(session.shuffle.clone()),
        buffering: None,
    };

    let state = convert_state(&STATE).await;

    handle_session_update(&state, &update, &session).await;

    #[cfg(feature = "_canvas")]
    crate::visualization::check_visualization_update().await;
}

/// Shows how the current session's audio gets to its player.
async fn show_signal_path(renderer: &dyn Renderer) {
    let path = crate::routes::current_signal_path_snapshot().await;
    let dot = moosicbox_app_native_ui::signal_path::signal_path_dot(path.live, path.quality);
    let popover = moosicbox_app_native_ui::signal_path::signal_path_popover_content(&path);
    let modal = moosicbox_app_native_ui::signal_path::signal_path_modal_content(&path);
    let view = View::builder()
        .with_fragments(dot)
        .with_fragments(popover)
        .with_fragments(modal)
        .build();
    if let Err(e) = crate::rights::render(renderer, view).await {
        log::error!("Failed to render signal path update: {e:?}");
    }
}

async fn handle_session_update(state: &State, update: &ApiUpdateSession, session: &ApiSession) {
    let Some(renderer) = RENDERER.get() else {
        return;
    };

    let markup = moosicbox_app_native_ui::session_updated(state, update, session);
    // The now playing page's own parts, when it's shown; elsewhere they're
    // aimed at nothing and dropped
    let now_playing = moosicbox_app_native_ui::now_playing::now_playing_updated(state, update);
    // Synced lyrics follow along as the track plays
    let lyrics = update
        .seek
        .and_then(|_| crate::lyrics::follow(state))
        .unwrap_or_default();
    let view = View::builder()
        .with_fragments(markup)
        .with_fragments(now_playing)
        .with_fragments(lyrics)
        .build();
    let response = crate::rights::render(renderer.as_ref(), view).await;
    if let Err(e) = response {
        log::error!("Failed to render: {e:?}");
    }

    if update.playing.is_some()
        || update.position.is_some()
        || update.playlist.is_some()
        || update.volume.is_some()
        || update.quality.is_some()
    {
        show_signal_path(renderer.as_ref()).await;
    }

    if update.position.is_some() || update.playlist.is_some() || update.repeat.is_some() {
        follow_current_item(session);
    }

    if update.position.is_some() || update.playlist.is_some() {
        log::debug!("session_updated: rendering playlist session");
        update_playlist_sessions().await;

        log::debug!("handle_session_update: position or playlist updated");
        let track: Option<&ApiTrack> = session
            .playlist
            .items
            .get(session.position.unwrap_or(0) as usize)
            .and_then(|item| item.as_track());

        if let Some(track) = track {
            if let Err(e) = renderer
                .emit_event("play-track".to_string(), Some(track.track_id.to_string()))
                .await
            {
                log::error!("Failed to emit event: {e:?}");
            }
        } else if let Err(e) = renderer.emit_event("unplay-track".to_string(), None).await {
            log::error!("Failed to emit event: {e:?}");
        }
    }
}

/// Follows the session's current item, once it's shown: a video playing
/// without its chapters gets them (the player then names the chapter it's
/// in), a queue playing a channel's tab gets its next videos as it nears
/// its end ([`crate::channel_queue`]), and a video ending the queue gets a
/// related video after it when that's turned on ([`crate::autoplay`]).
fn follow_current_item(session: &ApiSession) {
    let session = session.clone();
    switchy_async::runtime::Handle::current().spawn_with_name(
        "moosicbox_app: follow the current item",
        async move {
            let video = session
                .position
                .and_then(|position| session.playlist.items.get(usize::from(position)))
                .and_then(moosicbox_media_models::ApiMediaItem::as_video);
            if let Some(video) = video
                && crate::videos::load_chapters(video).await
            {
                show_progress().await;
            }
            if STATE.rights() >= DeviceRights::Player {
                crate::channel_queue::follow(&session).await;
                crate::autoplay::follow(&session).await;
            }
        },
    );
}

/// Renders the player's progress again, as when the current video's
/// chapters became known.
async fn show_progress() {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let state = convert_state(&STATE).await;
    let view = View::builder()
        .with_fragments(moosicbox_app_native_ui::player_current_progress_from_state(
            &state,
        ))
        .build();
    if let Err(e) = crate::rights::render(renderer.as_ref(), view).await {
        log::error!("Failed to render the progress: {e:?}");
    }
}

async fn update_playlist_sessions() {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let state = convert_state(&STATE).await;
    let Some(connection) = &state.connection else {
        return;
    };

    let sessions = STATE.current_sessions.read().await.clone();
    let current_session_id = *STATE.current_session_id.read().await;
    let container = moosicbox_app_native_ui::playback_sessions::playback_sessions(
        &connection.api_url,
        &sessions,
        current_session_id,
    );
    let view = View::builder().with_fragments(container).build();
    let response = crate::rights::render(renderer.as_ref(), view).await;
    if let Err(e) = response {
        log::error!("Failed to render: {e:?}");
    }
}

async fn refresh_search_results() {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let api_sources = moosicbox_music_models::API_SOURCES
        .read()
        .unwrap()
        .iter()
        .cloned()
        .collect::<Vec<_>>();
    let markup = moosicbox_app_native_ui::search::search_results(&api_sources, None, false);
    let view = View::builder().with_fragments(markup).build();
    if let Err(e) = crate::rights::render(renderer.as_ref(), view).await {
        log::error!("Failed to render search results: {e:?}");
    }
}

/// Tells the user that what they did may not have got to the server.
pub async fn commands_not_sent() {
    crate::actions::show(moosicbox_app_native_ui::toast(
        "Couldn't reach the server, so your last change may be missing there",
    ))
    .await;
}

/// Shows a connection status change in the sidebar, on the home page and
/// in Settings, and the profile prompt when the server doesn't have the
/// connection's profile.
pub async fn connection_status_updated(status: moosicbox_app_models::ConnectionStatus) {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let snapshot = match crate::routes::ConnectionsSnapshot::load().await {
        Ok(snapshot) => snapshot,
        Err(e) => {
            log::error!("Failed to read the connections: {e:?}");
            return;
        }
    };
    // Shown with the status it was told, which comes in order
    let connections = snapshot.connections();
    let connections = connections.with_active(connections.active, &status);
    // The status shows, and the profile prompt shows or goes away, wherever
    // they're on the page
    let view = View::builder()
        .with_fragments(moosicbox_app_native_ui::connection_indicators(&status))
        .with_fragments(moosicbox_app_native_ui::home_status(
            &status,
            connections.active.map(|active| active.name.as_str()),
            false,
        ))
        .with_fragments(moosicbox_app_native_ui::settings::connection_summary_status(&connections))
        .with_fragments(moosicbox_app_native_ui::profile::profile_prompt(&status))
        .build();
    if let Err(e) = crate::rights::render(renderer.as_ref(), view).await {
        log::error!("Failed to render connection status: {e:?}");
    }

    if status == moosicbox_app_models::ConnectionStatus::Ready {
        // When the server comes up after the UI has already mounted, initial
        // `hx-trigger="load"` requests for zones, sessions, and search tabs
        // may have failed or rendered before API sources were registered.
        refresh_search_results().await;
        crate::routes::refresh_zones_and_sessions_from_server().await;
        // Download events sent while the app wasn't listening are missed,
        // so where videos' downloads are is loaded again
        crate::downloads::forget_video_downloads();
        // Whether the profile's YouTube sign-in needs the user
        #[cfg(feature = "youtube")]
        crate::youtube::refresh_health().await;
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_music_models::id::Id;
    use moosicbox_session_models::{ApiSessionPlaylist, PlaybackTarget, RepeatMode, Shuffle};

    use super::*;

    fn test_track(id: u64, title: &str) -> ApiTrack {
        ApiTrack {
            track_id: Id::Number(id),
            number: u32::try_from(id).unwrap(),
            title: title.to_string(),
            duration: 180.0,
            album: "Test Album".to_string(),
            album_id: Id::Number(10),
            album_type: moosicbox_music_models::AlbumType::Lp,
            date_released: None,
            date_added: None,
            artist: "Test Artist".to_string(),
            artist_id: Id::Number(20),
            contains_cover: false,
            blur: false,
            explicit: false,
            format: None,
            bit_depth: None,
            audio_bitrate: None,
            overall_bitrate: None,
            sample_rate: None,
            channels: None,
            track_source: moosicbox_music_models::TrackApiSource::Local,
            api_source: moosicbox_music_models::ApiSource::library(),
            sources: moosicbox_music_models::ApiSources::default(),
        }
    }

    #[switchy_async::test]
    async fn local_playback_track_rollover_updates_current_session_state() {
        let state = moosicbox_app_state::AppState::new();
        *state.current_session_id.write().await = Some(42);
        *state.current_sessions.write().await = vec![ApiSession {
            session_id: 42,
            name: "Session".to_string(),
            active: true,
            playing: true,
            position: Some(0),
            seek: Some(179.0),
            volume: Some(0.8),
            playback_target: Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
            playlist: ApiSessionPlaylist {
                session_playlist_id: 1,
                items: vec![
                    test_track(1, "First Song").into(),
                    test_track(2, "Second Song").into(),
                ],
            },
            repeat: RepeatMode::Off,
            shuffle: Shuffle::Off,
            media_quality: moosicbox_media_models::MediaQualityRequest::default(),
            schedules: vec![],
            schedule_runs: vec![],
        }];

        let rollover = UpdateSession {
            session_id: 42,
            profile: "master".to_string(),
            playback_target: PlaybackTarget::AudioZone { audio_zone_id: 1 },
            play: None,
            stop: None,
            name: None,
            active: None,
            playing: None,
            position: Some(1),
            seek: Some(0.0),
            volume: None,
            playlist: None,
            quality: None,
            media_quality: None,
            repeat: None,
            shuffle: None,
            buffering: None,
        };

        handle_local_playback_event(&state, rollover, 999).await;

        let session = state
            .get_current_session()
            .await
            .expect("current session should remain set");
        assert_eq!(session.position, Some(1));
        assert_eq!(session.seek, Some(0.0));
        assert_eq!(
            session
                .playlist
                .items
                .get(session.position.unwrap() as usize)
                .map(moosicbox_media_models::Playable::title),
            Some("Second Song")
        );
    }

    #[switchy_async::test]
    async fn refresh_audio_zone_with_sessions_does_not_deadlock_with_concurrent_writers() {
        use std::time::Duration;

        crate::init_test_state();

        let zones = vec![moosicbox_audio_zone_models::ApiAudioZoneWithSession {
            id: 1,
            session_id: 1,
            name: "Zone 1".to_string(),
            players: vec![moosicbox_audio_zone_models::ApiPlayer {
                player_id: 10,
                audio_output_id: "cpal:Speakers".to_string(),
                name: "Speakers".to_string(),
                playing: false,
                available: true,
            }],
        }];
        let connections = vec![moosicbox_session_models::ApiConnection {
            connection_id: "conn-1".to_string(),
            name: "This device".to_string(),
            alive: true,
            players: vec![moosicbox_audio_zone_models::ApiPlayer {
                player_id: 10,
                audio_output_id: "cpal:Speakers".to_string(),
                name: "Speakers".to_string(),
                playing: false,
                available: true,
            }],
        }];

        // Exercise refresh_audio_zone_with_sessions and outputs_panel
        // concurrently with writers to current_audio_zones and
        // current_connections. Holding RwLock read guards across `.await`
        // would deadlock Tokio's fair RwLock here.
        let result = switchy_async::time::timeout(Duration::from_secs(2), async {
            let mut handles = Vec::new();
            for _ in 0..4 {
                let zones = zones.clone();
                let connections = connections.clone();
                handles.push(switchy_async::runtime::Handle::current().spawn(async move {
                    for _ in 0..25 {
                        STATE.current_audio_zones.write().await.clone_from(&zones);
                        STATE
                            .current_connections
                            .write()
                            .await
                            .clone_from(&connections);
                    }
                }));
            }
            for _ in 0..25 {
                refresh_audio_zone_with_sessions().await;
                let _ = crate::routes::outputs_panel(&zones, &connections).await;
            }
            for handle in handles {
                handle.await.unwrap();
            }
        })
        .await;

        assert!(
            result.is_ok(),
            "refresh_audio_zone_with_sessions deadlocked with concurrent state writers"
        );
    }
}
