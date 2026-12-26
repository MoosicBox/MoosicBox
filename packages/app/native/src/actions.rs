//! UI action handling for the native application.
//!
//! This module provides the action dispatcher that handles user interactions from the UI,
//! such as playback controls, album playback, volume adjustments, and visualization updates.
//! Actions are dispatched to the appropriate handlers and communicate with the backend via
//! WebSocket messages.

use std::collections::BTreeMap;

use hyperchad::{
    actions::{self, logic::Value},
    renderer::View,
    template::Containers,
};
use moosicbox_app_native_ui::{
    Action, ActionVideos, DialogChoice, TrackList, confirm_dialog, menus,
};
use moosicbox_app_state::AppStateError;
use moosicbox_app_state::REMOTE_MEDIA_APIS;
use moosicbox_library_models::HiddenKind;
use moosicbox_media_models::{ApiMediaItem, MediaRef, Playable};
use moosicbox_music_models::api::{ApiAlbum, ApiArtist, ApiTrack};
use moosicbox_session_models::{PlaybackTarget, UpdateSession, UpdateSessionPlaylist};
use moosicbox_video_models::ChannelTab;
use moosicbox_ws::models::{InboundPayload, UpdateSessionPayload};
use switchy::random::seq::SliceRandom as _;

use crate::{
    RENDERER, STATE,
    queue::{self, QueueEdit},
};

/// The volume to restore when a session is unmuted, by session.
static VOLUME_BEFORE_MUTE: std::sync::RwLock<BTreeMap<u64, f64>> =
    std::sync::RwLock::new(BTreeMap::new());

/// The volume that pressing the mute button changes a session at `volume` to. Unmuting it
/// brings back the volume it was muted at, which `before` holds, and is `None` where that
/// isn't known: a guess could be far too loud.
///
/// On a renderer, which has a volume of its own, the full volume `is_default`: that's what a
/// session has before anybody knows.
fn toggle_mute(
    before: &mut BTreeMap<u64, f64>,
    session_id: u64,
    volume: Option<f64>,
    is_default: impl FnOnce(f64) -> bool,
) -> Option<f64> {
    match volume {
        Some(volume) if volume <= 0.0 => before.get(&session_id).copied(),
        volume => {
            if let Some(volume) = volume.filter(|volume| !is_default(*volume)) {
                before.insert(session_id, volume);
            } else {
                before.remove(&session_id);
            }
            Some(0.0)
        }
    }
}

/// Whether `target` is a `UPnP` renderer.
async fn is_renderer(target: &PlaybackTarget) -> bool {
    match target {
        PlaybackTarget::AudioZone { audio_zone_id } => STATE
            .current_audio_zones
            .read()
            .await
            .iter()
            .filter(|zone| zone.id == *audio_zone_id)
            .flat_map(|zone| &zone.players)
            .any(|player| player.audio_output_id.starts_with("upnp:")),
        PlaybackTarget::ConnectionOutput { output_id, .. } => output_id.starts_with("upnp:"),
    }
}

#[derive(Default)]
struct PendingSeek {
    latest: Option<UpdateSession>,
    active: bool,
}

/// Coalesces rapid seek actions (for example while dragging across the
/// visualization bar) so only the latest requested position is sent instead of
/// queueing a backlog of server-side stream restarts.
static PENDING_SEEK: std::sync::LazyLock<std::sync::Mutex<PendingSeek>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(PendingSeek::default()));

fn enqueue_seek(update: UpdateSession) {
    let should_spawn = {
        let mut pending = PENDING_SEEK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.latest = Some(update);
        if pending.active {
            false
        } else {
            pending.active = true;
            true
        }
    };

    if should_spawn {
        switchy_async::runtime::Handle::current().spawn_with_name(
            "moosicbox_app: coalesced seek",
            async move {
                loop {
                    let next = {
                        let mut pending = PENDING_SEEK
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let next = pending.latest.take();
                        if next.is_none() {
                            pending.active = false;
                        }
                        next
                    };

                    let Some(update) = next else {
                        break;
                    };

                    if let Err(e) = send(update).await {
                        log::error!("Failed to send coalesced seek update: {e:?}");
                    }
                }
            },
        );
    }
}

/// Handles UI actions and dispatches them to the appropriate handlers.
///
/// # Examples
///
/// ```ignore
/// use moosicbox_app_native::actions::handle_action;
/// use moosicbox_app_native_ui::Action;
///
/// # async fn run() -> Result<(), moosicbox_app_state::AppStateError> {
/// handle_action(Action::TogglePlayback, None).await?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// * If the action is missing required parameters
/// * If the action parameters are invalid or of wrong type
/// * If fails to queue WebSocket messages to the server
/// * If the music API source is invalid or unavailable
///
/// # Panics
///
/// * If the active profile has no music APIs
#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
pub async fn handle_action(action: Action, value: Option<Value>) -> Result<(), AppStateError> {
    let result = run_action(action, value).await;

    if let Err(e) = &result {
        let reason = match e {
            AppStateError::Unknown(reason) => reason.clone(),
            e => e.to_string(),
        };
        show(moosicbox_app_native_ui::toast(&format!(
            "Couldn't do that: {reason}"
        )))
        .await;
    }

    result
}

/// Runs an action, without reporting failures to the user.
#[allow(clippy::too_many_lines)]
pub(crate) async fn run_action(action: Action, value: Option<Value>) -> Result<(), AppStateError> {
    log::debug!("handle_action: action={action:?} value={value:?}");

    // A queue or playlist track dropped onto another moves there; the event
    // value names it
    let dropped = |position: fn(&str) -> Option<u16>| {
        value
            .as_ref()
            .and_then(Value::as_str)
            .and_then(position)
            .ok_or(AppStateError::ActionInvalidParam)
    };
    let (action, value) = match action {
        Action::DropInQueue { to } => {
            let from = dropped(moosicbox_app_native_ui::play_queue::queue_item_position)?;
            (Action::MoveInQueue { from, to }, None)
        }
        Action::DropInPlaylist { playlist_id, to } => {
            let from = dropped(moosicbox_app_native_ui::playlists::playlist_track_position)?;
            (
                Action::MoveInPlaylist {
                    playlist_id,
                    from,
                    to,
                },
                None,
            )
        }
        action => (action, value),
    };

    match &action {
        Action::MoveInPlaylist {
            playlist_id,
            from,
            to,
        } => {
            if from != to {
                let playlist = crate::playlists::move_track(*playlist_id, *from, *to)
                    .await
                    .map_err(|e| AppStateError::unknown(format!("couldn't move the track: {e}")))?;
                show(playlist).await;
            }
            Ok(())
        }
        // `handle_action` turns it into `MoveInPlaylist`
        Action::DropInPlaylist { .. } => Err(AppStateError::ActionInvalidParam),
        Action::RefreshVisualization => {
            #[cfg(feature = "_canvas")]
            {
                static EPSILON: f32 = 0.001;

                log::debug!("handle_action: RefreshVisualization: {value:?}");

                let width = value
                    .ok_or(AppStateError::ActionMissingParam)?
                    .as_f32(None::<&Box<dyn Fn(&actions::logic::CalcValue) -> Option<Value>>>)
                    .ok_or(AppStateError::ActionInvalidParam)?;

                let height = moosicbox_app_native_ui::VIZ_HEIGHT;
                let height = f32::from(height);

                let (ew, eh) = crate::visualization::get_dimensions();

                if (ew - width).abs() >= EPSILON || (eh - height).abs() >= EPSILON {
                    log::debug!(
                        "handle_action: updating visualization width={width} height={height}"
                    );
                    crate::visualization::set_dimensions(width, height);
                } else {
                    crate::visualization::reset_canvas();
                }

                crate::visualization::check_visualization_update().await;
            }

            Ok(())
        }
        Action::ShowSpectrum { dimension } => {
            #[cfg(feature = "_canvas")]
            {
                let pixels = value
                    .ok_or(AppStateError::ActionMissingParam)?
                    .as_f32(None::<&Box<dyn Fn(&actions::logic::CalcValue) -> Option<Value>>>)
                    .ok_or(AppStateError::ActionInvalidParam)?;

                crate::spectrum::shown(*dimension, pixels);
            }
            #[cfg(not(feature = "_canvas"))]
            let _ = dimension;

            Ok(())
        }
        Action::ShowTrackMenu {
            track_id,
            api_source,
        } => {
            let api = crate::routes::album_music_api(api_source)
                .await
                .map_err(|e| AppStateError::unknown(e.to_string()))?;
            let track: ApiTrack = api
                .track(track_id)
                .await
                .map_err(|e| AppStateError::unknown(e.to_string()))?
                .ok_or_else(|| AppStateError::unknown("that track no longer exists"))?
                .into();
            let liked = crate::playlists::fetch_liked_items()
                .await
                .is_ok_and(|liked| liked.contains(&track));
            let hidden = is_hidden(HiddenKind::Track, &track.track_id, &track.api_source).await;
            show(menus::track_menu(&track, liked, hidden)).await;
            Ok(())
        }
        Action::Download { query } => crate::routes::download_query(query)
            .await
            .map_err(route_error),
        Action::ShowVideoMenu {
            video_id,
            api_source,
        } => {
            let video = crate::videos::fetch_video(api_source, video_id)
                .await
                .map_err(route_error)?;
            let liked = crate::playlists::fetch_liked_items()
                .await
                .is_ok_and(|liked| liked.contains(&video));
            show(menus::video_menu(&video, liked)).await;
            Ok(())
        }
        Action::ShowAlbumMenu {
            album_id,
            api_source,
        } => {
            let api = crate::routes::album_music_api(api_source)
                .await
                .map_err(|e| AppStateError::unknown(e.to_string()))?;
            let album: ApiAlbum = api
                .album(album_id)
                .await
                .map_err(|e| AppStateError::unknown(e.to_string()))?
                .ok_or_else(|| AppStateError::unknown("that album no longer exists"))?
                .into();
            let hidden = is_hidden(HiddenKind::Album, &album.album_id, &album.api_source).await;
            show(menus::album_menu(&album, hidden)).await;
            Ok(())
        }
        Action::ShowArtistMenu {
            artist_id,
            api_source,
        } => {
            let api = crate::routes::album_music_api(api_source)
                .await
                .map_err(|e| AppStateError::unknown(e.to_string()))?;
            let artist: ApiArtist = api
                .artist(artist_id)
                .await
                .map_err(|e| AppStateError::unknown(e.to_string()))?
                .ok_or_else(|| AppStateError::unknown("that artist no longer exists"))?
                .into();
            let hidden = is_hidden(HiddenKind::Artist, &artist.artist_id, &artist.api_source).await;
            show(menus::artist_menu(&artist, hidden)).await;
            Ok(())
        }
        Action::TogglePlayback
        | Action::PreviousTrack
        | Action::NextTrack
        | Action::SetVolume
        | Action::ToggleMute
        | Action::PlayOnChosenTarget
        | Action::QueueTracks { .. }
        | Action::PlayTrackList { .. }
        | Action::QueueTrackList { .. }
        | Action::PlayOnSessionTarget
        | Action::SeekCurrentTrackPercent
        | Action::PlayAlbum { .. }
        | Action::AddAlbumToQueue { .. }
        | Action::PlayAlbumStartingAtTrackId { .. }
        | Action::PlayTracks { .. }
        | Action::PlayVideos { .. }
        | Action::PlayVideoFrom { .. }
        | Action::QueueVideos { .. }
        | Action::PlayChannel { .. }
        | Action::QueueChannel { .. }
        | Action::PlayVideoPlaylist { .. }
        | Action::QueueVideoPlaylist { .. }
        | Action::PlayArtist { .. }
        | Action::QueueArtist { .. }
        | Action::PlayQueuePosition { .. }
        | Action::RemoveFromQueue { .. }
        | Action::MoveInQueue { .. }
        | Action::DropInQueue { .. }
        | Action::ClearQueue
        | Action::PlayAlbumNext { .. }
        | Action::ShuffleQueue
        | Action::ToggleShuffle
        | Action::CycleRepeat => {
            let session = current_or_new_session().await?;
            let Some(profile) = STATE.profile.read().await.clone() else {
                return Err(AppStateError::unknown("there's no server connection"));
            };

            // Sessions keep playing where they play; the chosen target only
            // takes over when the user confirms it (see TogglePlayback)
            let chosen_target = playable(STATE.current_playback_target.read().await.clone()).await;
            let playback_target = effective_playback_target(session.playback_target.clone()).await;

            let Some(playback_target) = playback_target else {
                return Err(AppStateError::unknown(
                    "there's nowhere to play; choose a player under Audio Zones",
                ));
            };

            let base = UpdateSession {
                session_id: session.session_id,
                profile,
                playback_target,
                play: None,
                stop: None,
                name: None,
                active: None,
                playing: None,
                position: None,
                seek: None,
                volume: None,
                playlist: None,
                quality: None,
                media_quality: None,
                repeat: None,
                shuffle: None,
                buffering: None,
            };

            match &action {
                Action::RefreshVisualization
                | Action::ShowSpectrum { .. }
                | Action::ShowTrackMenu { .. }
                | Action::Download { .. }
                | Action::ShowVideoMenu { .. }
                | Action::ShowAlbumMenu { .. }
                | Action::ShowArtistMenu { .. }
                | Action::MoveInPlaylist { .. }
                | Action::DropInPlaylist { .. } => unreachable!(),
                // `handle_action` turns it into `MoveInQueue`
                Action::DropInQueue { .. } => Err(AppStateError::ActionInvalidParam),
                Action::TogglePlayback => {
                    if let Some(chosen) = chosen_target
                        && !session.playing
                        && chosen != base.playback_target
                    {
                        show(confirm_dialog(
                            "Change playback target?",
                            vec![
                                DialogChoice::Action("No", Action::PlayOnSessionTarget),
                                DialogChoice::Action("Yes", Action::PlayOnChosenTarget),
                            ],
                        ))
                        .await;
                        return Ok(());
                    }

                    send(UpdateSession {
                        playing: Some(!session.playing),
                        ..base
                    })
                    .await
                }
                Action::PlayOnChosenTarget | Action::PlayOnSessionTarget => {
                    close_dialog().await;

                    let playback_target = match (&action, chosen_target) {
                        (Action::PlayOnChosenTarget, Some(chosen)) => chosen,
                        _ => base.playback_target.clone(),
                    };

                    send(UpdateSession {
                        playing: Some(true),
                        playback_target,
                        ..base
                    })
                    .await
                }
                Action::PreviousTrack => {
                    if let Some(position) = session.position {
                        let seek = session.seek.unwrap_or(0.0);
                        let position = if seek < 5.0 && position > 0 {
                            position - 1
                        } else {
                            position
                        };

                        send(UpdateSession {
                            position: Some(position),
                            seek: Some(0.0),
                            ..base
                        })
                        .await
                    } else {
                        Ok(())
                    }
                }
                Action::NextTrack => {
                    if let Some(position) = session.position {
                        if usize::from(position) + 1 >= session.playlist.items.len() {
                            log::debug!("handle_action: already at last track");
                            return Ok(());
                        }
                        send(UpdateSession {
                            position: Some(position + 1),
                            seek: Some(0.0),
                            ..base
                        })
                        .await
                    } else {
                        Ok(())
                    }
                }
                Action::SetVolume => {
                    log::debug!("handle_action: SetVolume: {value:?}");
                    let volume = value
                        .ok_or(AppStateError::ActionMissingParam)?
                        .as_f32(None::<&Box<dyn Fn(&actions::logic::CalcValue) -> Option<Value>>>)
                        .ok_or(AppStateError::ActionInvalidParam)?;
                    if STATE.get_current_session().await.is_some_and(|x| {
                        x.volume
                            .is_some_and(|x| (x - f64::from(volume)).abs() < 0.01)
                    }) {
                        log::debug!("handle_action: SetVolume: already at desired volume");
                        Ok(())
                    } else {
                        send(UpdateSession {
                            volume: Some(f64::from(volume)),
                            ..base
                        })
                        .await
                    }
                }
                Action::ToggleMute => {
                    let is_renderer = is_renderer(&base.playback_target).await;
                    let volume = toggle_mute(
                        &mut VOLUME_BEFORE_MUTE.write().unwrap(),
                        session.session_id,
                        session.volume,
                        |volume| is_renderer && volume >= 1.0,
                    )
                    .ok_or_else(|| {
                        AppStateError::unknown(
                            "the volume before the mute isn't known; choose one with the slider",
                        )
                    })?;

                    send(UpdateSession {
                        volume: Some(volume),
                        ..base
                    })
                    .await
                }
                Action::SeekCurrentTrackPercent => {
                    log::debug!("handle_action: SeekCurrentTrackPercent: {value:?}");
                    let seek = value
                        .ok_or(AppStateError::ActionMissingParam)?
                        .as_f32(None::<&Box<dyn Fn(&actions::logic::CalcValue) -> Option<Value>>>)
                        .ok_or(AppStateError::ActionInvalidParam)?;
                    let snapshot = {
                        let session = STATE.get_current_session_ref().await;
                        session.as_ref().and_then(|session| {
                            let position = session.position?;
                            let duration = session
                                .playlist
                                .items
                                .get(position as usize)
                                .map(Playable::duration)?;
                            Some((duration, session.playing, session.seek))
                        })
                    };
                    let Some((duration, playing, current_seek)) = snapshot else {
                        log::debug!("handle_action: SeekCurrentTrackPercent: no active track");
                        return Ok(());
                    };
                    let seek = duration * f64::from(seek);

                    if seek < 0.0 || seek > duration {
                        log::debug!(
                            "handle_action: SeekCurrentTrackPercent: target seek is out of track duration bounds"
                        );
                    } else if !playing && current_seek.is_some_and(|x| (x - seek).abs() < 0.1) {
                        log::debug!(
                            "handle_action: SeekCurrentTrackPercent: already at desired position"
                        );
                    } else {
                        enqueue_seek(UpdateSession {
                            seek: Some(seek),
                            ..base
                        });
                    }
                    Ok(())
                }
                Action::PlayAlbum {
                    album_id,
                    api_source,
                    version_source,
                    sample_rate,
                    bit_depth,
                }
                | Action::PlayAlbumStartingAtTrackId {
                    album_id,
                    api_source,
                    version_source,
                    sample_rate,
                    bit_depth,
                    ..
                }
                | Action::AddAlbumToQueue {
                    album_id,
                    api_source,
                    version_source,
                    sample_rate,
                    bit_depth,
                }
                | Action::PlayAlbumNext {
                    album_id,
                    api_source,
                    version_source,
                    sample_rate,
                    bit_depth,
                } => {
                    let api = REMOTE_MEDIA_APIS
                        .get(&crate::profile().await)
                        .unwrap()
                        .music(api_source)
                        .ok_or_else(|| AppStateError::unknown("Invalid source"))?;
                    let versions = api
                        .album_versions(album_id, None, None)
                        .await
                        .map_err(|e| AppStateError::unknown(e.to_string()))?
                        .clone();
                    let Some(version) = versions
                        .iter()
                        .find(|x| {
                            version_source.as_ref().is_none_or(|y| &x.source == y)
                                && sample_rate.is_none_or(|y| x.sample_rate.is_some_and(|x| x == y))
                                && bit_depth.is_none_or(|y| x.bit_depth.is_some_and(|x| x == y))
                        })
                        .or_else(|| versions.first())
                        .cloned()
                    else {
                        log::debug!("handle_action: no album tracks");
                        return Ok(());
                    };

                    let play = matches!(
                        action,
                        Action::PlayAlbum { .. } | Action::PlayAlbumStartingAtTrackId { .. }
                    );
                    let play_next = matches!(action, Action::PlayAlbumNext { .. });

                    let tracks =
                        if let Action::PlayAlbumStartingAtTrackId { start_track_id, .. } = action {
                            if let Some(index) =
                                version.tracks.iter().position(|x| x.id == start_track_id)
                            {
                                version.tracks.into_iter().skip(index).collect()
                            } else {
                                vec![]
                            }
                        } else {
                            version.tracks
                        };

                    let tracks: Vec<_> = tracks.into_iter().map(Into::into).collect();
                    let rng = &mut switchy::random::rng();
                    let edit = if play {
                        queue::replace(&session.shuffle, tracks, 0, rng)
                    } else {
                        queue::add(
                            &session.shuffle,
                            session.playlist.items,
                            session.position.unwrap_or(0),
                            tracks,
                            play_next,
                            rng,
                        )
                    };

                    let position = if play { Some(0) } else { None };
                    let seek = if play { Some(0.0) } else { None };

                    send(UpdateSession {
                        play: Some(play),
                        position,
                        seek,
                        ..with_queue(base, session.playlist.session_playlist_id, edit)
                    })
                    .await
                }
                Action::CycleRepeat => {
                    send(UpdateSession {
                        repeat: Some(session.repeat.next()),
                        ..base
                    })
                    .await
                }
                Action::ToggleShuffle => {
                    let edit = queue::toggle_shuffle(
                        &session.shuffle,
                        session.playlist.items,
                        session.position.unwrap_or(0),
                        &mut switchy::random::rng(),
                    );

                    send(with_queue(base, session.playlist.session_playlist_id, edit)).await
                }
                Action::ShuffleQueue => {
                    let next = usize::from(session.position.unwrap_or(0)) + 1;
                    let mut items = session.playlist.items;
                    if let Some(upcoming) = items.get_mut(next..) {
                        upcoming.shuffle(&mut switchy::random::rng());
                    }

                    send(UpdateSession {
                        playlist: Some(UpdateSessionPlaylist {
                            session_playlist_id: session.playlist.session_playlist_id,
                            items,
                        }),
                        ..base
                    })
                    .await
                }
                Action::QueueTracks {
                    track_ids,
                    api_source,
                    next,
                } => {
                    let api = REMOTE_MEDIA_APIS
                        .get(&crate::profile().await)
                        .unwrap()
                        .music(api_source)
                        .ok_or_else(|| AppStateError::unknown("Invalid source"))?;
                    let tracks = api
                        .tracks(Some(track_ids), None, None, None, None)
                        .await
                        .map_err(|e| AppStateError::unknown(e.to_string()))?
                        .map(Into::into)
                        .items()
                        .to_vec();

                    let edit = queue::add(
                        &session.shuffle,
                        session.playlist.items,
                        session.position.unwrap_or(0),
                        tracks,
                        *next,
                        &mut switchy::random::rng(),
                    );

                    send(with_queue(base, session.playlist.session_playlist_id, edit)).await
                }
                Action::PlayTrackList { list, position } => {
                    let tracks = track_list(*list).await?;
                    let edit = queue::replace(
                        &session.shuffle,
                        tracks,
                        *position,
                        &mut switchy::random::rng(),
                    );

                    send(UpdateSession {
                        play: Some(true),
                        position: Some(*position),
                        seek: Some(0.0),
                        ..with_queue(base, session.playlist.session_playlist_id, edit)
                    })
                    .await
                }
                Action::QueueTrackList { list, next } => {
                    let tracks = track_list(*list).await?;

                    let edit = queue::add(
                        &session.shuffle,
                        session.playlist.items,
                        session.position.unwrap_or(0),
                        tracks,
                        *next,
                        &mut switchy::random::rng(),
                    );

                    send(with_queue(base, session.playlist.session_playlist_id, edit)).await
                }
                Action::PlayQueuePosition { position } => {
                    send(UpdateSession {
                        play: Some(true),
                        position: Some(*position),
                        seek: Some(0.0),
                        ..base
                    })
                    .await
                }
                Action::RemoveFromQueue { position } => {
                    let current = session.position.unwrap_or(0);
                    let mut items = session.playlist.items;
                    if *position == current || usize::from(*position) >= items.len() {
                        log::debug!("handle_action: can't remove queue position {position}");
                        return Ok(());
                    }
                    items.remove(usize::from(*position));

                    send(UpdateSession {
                        position: Some(if *position < current {
                            current - 1
                        } else {
                            current
                        }),
                        playlist: Some(UpdateSessionPlaylist {
                            session_playlist_id: session.playlist.session_playlist_id,
                            items,
                        }),
                        ..base
                    })
                    .await
                }
                Action::MoveInQueue { from, to } => {
                    let mut items = session.playlist.items;
                    let (from, to) = (usize::from(*from), usize::from(*to));
                    if from >= items.len() || to >= items.len() || from == to {
                        log::debug!("handle_action: can't move queue item {from} to {to}");
                        return Ok(());
                    }
                    let item = items.remove(from);
                    items.insert(to, item);

                    send(UpdateSession {
                        position: session
                            .position
                            .map(|current| moved_position(current, from, to)),
                        playlist: Some(UpdateSessionPlaylist {
                            session_playlist_id: session.playlist.session_playlist_id,
                            items,
                        }),
                        ..base
                    })
                    .await
                }
                Action::ClearQueue => {
                    let current = session
                        .playlist
                        .items
                        .into_iter()
                        .nth(usize::from(session.position.unwrap_or(0)));

                    let edit = queue::replace(
                        &session.shuffle,
                        current.into_iter().collect(),
                        0,
                        &mut switchy::random::rng(),
                    );

                    send(UpdateSession {
                        position: Some(0),
                        ..with_queue(base, session.playlist.session_playlist_id, edit)
                    })
                    .await
                }
                Action::PlayArtist {
                    artist_id,
                    api_source,
                    shuffle,
                } => {
                    let mut tracks = artist_tracks(artist_id, api_source).await?;
                    let rng = &mut switchy::random::rng();
                    if *shuffle {
                        tracks.shuffle(rng);
                    }
                    let edit = queue::replace(&session.shuffle, tracks, 0, rng);

                    send(UpdateSession {
                        play: Some(true),
                        position: Some(0),
                        seek: Some(0.0),
                        ..with_queue(base, session.playlist.session_playlist_id, edit)
                    })
                    .await
                }
                Action::QueueArtist {
                    artist_id,
                    api_source,
                    next,
                } => {
                    let tracks = artist_tracks(artist_id, api_source).await?;
                    let edit = queue::add(
                        &session.shuffle,
                        session.playlist.items,
                        session.position.unwrap_or(0),
                        tracks,
                        *next,
                        &mut switchy::random::rng(),
                    );

                    send(with_queue(base, session.playlist.session_playlist_id, edit)).await
                }
                Action::PlayVideos { videos } => {
                    let videos = crate::videos::action_videos(videos)
                        .await
                        .map_err(route_error)?;
                    play_items(base, session, crate::videos::items(videos), 0, 0.0).await
                }
                Action::PlayVideoFrom { videos, start } => {
                    match play_from(&session, videos, *start) {
                        PlayFrom::Seek { resume, seek } => {
                            log::debug!("handle_action: PlayVideoFrom: seeking to {seek}");
                            send(UpdateSession {
                                play: resume.then_some(true),
                                seek: Some(seek),
                                ..base
                            })
                            .await
                        }
                        PlayFrom::Play { seek } => {
                            let videos = crate::videos::action_videos(videos)
                                .await
                                .map_err(route_error)?;
                            play_items(base, session, crate::videos::items(videos), 0, seek).await
                        }
                    }
                }
                Action::QueueVideos { videos, next } => {
                    let videos = crate::videos::action_videos(videos)
                        .await
                        .map_err(route_error)?;
                    queue_items(base, session, crate::videos::items(videos), *next).await
                }
                Action::PlayChannel {
                    channel_id,
                    api_source,
                    shuffle,
                    tab,
                    sort,
                } => {
                    let list = crate::channel_queue::ChannelList {
                        channel_id: channel_id.clone(),
                        api_source: api_source.clone(),
                        tab: tab.unwrap_or(ChannelTab::Videos),
                        sort: *sort,
                        shuffle: *shuffle,
                    };
                    let (videos, has_more) = crate::videos::fetch_channel_tab_videos(
                        api_source,
                        channel_id,
                        list.tab,
                        list.sort,
                        0,
                        crate::channel_queue::CHANNEL_QUEUE_PAGE,
                    )
                    .await
                    .map_err(route_error)?;
                    let videos = crate::channel_queue::arranged(&list, videos);
                    let loaded = u32::try_from(videos.len()).unwrap_or(u32::MAX);
                    let last_video = videos.last().map(Playable::media_ref);
                    let session_id = session.session_id;
                    play_items(base, session, crate::videos::items(videos), 0, 0.0).await?;
                    if let Some(last_video) = last_video {
                        crate::channel_queue::start(session_id, list, loaded, last_video, has_more);
                    }
                    Ok(())
                }
                Action::QueueChannel {
                    channel_id,
                    api_source,
                    next,
                } => {
                    let (videos, _) = crate::videos::fetch_channel_tab_videos(
                        api_source,
                        channel_id,
                        ChannelTab::Videos,
                        None,
                        0,
                        crate::channel_queue::CHANNEL_QUEUE_PAGE,
                    )
                    .await
                    .map_err(route_error)?;
                    queue_items(base, session, crate::videos::items(videos), *next).await
                }
                Action::PlayVideoPlaylist {
                    playlist_id,
                    api_source,
                    position,
                } => {
                    let items = crate::videos::items(
                        crate::videos::fetch_video_playlist_videos(api_source, playlist_id)
                            .await
                            .map_err(route_error)?,
                    );
                    play_items(base, session, items, *position, 0.0).await
                }
                Action::QueueVideoPlaylist {
                    playlist_id,
                    api_source,
                    next,
                } => {
                    let items = crate::videos::items(
                        crate::videos::fetch_video_playlist_videos(api_source, playlist_id)
                            .await
                            .map_err(route_error)?,
                    );
                    queue_items(base, session, items, *next).await
                }
                Action::PlayTracks {
                    track_ids,
                    api_source,
                } => {
                    let api = REMOTE_MEDIA_APIS
                        .get(&crate::profile().await)
                        .unwrap()
                        .music(api_source)
                        .ok_or_else(|| AppStateError::unknown("Invalid source"))?;
                    let tracks = api
                        .tracks(Some(track_ids), None, None, None, None)
                        .await
                        .map_err(|e| AppStateError::unknown(e.to_string()))?
                        .map(Into::into)
                        .items()
                        .to_vec();

                    let edit =
                        queue::replace(&session.shuffle, tracks, 0, &mut switchy::random::rng());

                    send(UpdateSession {
                        play: Some(true),
                        position: Some(0),
                        seek: Some(0.0),
                        ..with_queue(base, session.playlist.session_playlist_id, edit)
                    })
                    .await
                }
            }
        }
    }
}

/// A failed route's error, as an action's (for `map_err`, which hands it
/// over).
#[allow(clippy::needless_pass_by_value)]
fn route_error(error: crate::routes::RouteError) -> AppStateError {
    AppStateError::unknown(error.to_string())
}

/// The item the session is playing, if any.
fn current_media(session: &moosicbox_session_models::ApiSession) -> Option<MediaRef> {
    session
        .playlist
        .items
        .get(usize::from(session.position?))
        .map(ApiMediaItem::media_ref)
}

/// How playing a video from a moment goes ([`Action::PlayVideoFrom`]).
#[derive(Debug, Clone, Copy, PartialEq)]
enum PlayFrom {
    /// It's the video playing: it moves to `seek` seconds in, and plays
    /// again when it was paused (`resume`).
    Seek {
        /// Whether it was paused.
        resume: bool,
        /// Where it moves to.
        seek: f64,
    },
    /// The videos replace the queue, the first playing from `seek` seconds
    /// in.
    Play {
        /// Where the first starts.
        seek: f64,
    },
}

/// How `session` plays the first of `videos` from `start` seconds in (a
/// moment before its start is its start).
fn play_from(
    session: &moosicbox_session_models::ApiSession,
    videos: &ActionVideos,
    start: f64,
) -> PlayFrom {
    let seek = start.max(0.0);
    let current = current_media(session);
    if current.is_some() && videos.first() == current {
        PlayFrom::Seek {
            resume: !session.playing,
            seek,
        }
    } else {
        PlayFrom::Play { seek }
    }
}

/// Replaces the session's queue with `items` and plays them from the item at
/// `position`, `seek` seconds in. Nothing to play leaves the queue as it is.
async fn play_items(
    base: UpdateSession,
    session: moosicbox_session_models::ApiSession,
    items: Vec<ApiMediaItem>,
    position: u16,
    seek: f64,
) -> Result<(), AppStateError> {
    if items.is_empty() {
        return Err(AppStateError::unknown("there's nothing to play"));
    }
    let position = position.min(u16::try_from(items.len() - 1).unwrap_or(u16::MAX));
    let edit = queue::replace(
        &session.shuffle,
        items,
        position,
        &mut switchy::random::rng(),
    );

    send(UpdateSession {
        play: Some(true),
        position: Some(position),
        seek: Some(seek),
        ..with_queue(base, session.playlist.session_playlist_id, edit)
    })
    .await
}

/// Adds `items` to the session's queue, right after the current item when
/// `next`.
async fn queue_items(
    base: UpdateSession,
    session: moosicbox_session_models::ApiSession,
    items: Vec<ApiMediaItem>,
    next: bool,
) -> Result<(), AppStateError> {
    let edit = queue::add(
        &session.shuffle,
        session.playlist.items,
        session.position.unwrap_or(0),
        items,
        next,
        &mut switchy::random::rng(),
    );

    send(with_queue(base, session.playlist.session_playlist_id, edit)).await
}

/// Whether the item of `kind` with `id` from `source` is hidden. Items that
/// can't be hidden, and items whose state can't be fetched, aren't.
async fn is_hidden(
    kind: HiddenKind,
    id: &moosicbox_music_models::id::Id,
    source: &moosicbox_music_models::ApiSource,
) -> bool {
    if !moosicbox_app_native_ui::hidden::can_hide(source) {
        return false;
    }

    match crate::hidden::fetch_hidden_items().await {
        Ok(hidden) => hidden.contains(kind, id),
        Err(e) => {
            log::warn!("Couldn't load the hidden items: {e:?}");
            false
        }
    }
}

/// Collects the tracks of an artist's albums and singles, album by album.
async fn artist_tracks(
    artist_id: &moosicbox_music_models::id::Id,
    api_source: &moosicbox_music_models::ApiSource,
) -> Result<Vec<ApiMediaItem>, AppStateError> {
    use moosicbox_music_models::AlbumType;

    let api = REMOTE_MEDIA_APIS
        .get(&crate::profile().await)
        .and_then(|apis| apis.music(api_source))
        .ok_or_else(|| AppStateError::unknown("Invalid source"))?;
    let error = |e: moosicbox_music_api::Error| AppStateError::unknown(e.to_string());

    let mut tracks = vec![];
    for album_type in [AlbumType::Lp, AlbumType::EpsAndSingles] {
        let albums = api
            .artist_albums(artist_id, Some(album_type), None, None, None, None)
            .await
            .map_err(error)?;
        for album in albums.items() {
            let versions = api
                .album_versions(&album.id, None, None)
                .await
                .map_err(error)?;
            if let Some(version) = versions.items().first() {
                tracks.extend(version.tracks.iter().cloned().map(Into::into));
            }
        }
    }

    Ok(tracks)
}

/// Where the track at `current` ends up when the track at `from` moves to
/// `to`.
fn moved_position(current: u16, from: usize, to: usize) -> u16 {
    let current_index = usize::from(current);
    let index = if current_index == from {
        to
    } else if from < current_index && to >= current_index {
        current_index - 1
    } else if from > current_index && to <= current_index {
        current_index + 1
    } else {
        current_index
    };
    u16::try_from(index).unwrap_or(current)
}

/// Fetches a saved track list's items from the server.
async fn track_list(list: TrackList) -> Result<Vec<ApiMediaItem>, AppStateError> {
    crate::playlists::fetch_track_list(list)
        .await
        .map_err(|e| AppStateError::unknown(format!("couldn't load the tracks: {e}")))
}

/// `target`, if it has a player to play on. A target with no players left,
/// like an emptied zone, plays nowhere.
async fn playable(target: Option<PlaybackTarget>) -> Option<PlaybackTarget> {
    match target {
        Some(target) if can_play(&target).await => Some(target),
        _ => None,
    }
}

/// Where Play goes for a session aimed at `session_target`: there, else the
/// chosen target, else this app's own output or another default, skipping
/// any that can't play.
pub async fn effective_playback_target(
    session_target: Option<PlaybackTarget>,
) -> Option<PlaybackTarget> {
    let chosen_target = STATE.current_playback_target.read().await.clone();
    let own_connection_id = STATE.connection_id.read().await.clone();
    let zones = STATE.current_audio_zones.read().await.clone();
    let connections = STATE.current_connections.read().await.clone();
    resolve_playback_target(
        session_target,
        chosen_target,
        own_connection_id.as_deref(),
        &zones,
        &connections,
    )
}

/// Pure resolution of where Play should go given a consistent snapshot of
/// targets, zones, and connections.
#[must_use]
pub fn resolve_playback_target(
    session_target: Option<PlaybackTarget>,
    chosen_target: Option<PlaybackTarget>,
    own_connection_id: Option<&str>,
    zones: &[moosicbox_audio_zone_models::ApiAudioZoneWithSession],
    connections: &[moosicbox_session_models::ApiConnection],
) -> Option<PlaybackTarget> {
    if let Some(target) = session_target
        && target_can_play(&target, own_connection_id, zones, connections)
    {
        return Some(target);
    }
    if let Some(target) = chosen_target
        && target_can_play(&target, own_connection_id, zones, connections)
    {
        return Some(target);
    }
    default_playback_target_from_snapshot(own_connection_id, zones, connections)
}

/// Whether `connection` should be treated as online: either the server reports
/// it alive or it is this app's own connection (matching `OutputsView::online`).
fn connection_is_online(
    connection: &moosicbox_session_models::ApiConnection,
    own_connection_id: Option<&str>,
) -> bool {
    connection.alive || own_connection_id == Some(connection.connection_id.as_str())
}

/// Whether `player` can actually play audio right now: marked available by the
/// server and, if owned by a tracked client connection, that connection is
/// online (alive or this app's own connection).
fn player_is_playable(
    player: &moosicbox_audio_zone_models::ApiPlayer,
    own_connection_id: Option<&str>,
    connections: &[moosicbox_session_models::ApiConnection],
) -> bool {
    if !player.available {
        return false;
    }
    let owner = connections.iter().find(|connection| {
        connection
            .players
            .iter()
            .any(|candidate| candidate.player_id == player.player_id)
    });
    owner.is_none_or(|connection| connection_is_online(connection, own_connection_id))
}

/// Pure check for whether `target` has at least one currently available,
/// connected player.
#[must_use]
pub fn target_can_play(
    target: &PlaybackTarget,
    own_connection_id: Option<&str>,
    zones: &[moosicbox_audio_zone_models::ApiAudioZoneWithSession],
    connections: &[moosicbox_session_models::ApiConnection],
) -> bool {
    match target {
        PlaybackTarget::AudioZone { audio_zone_id } => zones.iter().any(|zone| {
            zone.id == *audio_zone_id
                && zone
                    .players
                    .iter()
                    .any(|player| player_is_playable(player, own_connection_id, connections))
        }),
        PlaybackTarget::ConnectionOutput {
            connection_id,
            output_id,
        } => connections.iter().any(|connection| {
            &connection.connection_id == connection_id
                && connection_is_online(connection, own_connection_id)
                && connection
                    .players
                    .iter()
                    .any(|player| &player.audio_output_id == output_id && player.available)
        }),
    }
}

/// Whether `target` has a player to play on: a zone with an available,
/// connected player, or an available output of a connected player.
pub async fn can_play(target: &PlaybackTarget) -> bool {
    let own_connection_id = STATE.connection_id.read().await.clone();
    let zones = STATE.current_audio_zones.read().await.clone();
    let connections = STATE.current_connections.read().await.clone();
    target_can_play(target, own_connection_id.as_deref(), &zones, &connections)
}

/// Picks where playback goes when nothing has been chosen: this app's own
/// output, else the first audio zone with playable players, else the first
/// available output of any connected player.
fn default_playback_target_from_snapshot(
    own_connection_id: Option<&str>,
    zones: &[moosicbox_audio_zone_models::ApiAudioZoneWithSession],
    connections: &[moosicbox_session_models::ApiConnection],
) -> Option<PlaybackTarget> {
    let output = |connection: &moosicbox_session_models::ApiConnection| {
        connection
            .players
            .iter()
            .find(|player| player.available)
            .map(|player| PlaybackTarget::ConnectionOutput {
                connection_id: connection.connection_id.clone(),
                output_id: player.audio_output_id.clone(),
            })
    };

    if let Some(target) = connections
        .iter()
        .filter(|connection| own_connection_id == Some(connection.connection_id.as_str()))
        .find_map(output)
    {
        return Some(target);
    }

    // A zone without available connected players would play nowhere
    if let Some(zone) = zones.iter().find(|zone| {
        zone.players
            .iter()
            .any(|player| player_is_playable(player, own_connection_id, connections))
    }) {
        return Some(PlaybackTarget::AudioZone {
            audio_zone_id: zone.id,
        });
    }

    connections
        .iter()
        .filter(|connection| connection_is_online(connection, own_connection_id))
        .find_map(output)
}

/// `update` with a queue edit: the new queue, and the shuffle mode when it
/// changed.
fn with_queue(update: UpdateSession, session_playlist_id: u64, edit: QueueEdit) -> UpdateSession {
    UpdateSession {
        playlist: Some(UpdateSessionPlaylist {
            session_playlist_id,
            items: edit.items,
        }),
        shuffle: edit.shuffle,
        ..update
    }
}

/// Sends a session update to the server, applying it locally as well.
async fn send(update: UpdateSession) -> Result<(), AppStateError> {
    STATE
        .queue_ws_message(
            InboundPayload::UpdateSession(UpdateSessionPayload { payload: update }),
            true,
        )
        .await
}

/// Shows markup rendered into one of the page's slots, such as a dialog or
/// a toast.
pub(crate) async fn show(markup: Containers) {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let view = View::builder().with_fragments(markup).build();
    if let Err(e) = renderer.render(view).await {
        log::error!("Failed to show {e:?}");
    }
}

/// The current playback session, creating one when the server has none, so
/// playing works on a fresh server.
async fn current_or_new_session() -> Result<moosicbox_session_models::ApiSession, AppStateError> {
    if let Some(session) = STATE.get_current_session().await {
        return Ok(session);
    }
    if STATE.current_sessions.read().await.is_empty() {
        let audio_zone_id = match *STATE.current_playback_target.read().await {
            Some(PlaybackTarget::AudioZone { audio_zone_id }) => Some(audio_zone_id),
            _ => None,
        };
        STATE
            .queue_ws_message(
                InboundPayload::CreateSession(moosicbox_ws::models::CreateSessionPayload {
                    payload: moosicbox_session_models::CreateSession {
                        name: "New Session".to_string(),
                        audio_zone_id,
                        playlist: moosicbox_session_models::CreateSessionPlaylist::default(),
                        media_quality: moosicbox_media_models::MediaQualityRequest::default(),
                    },
                }),
                false,
            )
            .await?;
    }
    // The server answers with its sessions, and the first becomes current
    for _ in 0..50 {
        if let Some(session) = STATE.get_current_session().await {
            return Ok(session);
        }
        switchy_async::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err(AppStateError::unknown(
        "there's no playback session; create one under Playback Sessions",
    ))
}

/// Closes the dialog in the page's dialog slot.
async fn close_dialog() {
    show(moosicbox_app_native_ui::dialog_slot()).await;
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use moosicbox_music_models::{ApiSource, id::Id};
    use moosicbox_session_models::{ApiSession, ApiSessionPlaylist};
    use moosicbox_video_models::api::ApiVideo;

    use super::{ActionVideos, PlayFrom, moved_position, play_from, toggle_mute};

    #[test]
    fn unmuting_brings_back_the_volume_of_the_session_or_none() {
        let mut before = BTreeMap::new();
        let mut toggle = |id, volume, is_renderer: bool| {
            toggle_mute(&mut before, id, volume, |volume| {
                is_renderer && volume >= 1.0
            })
        };
        assert_eq!(toggle(1, Some(0.3), true), Some(0.0));
        assert_eq!(toggle(1, Some(0.0), true), Some(0.3));
        // Another session was muted elsewhere, or is on a renderer that is silent
        assert_eq!(toggle(2, Some(0.0), true), None);
        // The volume a session has before its renderer told one isn't brought back
        assert_eq!(toggle(1, Some(1.0), true), Some(0.0));
        assert_eq!(toggle(1, Some(0.0), true), None);
        // Elsewhere it's the session's own
        assert_eq!(toggle(1, Some(1.0), false), Some(0.0));
        assert_eq!(toggle(1, Some(0.0), false), Some(1.0));
        assert_eq!(toggle(3, None, false), Some(0.0));
        assert_eq!(toggle(3, Some(0.0), false), None);
    }

    fn playing(ids: &[&str], position: u16, playing: bool) -> ApiSession {
        ApiSession {
            playing,
            position: Some(position),
            playlist: ApiSessionPlaylist {
                session_playlist_id: 1,
                items: ids
                    .iter()
                    .map(|id| {
                        ApiVideo {
                            video_id: Id::String((*id).into()),
                            api_source: ApiSource::library(),
                            ..ApiVideo::default()
                        }
                        .into()
                    })
                    .collect(),
            },
            ..ApiSession::default()
        }
    }

    fn video(id: &str) -> ActionVideos {
        ActionVideos::ids(vec![Id::String(id.into())], ApiSource::library())
    }

    #[test]
    fn a_moment_of_the_video_playing_seeks_it() {
        assert_eq!(
            play_from(&playing(&["a", "b"], 1, true), &video("b"), 83.0),
            PlayFrom::Seek {
                resume: false,
                seek: 83.0
            }
        );
        assert_eq!(
            play_from(&playing(&["a", "b"], 1, false), &video("b"), 83.0),
            PlayFrom::Seek {
                resume: true,
                seek: 83.0
            },
            "paused, it plays again"
        );
        assert_eq!(
            play_from(&playing(&["b"], 0, true), &video("b"), -4.0),
            PlayFrom::Seek {
                resume: false,
                seek: 0.0
            },
            "before the start is the start"
        );
    }

    #[test]
    fn a_moment_of_another_video_plays_it_from_there() {
        // Queued but not current, another video, or nothing playing
        for session in [
            playing(&["a", "b"], 0, true),
            playing(&["a"], 0, true),
            ApiSession::default(),
        ] {
            assert_eq!(
                play_from(&session, &video("b"), 120.0),
                PlayFrom::Play { seek: 120.0 },
                "{session:?}"
            );
        }
        assert_eq!(
            play_from(
                &playing(&["b"], 0, true),
                &ActionVideos::ids(vec![], ApiSource::library()),
                5.0
            ),
            PlayFrom::Play { seek: 5.0 },
            "no video at all"
        );
    }

    #[test]
    fn test_moving_upcoming_tracks_keeps_the_current_track() {
        assert_eq!(moved_position(1, 3, 2), 1);
        assert_eq!(moved_position(1, 2, 3), 1);
    }

    #[test]
    fn test_current_track_follows_tracks_moved_across_it() {
        assert_eq!(moved_position(2, 0, 3), 1);
        assert_eq!(moved_position(2, 4, 1), 3);
        assert_eq!(moved_position(2, 2, 4), 4);
    }

    #[test]
    fn test_target_can_play_rejects_disconnected_or_unavailable_audio_zones() {
        use moosicbox_audio_zone_models::{ApiAudioZoneWithSession, ApiPlayer};
        use moosicbox_session_models::{ApiConnection, PlaybackTarget};

        let dead_player = ApiPlayer {
            player_id: 1,
            audio_output_id: "out-1".into(),
            name: "Dead".into(),
            playing: false,
            available: true,
        };
        let unavailable_player = ApiPlayer {
            player_id: 2,
            audio_output_id: "out-2".into(),
            name: "Unavailable".into(),
            playing: false,
            available: false,
        };
        let live_player = ApiPlayer {
            player_id: 3,
            audio_output_id: "out-3".into(),
            name: "Live".into(),
            playing: false,
            available: true,
        };
        let zones = vec![
            ApiAudioZoneWithSession {
                id: 10,
                session_id: 1,
                name: "Dead Zone".into(),
                players: vec![dead_player.clone()],
            },
            ApiAudioZoneWithSession {
                id: 11,
                session_id: 1,
                name: "Unavailable Zone".into(),
                players: vec![unavailable_player.clone()],
            },
            ApiAudioZoneWithSession {
                id: 12,
                session_id: 1,
                name: "Live Zone".into(),
                players: vec![live_player.clone()],
            },
        ];
        let connections = vec![
            ApiConnection {
                connection_id: "dead-conn".into(),
                name: "Old Client".into(),
                alive: false,
                players: vec![dead_player],
            },
            ApiConnection {
                connection_id: "live-conn".into(),
                name: "Current Client".into(),
                alive: true,
                players: vec![unavailable_player, live_player],
            },
        ];

        assert!(!super::target_can_play(
            &PlaybackTarget::AudioZone { audio_zone_id: 10 },
            None,
            &zones,
            &connections
        ));
        assert!(!super::target_can_play(
            &PlaybackTarget::AudioZone { audio_zone_id: 11 },
            None,
            &zones,
            &connections
        ));
        assert!(super::target_can_play(
            &PlaybackTarget::AudioZone { audio_zone_id: 12 },
            None,
            &zones,
            &connections
        ));
    }

    #[test]
    fn test_resolve_playback_target_treats_own_connection_as_online() {
        use moosicbox_audio_zone_models::ApiPlayer;
        use moosicbox_session_models::{ApiConnection, PlaybackTarget};

        let own_player = ApiPlayer {
            player_id: 1,
            audio_output_id: "cpal:Speakers".into(),
            name: "MacBook Pro Speakers".into(),
            playing: false,
            available: true,
        };
        let server_player = ApiPlayer {
            player_id: 2,
            audio_output_id: "cpal:Server".into(),
            name: "Server Speakers".into(),
            playing: false,
            available: true,
        };
        let connections = vec![
            ApiConnection {
                connection_id: "own-conn".into(),
                name: "This device (Bundled)".into(),
                alive: false,
                players: vec![own_player],
            },
            ApiConnection {
                connection_id: "server-conn".into(),
                name: "MoosicBox Server".into(),
                alive: true,
                players: vec![server_player],
            },
        ];

        let own_target = PlaybackTarget::ConnectionOutput {
            connection_id: "own-conn".into(),
            output_id: "cpal:Speakers".into(),
        };
        assert!(!super::target_can_play(
            &own_target,
            Some("other-conn"),
            &[],
            &connections
        ));
        assert!(super::target_can_play(
            &own_target,
            Some("own-conn"),
            &[],
            &connections
        ));
        assert_eq!(
            super::resolve_playback_target(
                Some(own_target.clone()),
                Some(own_target.clone()),
                Some("own-conn"),
                &[],
                &connections,
            ),
            Some(own_target)
        );
    }
}
