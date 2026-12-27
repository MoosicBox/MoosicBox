//! Local audio player initialization and management.
//!
//! This module handles initialization of local audio players for available audio output devices,
//! registers them with the server, and manages playback updates from WebSocket clients.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, RwLock};

use moosicbox_audio_output::{AudioOutputInfo, AudioOutputScannerError};
use moosicbox_audio_zone::models::AudioZone;
use moosicbox_player::{
    PlaybackHandler, PlayerError,
    local::{LocalPlayer, OutputDevices},
};
use moosicbox_session::models::{PlaybackTarget, Session, UpdateSession};
use moosicbox_ws::WebsocketSendError;
use switchy_database::config::ConfigDatabase;
use switchy_database::profiles::PROFILES;
use thiserror::Error;

use crate::{WS_SERVER_HANDLE, events::playback_event::report_error};

type ServerPlayer = (LocalPlayer, PlaybackHandler);

/// Global registry of local players managed by the server.
///
/// The map key is the session ID. Each value stores the local player instance and its
/// associated playback handler.
pub static SERVER_PLAYERS: LazyLock<switchy_async::sync::RwLock<BTreeMap<u64, ServerPlayer>>> =
    LazyLock::new(|| switchy_async::sync::RwLock::new(BTreeMap::new()));

/// The devices that the zones play to, if not those of this machine (for tests).
static DEVICES: RwLock<Option<Arc<dyn OutputDevices>>> = RwLock::new(None);

#[cfg(all(test, feature = "sqlite-sqlx", not(feature = "simulator")))]
mod tests;

/// Errors that can occur during local player initialization.
#[derive(Debug, Error)]
pub enum InitError {
    /// WebSocket communication error.
    #[error(transparent)]
    WebsocketSend(#[from] WebsocketSendError),
    /// Audio output device scanning error.
    #[error(transparent)]
    AudioOutputScanner(#[from] AudioOutputScannerError),
}

/// Initializes local audio players for all available audio output devices.
///
/// This function scans for available audio output devices on the system and registers a player
/// for each device. Players are stored in the [`SERVER_PLAYERS`] static map and are available
/// for playback control.
///
/// # Errors
///
/// * [`InitError::AudioOutputScanner`] - If audio device scanning fails
/// * [`InitError::WebsocketSend`] - If the WebSocket server handle is not available
pub async fn init(
    config_db: &ConfigDatabase,
    #[cfg(feature = "tunnel")] tunnel_handle: Option<
        moosicbox_tunnel_sender::sender::TunnelSenderHandle,
    >,
) -> Result<(), InitError> {
    // A simulated server has no outputs: the machine's own aren't part of the simulation
    #[cfg(not(feature = "simulator"))]
    moosicbox_audio_output::scan_outputs().await?;

    let handle =
        WS_SERVER_HANDLE.read().await.clone().ok_or_else(|| {
            moosicbox_ws::WebsocketSendError::Unknown("No ws server handle".into())
        })?;

    for audio_output in moosicbox_audio_output::outputs().await {
        if let Err(err) = register_server_player(
            config_db,
            handle.clone(),
            #[cfg(feature = "tunnel")]
            tunnel_handle.as_ref(),
            audio_output.clone(),
        )
        .await
        {
            log::error!("Failed to register server player: {err:?}");
        } else {
            log::debug!("Registered server player audio_output={audio_output:?}");
        }
    }

    Ok(())
}

/// Handles playback update requests from WebSocket clients for local players.
///
/// This function processes session update messages (play, pause, seek, volume, etc.) and applies
/// them to the appropriate local audio player. It creates new players as needed based on the
/// audio zone configuration. What goes wrong is told to the clients.
#[cfg_attr(feature = "profiling", profiling::function)]
fn handle_server_playback_update(
    update: &moosicbox_session::models::UpdateSession,
) -> std::pin::Pin<Box<dyn futures_util::Future<Output = ()> + Send>> {
    let update = update.clone();

    Box::pin(async move {
        log::debug!("Handling server playback update");

        let session_id = update.session_id;
        let profile = update.profile.clone();

        match update_server_playback(update).await {
            Ok(()) => {
                log::debug!("Updated server player playback");
            }
            Err(err) => {
                log::error!("Failed to update server player playback: {err:?}");
                report_error(session_id, profile, &err);
            }
        }
    })
}

/// Applies `update` to the player of its session: one playing in the zone the session is in.
async fn update_server_playback(update: UpdateSession) -> Result<(), PlayerError> {
    let Some(db) = PROFILES.get(&update.profile) else {
        return Ok(());
    };
    let Some(config_db) = crate::CONFIG_DB.read().unwrap().clone() else {
        log::error!("Can't update the server's playback: no config database");
        return Ok(());
    };
    let Some(session) = moosicbox_session::get_session(&db, update.session_id).await? else {
        return Ok(());
    };
    if session.playback_target.as_ref() != Some(&update.playback_target) {
        return leave(update.session_id, &update.playback_target).await;
    }
    if update.stop == Some(true) && !SERVER_PLAYERS.read().await.contains_key(&session.id) {
        return Ok(());
    }
    let audio_zone = moosicbox_session::get_session_audio_zone(&db, &config_db, update.session_id)
        .await?
        .ok_or_else(|| PlayerError::Output("The audio zone is not there".to_string()))?;

    let handler = session_player(audio_zone, session, &update).await?;
    apply(handler, update).await
}

/// Applies `update` to the player with this `handler`, unless it is retired meanwhile.
async fn apply(handler: PlaybackHandler, mut update: UpdateSession) -> Result<(), PlayerError> {
    let session_id = update.session_id;
    let items = update
        .playlist
        .take()
        .map(|playlist| playlist.items.into_iter().map(Into::into).collect());

    let mut handler = handler.with_repeat(update.repeat);
    let updated = handler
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
            Some(moosicbox_player::DEFAULT_PLAYBACK_RETRY_OPTIONS),
        )
        .await;

    // Nobody could stop it any more if it was started again
    let is_retired = SERVER_PLAYERS
        .read()
        .await
        .get(&session_id)
        .is_none_or(|(_, current)| current.id != handler.id);
    if is_retired {
        log::debug!("Session {session_id} has left the player {}", handler.id);
        return stop(&mut handler).await;
    }

    updated
}

/// Stops the player of the session if it is the one that plays on `target`, which the session
/// has left.
async fn leave(session_id: u64, target: &PlaybackTarget) -> Result<(), PlayerError> {
    let player = {
        let mut players = SERVER_PLAYERS.write().await;
        let is_there = players.get(&session_id).is_some_and(|(player, _)| {
            let playback = player.playback.read().unwrap();
            playback.as_ref().and_then(|x| x.playback_target.as_ref()) == Some(target)
        });
        if is_there {
            players.remove(&session_id)
        } else {
            None
        }
    };

    match player {
        Some(player) => retire(player).await,
        None => Ok(()),
    }
}

/// Stops a player that isn't used any more, and lets go of its outputs.
async fn retire((player, mut handler): ServerPlayer) -> Result<(), PlayerError> {
    let stopped = stop(&mut handler).await;
    // They hold each other
    player.playback_handler.write().unwrap().take();
    stopped
}

async fn stop(handler: &mut PlaybackHandler) -> Result<(), PlayerError> {
    handler
        .update_playback(
            true,
            None,
            Some(true),
            Some(false),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            false,
            Some(moosicbox_player::DEFAULT_PLAYBACK_RETRY_OPTIONS),
        )
        .await
}

/// The player of the session in its `audio_zone`: the one it has, or a new one that `update`
/// is about to be applied to.
async fn session_player(
    audio_zone: AudioZone,
    session: Session,
    update: &UpdateSession,
) -> Result<PlaybackHandler, PlayerError> {
    let session_id = session.id;
    // Until the new player is there: another update would make one more
    let mut players = SERVER_PLAYERS.write().await;

    let output_id = players
        .get(&session_id)
        .and_then(|(player, _)| player.output.as_ref())
        .map(|output| output.lock().unwrap().id.clone());
    if let Some(output_id) = &output_id
        && !audio_zone
            .players
            .iter()
            .any(|p| p.audio_output_id != *output_id)
        && let Some((_, handler)) = players.get(&session_id)
    {
        return Ok(handler.clone());
    }

    let outputs = outputs().await;

    // Every output of the zone plays at once; the first is the primary.
    let zone_outputs: Vec<_> = audio_zone
        .players
        .iter()
        .filter_map(|x| {
            outputs
                .iter()
                .find(|output| output.id == x.audio_output_id)
                .cloned()
        })
        .collect();

    if zone_outputs.is_empty() {
        return Err(PlayerError::Output(format!(
            "No output of the audio zone \"{}\" is connected",
            audio_zone.name
        )));
    }

    let local_player = LocalPlayer::new(moosicbox_player::PlayerSource::Local, None)
        .await?
        .with_outputs(zone_outputs)
        .with_profile_config(moosicbox_config::AppType::Server)
        // Listed by session, so clients can find the pipeline
        // playing their session to monitor it
        .with_pipeline_label(moosicbox_player::local::session_pipeline_label(session_id));
    let devices = DEVICES.read().unwrap().clone();
    let local_player = match devices {
        Some(devices) => local_player.with_devices(devices),
        None => local_player,
    };

    let mut handler = PlaybackHandler::new(local_player.clone())
        .with_playback(local_player.playback.clone())
        .with_output(local_player.output.clone());

    local_player
        .playback_handler
        .write()
        .unwrap()
        .replace(handler.clone());

    handler
        .init_from_session(update.profile.clone(), session, update)
        .await?;

    let previous = players.insert(session_id, (local_player, handler.clone()));
    drop(players);

    // The zone has other outputs now
    if let Some(previous) = previous
        && !audio_zone
            .players
            .iter()
            .any(|p| Some(&p.audio_output_id) == output_id.as_ref())
        && let Err(e) = retire(previous).await
    {
        log::error!("Failed to stop the player on the previous output: {e:?}");
    }

    Ok(handler)
}

/// The outputs there are.
async fn outputs() -> Vec<AudioOutputInfo> {
    let devices = DEVICES.read().unwrap().clone();
    if let Some(devices) = devices {
        return devices
            .devices()
            .iter()
            .map(|device| AudioOutputInfo::from(&device.info))
            .collect();
    }
    moosicbox_audio_output::outputs().await
}

/// Registers a local audio player with the server.
///
/// This function creates a player connection for the specified audio output device and registers
/// it with the WebSocket server. It also sets up the playback update handler so the player can
/// receive control commands from clients.
///
/// # Errors
///
/// * [`moosicbox_ws::WebsocketSendError`] - If player registration with the WebSocket server fails
/// * [`moosicbox_ws::WebsocketSendError`] - If the WebSocket server handle is not available
pub async fn register_server_player(
    config_db: &ConfigDatabase,
    ws: crate::ws::server::WsServerHandle,
    #[cfg(feature = "tunnel")] tunnel_handle: Option<
        &moosicbox_tunnel_sender::sender::TunnelSenderHandle,
    >,
    audio_output: moosicbox_audio_output::AudioOutputInfo,
) -> Result<(), moosicbox_ws::WebsocketSendError> {
    use crate::WS_SERVER_HANDLE;

    let connection_id = moosicbox_ws::SERVER_CONNECTION_ID;

    let context = moosicbox_ws::WebsocketContext {
        connection_id: connection_id.to_string(),
        ..Default::default()
    };
    let payload = moosicbox_session::models::RegisterConnection {
        connection_id: connection_id.to_string(),
        name: "MoosicBox Server".to_string(),
        players: vec![moosicbox_session::models::RegisterPlayer {
            name: audio_output.name,
            audio_output_id: audio_output.id.clone(),
        }],
    };

    let handle =
        WS_SERVER_HANDLE.read().await.clone().ok_or_else(|| {
            moosicbox_ws::WebsocketSendError::Unknown("No ws server handle".into())
        })?;

    let connection =
        moosicbox_ws::register_connection(config_db, &handle, &context, &payload).await?;

    let player = connection
        .players
        .iter()
        .find(|x| x.audio_output_id == audio_output.id)
        .ok_or_else(|| {
            moosicbox_ws::WebsocketSendError::Unknown("No player on connection".into())
        })?;

    ws.add_player_action(player.id, handle_server_playback_update)
        .await;

    #[cfg(feature = "tunnel")]
    if let Some(handle) = tunnel_handle {
        handle.add_player_action(player.id, handle_server_playback_update);
    }

    for profile in PROFILES.names() {
        if let Some(db) = PROFILES.get(&profile) {
            moosicbox_ws::broadcast_sessions(&db, &handle, &context, true).await?;
        }
    }

    Ok(())
}
