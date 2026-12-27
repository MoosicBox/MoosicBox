//! UI action handling for the native application.
//!
//! This module provides the action dispatcher that handles user interactions from the UI,
//! such as playback controls, album playback, volume adjustments, and visualization updates.
//! Actions are dispatched to the appropriate handlers and communicate with the backend via
//! WebSocket messages.

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use hyperchad::{
    actions::{self, logic::Value},
    renderer::View,
    template::Containers,
};
use moosicbox_app_native_ui::{
    Action, ActionVideos, DialogChoice, TrackList, confirm_dialog, menus,
    play_queue::{queue_item_id, queue_item_position},
};
use moosicbox_app_state::AppStateError;
use moosicbox_library_models::HiddenKind;
use moosicbox_media_models::{ApiMediaItem, MediaRef, Playable};
use moosicbox_music_models::api::{ApiAlbum, ApiArtist, ApiTrack};
use moosicbox_session_models::{
    ApiSession, PlaybackTarget, RepeatMode, UpdateSession, UpdateSessionPlaylist,
};
use moosicbox_video_models::ChannelTab;
use moosicbox_ws::models::{InboundPayload, UpdateSessionPayload};
use switchy::{random::seq::SliceRandom as _, unsync::futures::FutureExt as _};

use crate::{
    RENDERER, STATE,
    queue::{self, QueueEdit},
    request::Request,
};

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

/// Held while an action reads the session and changes it, so what another
/// does meanwhile isn't lost.
static EDITING_SESSION: std::sync::LazyLock<switchy_async::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| switchy_async::sync::Mutex::new(()));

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
pub async fn handle_action(action: Action, value: Option<Value>) -> Result<(), AppStateError> {
    handle_request(action, value, &Request::new().await).await
}

/// Plays the current session's music or pauses it, as the system's media
/// controls and media keys ask. Music that still loads to play stays paused
/// after a pause, even when nothing plays yet.
///
/// # Errors
///
/// * If there's nowhere to play
/// * If fails to queue the `WebSocket` message to the server
pub async fn set_playing(playing: bool) -> Result<(), AppStateError> {
    let mut request = Request::new().await;
    request.playing = Some(playing);
    if !request.has_session() {
        request.note_playing(playing);
        return Ok(());
    }
    handle_request(Action::TogglePlayback, None, &request).await
}

/// [`handle_action`] for the `request` it was asked with. Once that's
/// superseded, an action that still loads what it plays or queues ends without
/// doing anything.
pub(crate) async fn handle_request(
    action: Action,
    value: Option<Value>,
    request: &Request,
) -> Result<(), AppStateError> {
    let result = run_action(action, value, request).await;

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
pub(crate) async fn run_action(
    action: Action,
    value: Option<Value>,
    request: &Request,
) -> Result<(), AppStateError> {
    log::debug!("handle_action: action={action:?} value={value:?}");

    let rights = STATE.rights();
    if action.required_rights() > rights {
        return Err(AppStateError::unknown(rights.refusal()));
    }

    // A playlist track dropped onto another moves there; the event value names
    // it
    let (action, value) = match action {
        Action::DropInPlaylist { playlist_id, to } => {
            let from = value
                .as_ref()
                .and_then(Value::as_str)
                .and_then(moosicbox_app_native_ui::playlists::playlist_track_position)
                .ok_or(AppStateError::ActionInvalidParam)?;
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
            // It may have waited for others to load
            let profile = request.profile().await?;

            let loaded = switchy::unsync::select! {
                loaded = load(&action, request).fuse() => loaded?,
                () = request.superseded.cancelled().fuse() => Loaded::default(),
            };

            // Loading may take long, so the session is read after it, and
            // changed before another action reads it
            let _editing = EDITING_SESSION.lock().await;

            if request.superseded.is_cancelled() {
                log::debug!("handle_action: superseded: {action:?}");
                return Ok(());
            }

            let session = session_of(request).await?;

            let playing = request.playing.unwrap_or(!session.playing);
            if matches!(action, Action::TogglePlayback) {
                request.note_playing(playing);
                if playing == session.playing {
                    return Ok(());
                }
            }

            // Sessions keep playing where they play; the chosen target only
            // takes over when the user confirms it (see TogglePlayback)
            let chosen_target = playable(request.chosen_target.clone()).await;
            let playback_target = effective_playback_target(
                session.playback_target.clone(),
                request.chosen_target.clone(),
            )
            .await;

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
                        playing: Some(playing),
                        ..base
                    })
                    .await
                }
                Action::PlayOnChosenTarget | Action::PlayOnSessionTarget => {
                    close_dialog().await;
                    request.note_playing(true);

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
                    if let Some(position) = previous_position(&session) {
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
                    if let Some(position) = next_position(&session) {
                        send(UpdateSession {
                            position: Some(position),
                            seek: Some(0.0),
                            ..base
                        })
                        .await
                    } else {
                        log::debug!("handle_action: nothing is next");
                        Ok(())
                    }
                }
                Action::SetVolume => {
                    log::debug!("handle_action: SetVolume: {value:?}");
                    let volume = value
                        .ok_or(AppStateError::ActionMissingParam)?
                        .as_f32(None::<&Box<dyn Fn(&actions::logic::CalcValue) -> Option<Value>>>)
                        .ok_or(AppStateError::ActionInvalidParam)?;
                    if session
                        .volume
                        .is_some_and(|x| (x - f64::from(volume)).abs() < 0.01)
                    {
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
                    let volume = STATE
                        .toggle_mute(session.session_id, &base.playback_target, session.volume)
                        .await
                        .ok_or_else(|| {
                            AppStateError::unknown(
                                "the volume before the mute isn't known; set it with the slider, or on the player itself",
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
                    let current = session
                        .position
                        .and_then(|x| session.playlist.items.get(usize::from(x)));
                    let Some(duration) = current.map(Playable::duration) else {
                        log::debug!("handle_action: SeekCurrentTrackPercent: no active track");
                        return Ok(());
                    };
                    let seek = duration * f64::from(seek);

                    if seek < 0.0 || seek > duration {
                        log::debug!(
                            "handle_action: SeekCurrentTrackPercent: target seek is out of track duration bounds"
                        );
                    } else if !session.playing
                        && session.seek.is_some_and(|x| (x - seek).abs() < 0.1)
                    {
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
                Action::PlayAlbum { .. }
                | Action::PlayAlbumStartingAtTrackId { .. }
                | Action::PlayArtist { .. }
                | Action::PlayTracks { .. }
                | Action::PlayVideos { .. } => {
                    play_items(request, base, session, loaded.items, 0, 0.0).await
                }
                Action::PlayTrackList { position, .. }
                | Action::PlayVideoPlaylist { position, .. } => {
                    play_items(request, base, session, loaded.items, *position, 0.0).await
                }
                Action::PlayAlbumNext { .. } => {
                    queue_items(base, session, loaded.items, true).await
                }
                Action::AddAlbumToQueue { .. } => {
                    queue_items(base, session, loaded.items, false).await
                }
                Action::QueueArtist { next, .. }
                | Action::QueueTracks { next, .. }
                | Action::QueueTrackList { next, .. }
                | Action::QueueVideos { next, .. }
                | Action::QueueChannel { next, .. }
                | Action::QueueVideoPlaylist { next, .. } => {
                    queue_items(base, session, loaded.items, *next).await
                }
                Action::PlayVideoFrom { videos, start } => {
                    match play_from(&session, videos, *start) {
                        PlayFrom::Seek { resume, seek } => {
                            log::debug!("handle_action: PlayVideoFrom: seeking to {seek}");
                            if resume {
                                request.note_playing(true);
                            }
                            send(UpdateSession {
                                play: resume.then_some(true),
                                seek: Some(seek),
                                ..base
                            })
                            .await
                        }
                        PlayFrom::Play { seek } => {
                            play_items(request, base, session, loaded.items, 0, seek).await
                        }
                    }
                }
                Action::PlayChannel { .. } => {
                    let count = u32::try_from(loaded.items.len()).unwrap_or(u32::MAX);
                    let last_video = loaded.items.last().map(Playable::media_ref);
                    let session_id = session.session_id;
                    play_items(request, base, session, loaded.items, 0, 0.0).await?;
                    if let (Some(last_video), Some((list, has_more))) = (last_video, loaded.channel)
                    {
                        crate::channel_queue::start(session_id, list, count, last_video, has_more);
                    }
                    Ok(())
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
                Action::PlayQueuePosition { position, item } => {
                    still_queued(&session, *position, item)?;
                    request.note_playing(true);
                    send(UpdateSession {
                        play: Some(true),
                        position: Some(*position),
                        seek: Some(0.0),
                        ..base
                    })
                    .await
                }
                Action::RemoveFromQueue { position, item } => {
                    still_queued(&session, *position, item)?;
                    let current = session.position.unwrap_or(0);
                    let mut items = session.playlist.items;
                    if *position == current {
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
                Action::MoveInQueue { from, to, item } => {
                    still_queued(&session, *from, item)?;
                    move_in_queue(base, session, *from, *to).await
                }
                // The event value names the item that was dropped
                Action::DropInQueue { to } => {
                    let dropped = value
                        .as_ref()
                        .and_then(Value::as_str)
                        .ok_or(AppStateError::ActionInvalidParam)?;
                    let from =
                        queue_item_position(dropped).ok_or(AppStateError::ActionInvalidParam)?;
                    let item = session.playlist.items.get(usize::from(from));
                    if item.is_none_or(|x| queue_item_id(from, &x.media_ref()) != dropped) {
                        return Err(queue_changed());
                    }
                    move_in_queue(base, session, from, *to).await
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
            }
        }
    }
}

/// Fails unless `item` is still at `position` in the queue of `session`: the
/// user meant that one, not what took its place.
fn still_queued(session: &ApiSession, position: u16, item: &MediaRef) -> Result<(), AppStateError> {
    let queued = session.playlist.items.get(usize::from(position));
    if queued.is_some_and(|x| x.media_ref() == *item) {
        Ok(())
    } else {
        Err(queue_changed())
    }
}

fn queue_changed() -> AppStateError {
    AppStateError::unknown("the queue changed meanwhile")
}

/// Moves the item at `from` in the session's queue to `to`.
async fn move_in_queue(
    base: UpdateSession,
    session: ApiSession,
    from: u16,
    to: u16,
) -> Result<(), AppStateError> {
    let mut items = session.playlist.items;
    let (from, to) = (usize::from(from), usize::from(to));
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

/// What an action plays or queues.
#[derive(Default)]
struct Loaded {
    items: Vec<ApiMediaItem>,
    /// The channel's list the items begin, and whether it has more.
    channel: Option<(crate::channel_queue::ChannelList, bool)>,
}

/// Loads what `action` plays or queues, telling the user when that takes a
/// while. Nothing for an action that plays or queues nothing.
async fn load(action: &Action, request: &Request) -> Result<Loaded, AppStateError> {
    if only_seeks(action, request).await {
        return Ok(Loaded::default());
    }

    let mut loading = Box::pin(async {
        if matches!(
            action,
            Action::PlayArtist { .. } | Action::QueueArtist { .. }
        ) {
            // Limits the time of each source by itself
            return load_items(action).await;
        }
        timeout(LOADING_TIME, load_items(action))
            .await
            .unwrap_or_else(|| Err(AppStateError::unknown("the music takes too long to load")))
    });
    if let Some(loaded) = timeout(QUIET_WORK, &mut loading).await {
        return loaded;
    }
    let _notice = WorkingNotice::show().await;
    loading.await
}

/// `work`'s output, unless it takes longer than `time`.
async fn timeout<F: Future>(time: Duration, work: F) -> Option<F::Output> {
    switchy_async::time::timeout(time, work).await.ok()
}

/// How long music may load, before what else is to be queued goes on without
/// it.
const LOADING_TIME: Duration = Duration::from_secs(30);

/// How long an action works before the user is told that it does.
const QUIET_WORK: Duration = Duration::from_millis(400);

/// Tells the user that an action still works, until the last of these is
/// dropped: when its action is done, or gives up.
struct WorkingNotice;

/// How many actions the user is told about.
static WORKING: AtomicUsize = AtomicUsize::new(0);

impl WorkingNotice {
    async fn show() -> Self {
        let notice = Self;
        WORKING.fetch_add(1, Ordering::SeqCst);
        Self::update().await;
        notice
    }

    /// Shows or hides the notice, whichever is due by now.
    async fn update() {
        static SHOWN: std::sync::LazyLock<switchy_async::sync::Mutex<bool>> =
            std::sync::LazyLock::new(|| switchy_async::sync::Mutex::new(false));

        let mut shown = SHOWN.lock().await;
        let due = WORKING.load(Ordering::SeqCst) > 0;
        if due != *shown {
            // Before showing it: an action that is given up stops here, and
            // hiding must then know that the notice may show
            *shown = due;
            show(if due {
                moosicbox_app_native_ui::working("Loading music\u{2026}")
            } else {
                moosicbox_app_native_ui::working_slot()
            })
            .await;
        }
        drop(shown);
    }
}

impl Drop for WorkingNotice {
    fn drop(&mut self) {
        WORKING.fetch_sub(1, Ordering::SeqCst);
        switchy_async::runtime::Handle::current()
            .spawn_with_name("moosicbox_app: hide the working notice", Self::update());
    }
}

#[allow(clippy::too_many_lines)]
async fn load_items(action: &Action) -> Result<Loaded, AppStateError> {
    let items = match action {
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
            let versions = crate::routes::album_music_api(api_source)
                .await
                .map_err(route_error)?
                .album_versions(album_id, None, None)
                .await
                .map_err(|e| AppStateError::unknown(e.to_string()))?
                .into_items();
            let version = versions
                .iter()
                .position(|x| {
                    version_source.as_ref().is_none_or(|y| &x.source == y)
                        && sample_rate.is_none_or(|y| x.sample_rate.is_some_and(|x| x == y))
                        && bit_depth.is_none_or(|y| x.bit_depth.is_some_and(|x| x == y))
                })
                .unwrap_or(0);
            let tracks = versions
                .into_iter()
                .nth(version)
                .map_or_default(|version| version.tracks);
            let start = match action {
                Action::PlayAlbumStartingAtTrackId { start_track_id, .. } => tracks
                    .iter()
                    .position(|x| x.id == *start_track_id)
                    .unwrap_or(tracks.len()),
                _ => 0,
            };
            tracks.into_iter().skip(start).map(Into::into).collect()
        }
        Action::PlayArtist {
            artist_id,
            api_source,
            ..
        }
        | Action::QueueArtist {
            artist_id,
            api_source,
            ..
        } => {
            let loaded = crate::artists::fetch_tracks(
                artist_id,
                api_source,
                crate::artists::TimeLimits::default(),
            )
            .await?;
            if loaded.incomplete {
                show(moosicbox_app_native_ui::toast(
                    "Some of the artist's music couldn't be loaded, so it's left out",
                ))
                .await;
            }
            let mut tracks = loaded.tracks;
            if matches!(action, Action::PlayArtist { shuffle: true, .. }) {
                tracks.shuffle(&mut switchy::random::rng());
            }
            tracks
        }
        Action::PlayTracks {
            track_ids,
            api_source,
        }
        | Action::QueueTracks {
            track_ids,
            api_source,
            ..
        } => crate::routes::album_music_api(api_source)
            .await
            .map_err(route_error)?
            .tracks(Some(track_ids), None, None, None, None)
            .await
            .map_err(|e| AppStateError::unknown(e.to_string()))?
            .into_items()
            .into_iter()
            .map(Into::into)
            .collect(),
        Action::PlayTrackList { list, .. } | Action::QueueTrackList { list, .. } => {
            track_list(*list).await?
        }
        Action::PlayVideos { videos }
        | Action::PlayVideoFrom { videos, .. }
        | Action::QueueVideos { videos, .. } => crate::videos::items(
            crate::videos::action_videos(videos)
                .await
                .map_err(route_error)?,
        ),
        Action::PlayVideoPlaylist {
            playlist_id,
            api_source,
            ..
        }
        | Action::QueueVideoPlaylist {
            playlist_id,
            api_source,
            ..
        } => crate::videos::items(
            crate::videos::fetch_video_playlist_videos(api_source, playlist_id)
                .await
                .map_err(route_error)?,
        ),
        Action::PlayChannel {
            channel_id,
            api_source,
            shuffle,
            tab,
            sort,
        } => {
            return load_channel(crate::channel_queue::ChannelList {
                channel_id: channel_id.clone(),
                api_source: api_source.clone(),
                tab: tab.unwrap_or(ChannelTab::Videos),
                sort: *sort,
                shuffle: *shuffle,
            })
            .await;
        }
        Action::QueueChannel {
            channel_id,
            api_source,
            ..
        } => {
            return load_channel(crate::channel_queue::ChannelList {
                channel_id: channel_id.clone(),
                api_source: api_source.clone(),
                tab: ChannelTab::Videos,
                sort: None,
                shuffle: false,
            })
            .await;
        }
        _ => vec![],
    };

    Ok(Loaded {
        items,
        channel: None,
    })
}

/// Loads the first page of a channel's `list`.
async fn load_channel(list: crate::channel_queue::ChannelList) -> Result<Loaded, AppStateError> {
    let (videos, has_more) = crate::videos::fetch_channel_tab_videos(
        &list.api_source,
        &list.channel_id,
        list.tab,
        list.sort,
        0,
        crate::channel_queue::CHANNEL_QUEUE_PAGE,
    )
    .await
    .map_err(route_error)?;

    Ok(Loaded {
        items: crate::videos::items(crate::channel_queue::arranged(&list, videos)),
        channel: Some((list, has_more)),
    })
}

/// Whether `action` only seeks in the item that's playing, so there's nothing
/// to load for it.
pub(crate) async fn only_seeks(action: &Action, request: &Request) -> bool {
    let Action::PlayVideoFrom { videos, start } = action else {
        return false;
    };
    request
        .session()
        .await
        .is_some_and(|session| matches!(play_from(&session, videos, *start), PlayFrom::Seek { .. }))
}

/// Where the next button goes: to the next item, or to the first after the
/// last when the queue repeats, as the player does by itself.
fn next_position(session: &ApiSession) -> Option<u16> {
    let next = session.position?.checked_add(1)?;
    let items = session.playlist.items.len();
    if usize::from(next) < items {
        Some(next)
    } else {
        (session.repeat == RepeatMode::All && items > 0).then_some(0)
    }
}

/// Where the previous button goes: to the start of an item that played for a
/// while, else to the item before it. Before the first is the last when the
/// queue repeats, else the first starts over.
fn previous_position(session: &ApiSession) -> Option<u16> {
    let position = session.position?;
    if session.seek.unwrap_or(0.0) >= 5.0 {
        return Some(position);
    }
    if position == 0 && session.repeat == RepeatMode::All {
        let last = session.playlist.items.len().saturating_sub(1);
        return Some(u16::try_from(last).unwrap_or(u16::MAX));
    }
    Some(position.saturating_sub(1))
}

/// A failed route's error, as an action's (for `map_err`, which hands it
/// over).
#[allow(clippy::needless_pass_by_value)]
fn route_error(error: crate::routes::RouteError) -> AppStateError {
    AppStateError::unknown(error.to_string())
}

/// The item the session is playing, if any.
fn current_media(session: &ApiSession) -> Option<MediaRef> {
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
fn play_from(session: &ApiSession, videos: &ActionVideos, start: f64) -> PlayFrom {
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
/// `position`, `seek` seconds in, unless the user paused since the `request`:
/// they wait there then. Nothing to play leaves the queue as it is.
async fn play_items(
    request: &Request,
    base: UpdateSession,
    session: ApiSession,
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

    let paused = request.paused_since(session.session_id);
    send(UpdateSession {
        play: (!paused).then_some(true),
        playing: paused.then_some(false),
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
    session: ApiSession,
    items: Vec<ApiMediaItem>,
    next: bool,
) -> Result<(), AppStateError> {
    if items.is_empty() {
        return Err(AppStateError::unknown("there's nothing to add"));
    }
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

/// Where Play goes for a session aimed at `session_target`: there, else
/// `chosen_target`, else this app's own output or another default, skipping
/// any that can't play.
async fn effective_playback_target(
    session_target: Option<PlaybackTarget>,
    chosen_target: Option<PlaybackTarget>,
) -> Option<PlaybackTarget> {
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
    let update = STATE.with_volume_of_target(update).await;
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
    if let Err(e) = crate::rights::render(renderer.as_ref(), view).await {
        log::error!("Failed to show {e:?}");
    }
}

/// The session of `request` as it is now. A request made without one gets the
/// current one by now, or a new one.
///
/// # Errors
///
/// * If the session is gone, or the server it's on isn't the current one
async fn session_of(request: &Request) -> Result<ApiSession, AppStateError> {
    let session = if request.has_session() {
        request
            .session()
            .await
            .ok_or_else(|| AppStateError::unknown("its playback session was deleted"))?
    } else {
        // Not on another server than what was loaded for it
        request.profile().await?;
        current_or_new_session().await?
    };
    // Last, as the sessions change with the server
    request.profile().await?;
    Ok(session)
}

/// The current playback session, creating one when the server has none, so
/// playing works on a fresh server.
async fn current_or_new_session() -> Result<ApiSession, AppStateError> {
    if let Some(session) = STATE.get_current_session().await {
        return Ok(session);
    }
    let first = STATE.current_sessions.read().await.first().cloned();
    if let Some(session) = first {
        crate::events::set_current_session(session.clone()).await;
        return Ok(session);
    }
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
    use moosicbox_music_models::{ApiSource, id::Id};
    use moosicbox_session_models::{ApiSession, ApiSessionPlaylist};
    use moosicbox_video_models::api::ApiVideo;

    use super::{
        ActionVideos, PlayFrom, RepeatMode, moved_position, next_position, play_from,
        previous_position,
    };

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

    #[test]
    fn next_and_previous_follow_the_repeat_mode() {
        use RepeatMode::{All, Off, One};

        for (repeat, position, next, previous) in [
            (Off, 0, Some(1), 0),
            (Off, 2, None, 1),
            (One, 0, Some(1), 0),
            (One, 2, None, 1),
            (All, 0, Some(1), 2),
            (All, 2, Some(0), 1),
        ] {
            let session = ApiSession {
                repeat,
                ..playing(&["a", "b", "c"], position, true)
            };
            assert_eq!(next_position(&session), next, "{repeat:?} at {position}");
            assert_eq!(
                previous_position(&session),
                Some(previous),
                "{repeat:?} at {position}"
            );

            let further = ApiSession {
                seek: Some(5.0),
                ..session
            };
            assert_eq!(previous_position(&further), Some(position), "starts over");
        }

        let empty = ApiSession {
            repeat: All,
            ..playing(&[], 0, false)
        };
        assert_eq!(next_position(&empty), None);
        assert_eq!(previous_position(&empty), Some(0));
        assert_eq!(next_position(&ApiSession::default()), None);
        assert_eq!(previous_position(&ApiSession::default()), None);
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
