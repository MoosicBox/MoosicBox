//! `UPnP`/DLNA player initialization and management.
//!
//! This module handles discovery and initialization of `UPnP` media renderers on the local network,
//! registers them with the server, and manages playback updates from WebSocket clients.

use std::sync::LazyLock;
use std::{collections::BTreeMap, sync::Arc};

use moosicbox_player::PlayerError;
use moosicbox_session::{models::UpdateSession, update_session_audio_output_ids};
use moosicbox_upnp::player::UpnpPlayer;
use switchy_database::profiles::PROFILES;
use switchy_upnp::UpnpDeviceScannerError;
use thiserror::Error;

use crate::{CONFIG_DB, WS_SERVER_HANDLE, events::playback_event::report_error};

/// A `UPnP` player, with the output it's listed as and its handler.
type KnownPlayer = (
    moosicbox_audio_output::AudioOutputInfo,
    UpnpPlayer,
    moosicbox_player::PlaybackHandler,
);

/// Global collection of discovered `UPnP` players and their playback handlers.
///
/// Each entry stores:
/// * The audio output descriptor
/// * The concrete `UPnP` player instance
/// * The associated playback handler
pub static UPNP_PLAYERS: LazyLock<switchy_async::sync::RwLock<Vec<KnownPlayer>>> =
    LazyLock::new(|| switchy_async::sync::RwLock::new(vec![]));

static SESSION_UPNP_PLAYERS: LazyLock<switchy_async::sync::RwLock<BTreeMap<u64, KnownPlayer>>> =
    LazyLock::new(|| switchy_async::sync::RwLock::new(BTreeMap::new()));

/// Errors that can occur during `UPnP` player initialization.
#[derive(Debug, Error)]
pub enum InitError {
    /// `UPnP` device discovery error.
    #[error(transparent)]
    UpnpDeviceScanner(#[from] UpnpDeviceScannerError),
}

/// Initializes UPnP/DLNA players by scanning the network for compatible devices.
///
/// This function discovers `UPnP` media renderers on the local network and registers a player
/// for each device. Players are stored in the [`UPNP_PLAYERS`] static collection and are
/// available for playback control.
///
/// # Errors
///
/// * [`InitError::UpnpDeviceScanner`] - If `UPnP` device discovery fails
pub async fn init(
    handle: crate::ws::server::WsServerHandle,
    #[cfg(feature = "tunnel")] tunnel_handle: Option<
        moosicbox_tunnel_sender::sender::TunnelSenderHandle,
    >,
) -> Result<(), InitError> {
    load_upnp_players().await?;

    let upnp_players = {
        let binding = UPNP_PLAYERS.read().await;
        binding.iter().cloned().collect::<Vec<_>>()
    };

    log::debug!("register_upnp_player: players={}", upnp_players.len());

    for (output, _player, _) in upnp_players {
        if let Err(err) = register_upnp_player(
            handle.clone(),
            #[cfg(feature = "tunnel")]
            tunnel_handle.as_ref(),
            output,
        )
        .await
        {
            log::error!("Failed to register server player: {err:?}");
        } else {
            log::debug!("Registered server player");
        }
    }

    Ok(())
}

/// Scans the network for `UPnP` media renderers and loads them as players.
///
/// This function performs `UPnP` device discovery and creates a player instance for each discovered
/// media renderer device. Players are stored in the [`UPNP_PLAYERS`] static collection. The
/// players of a renderer that got another address go on at the new one.
///
/// # Errors
///
/// * [`switchy_upnp::UpnpDeviceScannerError`] - If `UPnP` device discovery fails
///
/// # Panics
///
/// * If an audio output factory cannot be created for a discovered `UPnP` player
/// * If a player playback handler lock is poisoned
pub async fn load_upnp_players() -> Result<(), switchy_upnp::UpnpDeviceScannerError> {
    static SERVICE_ID: &str = "urn:upnp-org:serviceId:AVTransport";

    use moosicbox_audio_output::AudioOutputInfo;
    use moosicbox_player::{PlaybackHandler, PlayerSource};

    switchy_upnp::scan_devices().await?;

    for device in switchy_upnp::devices().await {
        let mut players = UPNP_PLAYERS.write().await;

        let Ok((device, service)) = switchy_upnp::get_device_and_service(&device.udn, SERVICE_ID)
        else {
            continue;
        };

        let mut is_known = false;
        for (_, player, _) in players.iter() {
            if player.device().udn() == device.udn() {
                player.move_to(device.clone());
                is_known = true;
            }
        }
        if is_known {
            continue;
        }

        for profile in moosicbox_media_api::profiles::PROFILES.names() {
            let Some(music_apis) = moosicbox_media_api::profiles::PROFILES
                .get(&profile)
                .map(|apis| apis.music_apis())
            else {
                continue;
            };

            let player = UpnpPlayer::new(
                Arc::new(Box::new(music_apis)),
                device.clone(),
                service.clone(),
                PlayerSource::Local,
            );

            let playback = player.playback.clone();
            let output = AudioOutputInfo::from(player.clone());

            let handler = PlaybackHandler::new(player.clone())
                .with_playback(playback)
                .with_output(Some(Arc::new(std::sync::Mutex::new(output.clone()))));

            player
                .playback_handler
                .write()
                .unwrap()
                .replace(handler.clone());

            players.push((output, player, handler));
        }
    }

    Ok(())
}

/// The player of the renderer that is the one of `audio_output_ids`, if it's known.
async fn find_player(audio_output_ids: &[String]) -> Option<KnownPlayer> {
    // TODO: This needs to handle multiple players
    UPNP_PLAYERS
        .read()
        .await
        .iter()
        .find(|(output, _, _)| !audio_output_ids.iter().any(|p| p != &output.id))
        .cloned()
}

/// Like [`find_player`], but looks for the renderer on the network if it isn't known: it may
/// have been switched on since.
async fn look_for_player(
    audio_output_ids: &[String],
) -> Result<Option<KnownPlayer>, UpnpDeviceScannerError> {
    load_upnp_players().await?;
    if let Some(player) = find_player(audio_output_ids).await {
        return Ok(Some(player));
    }
    switchy_upnp::rescan_devices().await?;
    load_upnp_players().await?;
    Ok(find_player(audio_output_ids).await)
}

/// Reads the volume of the renderer that is the one of `audio_output_ids`, from 0.0 to 1.0.
/// Returns `None` if it doesn't tell its volume, or isn't there.
pub async fn renderer_volume(audio_output_ids: &[String]) -> Option<f64> {
    match look_for_player(audio_output_ids).await {
        Ok(player) => player?.1.volume().await,
        Err(e) => {
            log::error!("Failed to load upnp players: {e:?}");
            None
        }
    }
}

/// Has the clients told how loud the renderers are that play, as a new one doesn't know: the
/// volume in the list of sessions may be one that was never read from the renderer.
pub async fn tell_volumes() {
    for (_, player, _) in UPNP_PLAYERS.read().await.iter() {
        player.tell_volume();
    }
}

/// Whether `update` is to stop a session that doesn't play on its renderer, which has the
/// `audio_output_ids`. The sessions share its player, so that would stop another one, or look
/// for a renderer that nobody needs.
///
/// `existing` is the player that the session has there, if it has one.
async fn has_nothing_to_stop(
    update: &UpdateSession,
    audio_output_ids: &[String],
    existing: Option<&KnownPlayer>,
) -> bool {
    if update.stop != Some(true) {
        return false;
    }
    let known = match existing {
        Some(player) => Some(player.clone()),
        None => find_player(audio_output_ids).await,
    };
    let playback = known.as_ref().and_then(|(_, player, _)| {
        let playback = player.playback.read().unwrap();
        playback.as_ref().map(|playback| {
            let is_own =
                playback.session_id == update.session_id && playback.profile == update.profile;
            (is_own, playback.playing)
        })
    });
    match playback {
        Some((true, _)) => return false,
        Some((false, true)) => return true,
        Some((false, false)) | None => {}
    }

    // It may still play from before the server was started, if the session was playing
    let Some(db) = PROFILES.get(&update.profile) else {
        return false;
    };
    let Ok(Some(session)) = moosicbox_session::get_session(&db, update.session_id).await else {
        return false;
    };
    let has_left = session.playback_target.as_ref() != Some(&update.playback_target);

    has_left && (!session.playing || known.is_none())
}

/// Handles playback update requests from WebSocket clients for `UPnP` players.
///
/// This function processes session update messages (play, pause, seek, volume, etc.) and applies
/// them to the appropriate `UPnP` media renderer. It creates new players as needed based on the
/// audio zone configuration.
#[cfg_attr(feature = "profiling", profiling::function)]
#[allow(clippy::too_many_lines)]
pub(super) fn handle_upnp_playback_update(
    update: &moosicbox_session::models::UpdateSession,
) -> std::pin::Pin<Box<dyn futures_util::Future<Output = ()> + Send>> {
    use moosicbox_player::DEFAULT_PLAYBACK_RETRY_OPTIONS;
    use moosicbox_session::get_session;

    let update = update.clone();
    let config_db = { CONFIG_DB.read().unwrap().clone().unwrap() };

    Box::pin(async move {
        log::debug!("Handling UPnP playback update={update:?}");
        let items = update
            .playlist
            .clone()
            .map(|playlist| playlist.items.into_iter().map(Into::into).collect());
        let profile = update.profile.clone();
        let updated = {
            {
                let existing = {
                    SESSION_UPNP_PLAYERS
                        .read()
                        .await
                        .get(&update.session_id)
                        .cloned()
                };
                let audio_output_ids =
                    match update_session_audio_output_ids(&update, &config_db).await {
                        Ok(ids) => ids,
                        Err(e) => {
                            log::error!("Failed to get audio output IDs: {e:?}");
                            return;
                        }
                    };
                let existing = existing
                    .filter(|(output, _, _)| !audio_output_ids.iter().any(|p| p != &output.id));

                if has_nothing_to_stop(&update, &audio_output_ids, existing.as_ref()).await {
                    log::debug!(
                        "handle_upnp_playback_update: Session {} doesn't play there",
                        update.session_id
                    );
                    return;
                }

                if let Some((_, upnp_player, player)) = existing {
                    log::debug!(
                        "handle_upnp_playback_update: Using existing player for session_id={}",
                        update.session_id
                    );
                    if update.playing == Some(false) {
                        upnp_player.recognize_stream().await;
                    }
                    player
                } else {
                    log::debug!(
                        "handle_upnp_playback_update: No existing player for session_id={}",
                        update.session_id
                    );
                    let found = match look_for_player(&audio_output_ids).await {
                        Ok(found) => found,
                        Err(e) => {
                            log::error!("Failed to load upnp players: {e:?}");
                            let error =
                                PlayerError::Renderer(format!("Couldn't look for players: {e}"));
                            report_error(update.session_id, profile, &error);
                            return;
                        }
                    };

                    if let Some((output, upnp_player, mut player)) = found {
                        if let Some(db) = PROFILES.get(&update.profile)
                            && let Ok(Some(session)) = get_session(&db, update.session_id).await
                        {
                            if let Err(e) = player
                                .init_from_session(update.profile.clone(), session, &update)
                                .await
                            {
                                moosicbox_assert::die_or_error!(
                                    "Failed to create new player from session: {e:?}"
                                );
                            }

                            SESSION_UPNP_PLAYERS.write().await.insert(
                                update.session_id,
                                (output, upnp_player.clone(), player.clone()),
                            );
                        }
                        if update.playing == Some(false) {
                            // It may play on from before the server was started again
                            upnp_player.recognize_stream().await;
                        }

                        player
                    } else {
                        log::error!("No UPnP player found for {audio_output_ids:?}");
                        let error =
                            PlayerError::Renderer("The player isn't on the network".to_string());
                        report_error(update.session_id, profile, &error);
                        return;
                    }
                }
            }
            .with_repeat(update.repeat)
            .update_playback(
                true,
                update.play,
                update.stop,
                update.playing,
                update.position,
                update.seek,
                update.volume,
                items,
                None,
                update.media_quality,
                Some(update.session_id),
                Some(update.profile),
                Some(update.playback_target),
                false,
                Some(DEFAULT_PLAYBACK_RETRY_OPTIONS),
            )
            .await
        };

        match updated {
            Ok(()) => {
                log::debug!("Updated UPnP player playback");
            }
            Err(err) => {
                log::error!("Failed to update UPnP player playback: {err:?}");
                report_error(update.session_id, profile, &err);
            }
        }
    })
}

/// Registers a `UPnP` player with the server.
///
/// This function creates a player registration for the specified `UPnP` media renderer and registers
/// it with the WebSocket server. It also sets up the playback update handler so the player can
/// receive control commands from clients.
///
/// # Errors
///
/// * [`moosicbox_ws::WebsocketSendError`] - If player registration with the WebSocket server fails
/// * [`moosicbox_ws::WebsocketSendError`] - If the WebSocket server handle is not available
///
/// # Panics
///
/// * If the static `CONFIG_DB` lock is poisoned
/// * If `CONFIG_DB` has not been initialized
#[allow(unused)]
pub async fn register_upnp_player(
    ws: crate::ws::server::WsServerHandle,
    #[cfg(feature = "tunnel")] tunnel_handle: Option<
        &moosicbox_tunnel_sender::sender::TunnelSenderHandle,
    >,
    audio_output: moosicbox_audio_output::AudioOutputInfo,
) -> Result<(), moosicbox_ws::WebsocketSendError> {
    log::debug!("register_upnp_player: Registering audio_output={audio_output:?}");
    let connection_id = moosicbox_ws::SERVER_CONNECTION_ID;

    let context = moosicbox_ws::WebsocketContext {
        connection_id: connection_id.to_string(),
        ..Default::default()
    };
    let payload = vec![moosicbox_session::models::RegisterPlayer {
        name: audio_output.name,
        audio_output_id: audio_output.id,
    }];

    let handle =
        WS_SERVER_HANDLE.read().await.clone().ok_or_else(|| {
            moosicbox_ws::WebsocketSendError::Unknown("No ws server handle".into())
        })?;

    let config_db = { CONFIG_DB.read().unwrap().clone().unwrap() };
    let players = moosicbox_ws::register_players(&config_db, &handle, &context, &payload).await?;

    for player in players {
        ws.add_player_action(player.id, handle_upnp_playback_update)
            .await;

        #[cfg(feature = "tunnel")]
        if let Some(handle) = tunnel_handle {
            handle.add_player_action(player.id, handle_upnp_playback_update);
        }
    }

    for profile in PROFILES.names() {
        if let Some(db) = PROFILES.get(&profile) {
            moosicbox_ws::broadcast_sessions(&db, &handle, &context, true).await?;
        }
    }

    Ok(())
}
