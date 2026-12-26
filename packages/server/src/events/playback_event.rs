//! Playback event handling and session broadcasting.
//!
//! This module provides event handling for playback state changes (play, pause, seek, track
//! change, etc.) and broadcasts session updates to connected WebSocket clients. It uses an
//! async service pattern to process commands in a dedicated task.

use std::{fmt::Display, sync::LazyLock};

use moosicbox_async_service::Arc;
use moosicbox_player::{Playback, PlayerError};
use moosicbox_session::models::UpdateSession;
use moosicbox_ws::{
    WebsocketSender, models::PlaybackError, send_playback_error_event, update_session,
};
use service::Commander as _;
use strum_macros::{AsRefStr, EnumString};
use switchy_async::sync::RwLock;
use switchy_database::profiles::PROFILES;

use crate::{CONFIG_DB, ws::server::WsServerHandle};

/// Global handle to the playback event service.
///
/// This is set during server startup and used by [`on_event`] to dispatch playback updates.
pub static PLAYBACK_EVENT_HANDLE: LazyLock<Arc<std::sync::RwLock<Option<service::Handle>>>> =
    LazyLock::new(|| Arc::new(std::sync::RwLock::new(None)));

/// Event handler for playback state changes.
///
/// This function is called when playback state changes occur (play, pause, seek, track change,
/// etc.) and dispatches the update to connected WebSocket clients via the playback event service.
///
/// # Panics
///
/// * If the static `PLAYBACK_EVENT_HANDLE` lock is poisoned
#[cfg_attr(feature = "profiling", profiling::function)]
pub fn on_event(update: &UpdateSession, _current: &Playback) {
    let update = update.clone();

    let Some(handle) = PLAYBACK_EVENT_HANDLE.read().unwrap().clone() else {
        return;
    };

    if let Err(err) = handle.send_command(Command::UpdateSession { update }) {
        moosicbox_assert::die_or_error!("Failed to broadcast update_session: {err:?}");
    }
}

/// Error handler for what goes wrong while something plays: tells the connected clients.
///
/// # Panics
///
/// * If the static `PLAYBACK_EVENT_HANDLE` lock is poisoned
pub fn on_error(playback: &Playback, error: &PlayerError) {
    report_error(playback.session_id, playback.profile.clone(), error);
}

/// Tells the connected clients that the player of a session couldn't do what it was asked to.
///
/// # Panics
///
/// * If the static `PLAYBACK_EVENT_HANDLE` lock is poisoned
pub fn report_error(session_id: u64, profile: String, error: &PlayerError) {
    if matches!(error, PlayerError::Cancelled) {
        return;
    }
    let Some(handle) = PLAYBACK_EVENT_HANDLE.read().unwrap().clone() else {
        return;
    };
    let error = PlaybackError {
        session_id,
        profile,
        message: error.to_string(),
    };
    if let Err(err) = handle.send_command(Command::PlaybackError { error }) {
        moosicbox_assert::die_or_error!("Failed to broadcast playback error: {err:?}");
    }
}

/// Commands processed by the playback event service.
#[derive(Debug, EnumString, AsRefStr)]
pub enum Command {
    /// Updates the playback session and broadcasts changes to clients.
    UpdateSession {
        /// The session update to process and broadcast.
        update: UpdateSession,
    },
    /// Tells clients that a player couldn't do what it was asked to.
    PlaybackError {
        /// What went wrong, and where.
        error: PlaybackError,
    },
}

#[cfg_attr(feature = "profiling", profiling::all_functions)]
impl Display for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

pub mod service {
    //! Async service definitions for playback event command processing.

    use crate::ws::server::WsServerHandle;

    moosicbox_async_service::async_service!(super::Command, super::Context<WsServerHandle>);
}

#[moosicbox_async_service::async_trait]
impl service::Processor for service::Service {
    type Error = service::Error;

    async fn process_command(
        ctx: Arc<RwLock<Context<WsServerHandle>>>,
        command: Command,
    ) -> Result<(), Self::Error> {
        log::debug!("process_command command={command}");
        match command {
            Command::UpdateSession { update } => {
                log::debug!("Received UpdateSession command: {update:?}");

                let config_db = if let Some(config_db) = CONFIG_DB.read().unwrap().as_ref() {
                    config_db.clone()
                } else {
                    log::error!("No DB connection");
                    return Err(std::io::Error::other("No CONFIG_DB connection").into());
                };

                let Some(db) = PROFILES.get(&update.profile) else {
                    log::error!("No DB connection");
                    return Err(std::io::Error::other("No DB connection").into());
                };

                let handle = { ctx.read().await.sender.clone() };

                if let Err(err) = update_session(&config_db, &db, &handle, None, &update).await {
                    moosicbox_assert::die_or_error!("Failed to update_session: {err:?}");
                }
            }
            Command::PlaybackError { error } => {
                let handle = { ctx.read().await.sender.clone() };

                if let Err(err) = send_playback_error_event(&handle, error).await {
                    log::error!("Failed to broadcast the playback error: {err:?}");
                }
            }
        }
        Ok(())
    }
}

/// Context for the playback event service.
///
/// Contains the WebSocket sender for broadcasting playback updates to clients.
pub struct Context<Sender: WebsocketSender> {
    sender: Sender,
}

impl<Sender: WebsocketSender> Context<Sender> {
    /// Creates a new playback event context with the given WebSocket sender.
    #[must_use]
    pub const fn new(sender: Sender) -> Self {
        Self { sender }
    }
}
