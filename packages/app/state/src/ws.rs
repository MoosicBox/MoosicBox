//! `WebSocket` connection management for `MoosicBox` application state.
//!
//! This module provides functionality for establishing and managing `WebSocket`
//! connections to `MoosicBox` servers, including message handling, connection
//! lifecycle management, and playback state synchronization.
//!
//! # Features
//!
//! * `WebSocket` connection initialization and teardown
//! * One queue of messages for the server, whatever becomes of the connection
//! * Playback state synchronization across clients
//! * Session and audio zone updates via `WebSocket` events
//!
//! # Example
//!
//! ```no_run
//! # use moosicbox_app_state::AppState;
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let state = AppState::new();
//!
//! // Start WebSocket connection
//! state.start_ws_connection().await?;
//!
//! // Connection handles messages automatically
//! // Close when done
//! state.close_ws_connection().await?;
//! # Ok(())
//! # }
//! ```

#![allow(clippy::module_name_repetitions)]

use moosicbox_app_ws::{
    CloseError, Outbox, OutgoingMessage, WebsocketSendError, WsClient, WsHandle, WsMessage,
};
use moosicbox_audio_output::AudioOutputScannerError;
use moosicbox_player::{DEFAULT_PLAYBACK_RETRY_OPTIONS, PlayerError};
use moosicbox_session::models::{ApiSession, ApiUpdateSession};
use moosicbox_ws::models::{EmptyPayload, InboundPayload, OutboundPayload, SetSeek};
use serde::Serialize;
use switchy_async::{task::JoinError, util::CancellationToken};
use thiserror::Error;

use crate::{AppState, AppStateError};

/// `WebSocket` connection initialization message.
///
/// Contains the connection identifier and `WebSocket` URL needed to establish
/// a connection to the `MoosicBox` server.
#[derive(Clone, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct WsConnectMessage {
    /// Unique identifier for this connection
    pub connection_id: String,
    /// `WebSocket` URL to connect to
    pub ws_url: String,
}

/// Errors that can occur during `WebSocket` initialization.
#[derive(Debug, Error)]
pub enum InitWsError {
    /// Audio output scanner error
    #[error(transparent)]
    AudioOutputScanner(#[from] AudioOutputScannerError),
    /// JSON serialization/deserialization error
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
    /// Error closing existing `WebSocket` connection
    #[error(transparent)]
    CloseWs(#[from] CloseWsError),
    /// Required `MoosicBox` profile is missing
    #[error("Missing profile")]
    MissingProfile,
}

/// Errors that can occur when closing a `WebSocket` connection.
#[derive(Debug, Error)]
pub enum CloseWsError {
    /// Error from the underlying `WebSocket` close operation
    #[error(transparent)]
    Close(#[from] CloseError),
    /// Error joining async task handles
    #[error(transparent)]
    Join(#[from] JoinError),
}

/// Errors that can occur when sending a `WebSocket` message.
#[derive(Debug, Error)]
pub enum SendWsMessageError {
    /// Error from the underlying `WebSocket` send operation
    #[error(transparent)]
    WebsocketSend(#[from] WebsocketSendError),
    /// Error handling the `WebSocket` message
    #[error(transparent)]
    HandleWsMessage(#[from] HandleWsMessageError),
}

/// Errors that can occur when handling incoming `WebSocket` messages.
#[derive(Debug, Error)]
pub enum HandleWsMessageError {
    /// JSON serialization/deserialization error
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
    /// Audio player error
    #[error(transparent)]
    Player(#[from] PlayerError),
}

/// How often the app asks through the tunnel what it may do.
#[cfg(not(test))]
const CHECK_RIGHTS_EVERY: std::time::Duration = std::time::Duration::from_mins(1);
#[cfg(test)]
const CHECK_RIGHTS_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

impl AppState {
    /// Establishes a `WebSocket` connection to the `MoosicBox` server.
    ///
    /// Creates and starts a `WebSocket` client connection, spawns a message handling loop,
    /// and sends an initial connection ID request. The connection runs until cancelled
    /// or an error occurs.
    ///
    /// # Errors
    ///
    /// * If the existing websocket connection fails to close
    /// * If the websocket connection is `UNAUTHORIZED`
    /// * If the request is missing a `MoosicBox` profile
    ///
    /// # Panics
    ///
    /// * If any of the required state properties are missing
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use moosicbox_app_state::AppState;
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let state = AppState::new();
    /// state.start_ws_connection().await?;
    /// state.close_ws_connection().await?;
    /// # Ok(())
    /// # }
    /// ```
    #[allow(clippy::too_many_lines)]
    pub async fn start_ws_connection(&self) -> Result<(), AppStateError> {
        log::debug!("init_ws_connection: attempting to connect to ws");
        let generation = self.connection_generation();
        let Some(config) = self.connection_config.read().await.clone() else {
            log::debug!("init_ws_connection: no active connection configuration");
            return Ok(());
        };
        {
            let token = self.ws_token.read().await.clone();
            if let Some(token) = token {
                token.cancel();
            }
        }
        let token = {
            let token = CancellationToken::new();
            self.ws_token.write().await.replace(token.clone());
            token
        };

        let api_url = config.api_url().to_string();
        let profile = config.profile().to_string();

        let client_id = self.client_id.read().await.clone();
        let signature_token = self.signature_token.read().await.clone();

        let ws_url = format!("ws{}/ws", &api_url[4..]);
        {
            *self.ws_url.write().await = Some(ws_url.clone());
        }
        let (client, handle) = WsClient::with_outbox(ws_url, self.ws_outbox.read().await.clone());

        self.ws_handle.write().await.replace(handle.clone());

        if client_id.is_some() {
            self.keep_checking_rights(token.clone(), generation);
        }

        // Straight to the server, the access token signs the WebSocket in.
        // Through the tunnel, the signature token does.
        let authorization = if client_id.is_none() {
            self.api_token.read().await.clone()
        } else {
            None
        };
        let client = client
            .with_cancellation_token(token.clone())
            .with_root_certificates(switchy_http::reqwest::extra_ca_certificates().to_vec())
            .with_authorization(authorization);
        let state = self.clone();

        let (tx, mut rx) = switchy_async::sync::mpsc::unbounded();

        switchy_async::runtime::Handle::current().spawn_with_name("ws message loop", async move {
            while let Some(m) = switchy_async::select! {
                resp = rx.recv_async() => {
                    resp.ok()
                }
                () = token.cancelled() => {
                    log::debug!("message loop cancelled");
                    None
                }
            } {
                if !state.is_active_connection_generation(generation) {
                    log::debug!("Ignoring a message of a connection that was replaced");
                    break;
                }
                match m {
                    WsMessage::TextMessage(message) => {
                        match serde_json::from_str::<OutboundPayload>(&message) {
                            Ok(message) => {
                                if let Err(e) = state.handle_ws_message(message).await {
                                    log::error!("Failed to handle_ws_message: {e:?}");
                                }
                            }
                            Err(e) => {
                                moosicbox_assert::die_or_error!(
                                    "got invalid message: {message}: {e:?}"
                                );
                            }
                        }
                    }
                    WsMessage::Message(bytes) => match String::from_utf8(bytes.into()) {
                        Ok(message) => match serde_json::from_str::<OutboundPayload>(&message) {
                            Ok(message) => {
                                if let Err(e) = state.handle_ws_message(message).await {
                                    log::error!("Failed to handle_ws_message: {e:?}");
                                }
                            }
                            Err(e) => {
                                moosicbox_assert::die_or_error!(
                                    "got invalid message: {message}: {e:?}"
                                );
                            }
                        },
                        Err(e) => {
                            log::error!("Failed to read ws message: {e:?}");
                        }
                    },
                    WsMessage::Ping => {
                        log::trace!("got ping");
                    }
                }
            }
            log::debug!("Exiting ws message loop");
        });

        Ok(client
            .start_with_lifecycle(
                client_id,
                signature_token,
                profile,
                {
                    let handle = handle.clone();
                    let state = self.clone();
                    move || {
                        state
                            .ws_connects
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let status_state = state.clone();
                        switchy_async::runtime::Handle::current().spawn_with_name(
                            "moosicbox_app_state: ws ready",
                            async move {
                                if status_state.is_active_connection_generation(generation) {
                                    let has_connection_id =
                                        status_state.connection_id.read().await.is_some();
                                    let init_result = if has_connection_id {
                                        status_state
                                            .initialize_connection_dependencies(generation)
                                            .await
                                    } else {
                                        status_state.refresh_rights().await;
                                        status_state.fetch_audio_zones().await
                                    };
                                    if let Err(e) = init_result {
                                        log::debug!(
                                            "ws ready: initialize_connection_dependencies failed: {e:?}"
                                        );
                                    }
                                    if status_state.is_active_connection_generation(generation) {
                                        status_state
                                            .set_connection_status(crate::ConnectionStatus::Ready)
                                            .await;
                                    }
                                }
                            },
                        );
                        switchy_async::runtime::Handle::current().spawn_with_name(
                            "moosicbox_app_state: ws GetConnectionId",
                            {
                                let handle = handle.clone();
                                let state = state.clone();
                                async move {
                                    log::debug!("Sending GetConnectionId");
                                    if let Err(e) = state
                                        .send_ws_message(
                                            &handle,
                                            InboundPayload::GetConnectionId(EmptyPayload {}),
                                            true,
                                        )
                                    {
                                        log::error!(
                                            "Failed to send GetConnectionId WS message: {e:?}"
                                        );
                                    }
                                }
                            },
                        );
                    }
                },
                {
                    let state = self.clone();
                    move |attempt| {
                        let state = state.clone();
                        switchy_async::runtime::Handle::current().spawn_with_name(
                            "moosicbox_app_state: ws reconnecting",
                            async move {
                                if state.is_active_connection_generation(generation) {
                                    state
                                        .set_connection_status(
                                            crate::ConnectionStatus::Reconnecting { attempt },
                                        )
                                        .await;
                                }
                            },
                        );
                    }
                },
                tx,
            )
            .await?)
    }

    /// Checks now and then what this device may do, until `token` is cancelled. Through the
    /// tunnel, the server can't end the connection when that changes.
    fn keep_checking_rights(&self, token: CancellationToken, generation: u64) {
        let state = self.clone();
        switchy_async::runtime::Handle::current().spawn_with_name(
            "moosicbox_app_state: check rights",
            async move {
                loop {
                    switchy_async::select! {
                        () = switchy_async::time::sleep(CHECK_RIGHTS_EVERY) => {}
                        () = token.cancelled() => return,
                    }
                    if !state.is_active_connection_generation(generation) {
                        return;
                    }
                    state.check_rights(generation).await;
                }
            },
        );
    }

    /// Closes the active `WebSocket` connection.
    ///
    /// Terminates the `WebSocket` connection and aborts the message handling task.
    /// Safe to call even if no connection is active.
    ///
    /// # Errors
    ///
    /// * If the websocket connection fails to close
    pub async fn close_ws_connection(&self) -> Result<(), AppStateError> {
        log::debug!("close_ws_connection: attempting to close ws connection");

        let handle = self.ws_handle.read().await.clone();
        if let Some(handle) = handle {
            handle.close();
        }

        let handle = self.ws_join_handle.write().await.take();
        if let Some(handle) = handle {
            handle.abort();
        }

        log::debug!("close_ws_connection: ws connection closed");

        Ok(())
    }

    /// Sends a command of the user to the server, now or as soon as there is a
    /// connection.
    ///
    /// While it waits, a later command that sets the same takes its place. When it
    /// waited too long, it is given up, and the listeners for that are told.
    ///
    /// # Errors
    ///
    /// * If this device doesn't have the rights for it
    /// * If the message is too large to send
    ///
    /// # Panics
    ///
    /// * If the websocket message serialization fails
    pub async fn queue_ws_message(
        &self,
        message: InboundPayload,
        handle_update: bool,
    ) -> Result<(), AppStateError> {
        let rights = self.rights();
        if message.required_rights() > rights {
            return Err(AppStateError::unknown(rights.refusal()));
        }

        let outbox = self.ws_outbox.read().await.clone();
        outbox
            .push(outgoing(&message).command())
            .map_err(SendWsMessageError::WebsocketSend)?;
        self.watch_outbox(outbox);

        if handle_update && let Some(update) = own_update(message) {
            // The next command builds on it, even when a player is slow to follow
            self.apply_session_update(&update).await;
            self.play_own_update(update, true);
        }

        Ok(())
    }

    /// Drops what gets too old in `outbox`, until nothing waits in it, and tells the
    /// listeners when commands were among that.
    fn watch_outbox(&self, outbox: Outbox) {
        if !outbox.start_watching() {
            return;
        }
        let state = self.clone();
        switchy_async::runtime::Handle::current().spawn_with_name(
            "moosicbox_app_state: watch unsent messages",
            async move {
                loop {
                    switchy_async::time::sleep(std::time::Duration::from_secs(1)).await;
                    let (dropped, waiting) = outbox.drop_old();
                    if dropped > 0 {
                        log::warn!("{dropped} commands could not be sent");
                        for listener in &state.on_commands_not_sent_listeners {
                            listener().await;
                        }
                    }
                    if !waiting {
                        break;
                    }
                }
            },
        );
    }

    /// Leaves behind what is meant for the server so far, and what it told: that means
    /// nothing, or something else, with another server.
    pub(crate) async fn forget_messages(&self) {
        self.ws_messages.clear();
        self.ws_updates.clear();
        std::mem::take(&mut *self.ws_outbox.write().await).clear();
    }

    /// Sends a `WebSocket` message to the server that no user is waiting for.
    ///
    /// Queues the message for the `WebSocket` connection of `handle`, or the next one to
    /// the same server. If `handle_update` is true, also applies the update to local
    /// players asynchronously. What this device doesn't have the rights for is left
    /// out.
    ///
    /// # Errors
    ///
    /// * If the message is too large to send
    ///
    /// # Panics
    ///
    /// * If the websocket message serialization fails
    pub fn send_ws_message(
        &self,
        handle: &WsHandle,
        message: InboundPayload,
        handle_update: bool,
    ) -> Result<(), AppStateError> {
        log::debug!("send_ws_message: handle_update={handle_update} message={message:?}");

        if message.required_rights() > self.rights() {
            log::debug!("send_ws_message: this device doesn't have the rights for {message}");
            return Ok(());
        }

        handle
            .queue(outgoing(&message))
            .map_err(SendWsMessageError::WebsocketSend)?;

        if handle_update && let Some(update) = own_update(message) {
            self.play_own_update(update, false);
        }

        Ok(())
    }

    /// Applies an update that was sent to the server to local players as well, after
    /// those before it, and to its session unless it is `applied` there already.
    fn play_own_update(&self, update: ApiUpdateSession, applied: bool) {
        let state = self.clone();
        self.ws_updates
            .spawn("moosicbox_app_state: apply own update", async move {
                if let Err(e) = state.play_update(&update, true, applied).await {
                    log::error!("Failed to apply own update: {e:?}");
                }
            });
    }

    /// Processes an incoming `WebSocket` message from the server.
    ///
    /// Handles various message types including session updates, connection info, audio
    /// zones, and playback commands. Triggers appropriate state updates and notifies
    /// registered listeners. This is done in the background, after the messages before.
    ///
    /// # Errors
    ///
    /// * If fails to handle playback update
    /// * If fails to update audio zones
    /// * If fails to update connection outputs
    /// * If fails to update playlists
    ///
    /// # Examples
    ///
    /// ```ignore
    /// # use moosicbox_app_state::AppState;
    /// # use moosicbox_ws::models::OutboundPayload;
    /// # async fn example(state: AppState, message: OutboundPayload) -> Result<(), Box<dyn std::error::Error>> {
    /// state.handle_ws_message(message).await?;
    /// # Ok(())
    /// # }
    /// ```
    #[allow(clippy::too_many_lines)]
    pub async fn handle_ws_message(&self, message: OutboundPayload) -> Result<(), AppStateError> {
        log::debug!("handle_ws_message: {message:?}");
        let generation = self.connection_generation();

        for listener in &self.on_before_handle_ws_message_listeners {
            listener(&message).await;
        }

        let state = self.clone();

        self.ws_messages.spawn("handle_ws_message", async move {
            if !state.is_active_connection_generation(generation) {
                log::debug!("Ignoring {message} of a connection that was replaced");
                return;
            }
            let handled = async {
                match &message {
                    OutboundPayload::SessionUpdated(payload) => {
                        state.handle_playback_update(&payload.payload, true).await?;
                    }
                    OutboundPayload::SetSeek(payload) => {
                        state
                            .handle_playback_update(&seek_update(payload.payload.clone()), true)
                            .await?;
                    }
                    OutboundPayload::ConnectionId(payload) => {
                        state
                            .ws_connection_id
                            .write()
                            .await
                            .replace(payload.connection_id.clone());
                    }
                    OutboundPayload::Connections(payload) => {
                        (*state.current_connections.write().await).clone_from(&payload.payload);

                        state.update_audio_zones().await?;

                        for listener in &state.on_connections_updated_listeners {
                            listener(&payload.payload).await;
                        }
                    }
                    OutboundPayload::Sessions(payload) => {
                        let player_ids = {
                            let mut player_ids = vec![];
                            let player_sessions = state
                                .pending_player_sessions
                                .read()
                                .await
                                .iter()
                                .map(|(x, y)| (*x, *y))
                                .collect::<Vec<_>>();

                            let profile = { state.profile.read().await.clone() };

                            if let Some(profile) = profile {
                                for (player_id, session_id) in player_sessions {
                                    if let Some(session) =
                                        payload.payload.iter().find(|x| x.session_id == session_id)
                                    {
                                        let mut binding = state.active_players.write().await;
                                        let player = binding
                                            .iter_mut()
                                            .find(|x| x.player.id == player_id)
                                            .map(|x| &mut x.player);

                                        if let Some(player) = player {
                                            log::debug!(
                                                "handle_ws_message: init_from_api_session session={session:?}"
                                            );
                                            if let Err(e) = player
                                                .init_from_api_session(
                                                    profile.clone(),
                                                    session.clone(),
                                                )
                                                .await
                                            {
                                                log::error!(
                                                    "Failed to init player from api session: {e:?}"
                                                );
                                            }
                                            drop(binding);
                                            player_ids.push(player_id);
                                        }
                                    }
                                }
                            }

                            player_ids
                        };
                        {
                            state
                                .pending_player_sessions
                                .write()
                                .await
                                .retain(|id, _| !player_ids.contains(id));
                        }
                        {
                            state.note_sessions(&payload.payload).await;
                            (*state.current_sessions.write().await).clone_from(&payload.payload);
                            state.drop_players_without_session().await;
                            // A session that's gone isn't waiting for audio
                            state.buffering_sessions.write().await.retain(|id| {
                                payload.payload.iter().any(|x| x.session_id == *id)
                            });

                            for listener in &state.on_current_sessions_updated_listeners {
                                listener(&payload.payload).await;
                            }
                        }

                        state.update_audio_zones().await?;
                        state
                            .update_connection_outputs(
                                &payload
                                    .payload
                                    .iter()
                                    .map(|x| x.session_id)
                                    .collect::<Vec<_>>(),
                            )
                            .await?;
                        state.update_playlist().await;
                    }

                    OutboundPayload::AudioZoneWithSessions(payload) => {
                        (*state.current_audio_zones.write().await).clone_from(&payload.payload);

                        state.update_audio_zones().await?;

                        for listener in &state.on_audio_zone_with_sessions_updated_listeners {
                            listener(&payload.payload).await;
                        }
                    }
                    OutboundPayload::Refused(_) => {
                        // It has other rights than the app knew. The messages after this one
                        // don't wait for the answer
                        let state = state.clone();
                        switchy_async::runtime::Handle::current().spawn_with_name(
                            "moosicbox_app_state: check rights",
                            async move { state.check_rights(generation).await },
                        );
                    }
                    _ => {}
                }

                for listener in &state.on_after_handle_ws_message_listeners {
                    listener(&message).await;
                }

                Ok::<_, AppStateError>(())
            };
            if let Err(e) = handled.await {
                log::error!("Failed to handle {message}: {e:?}");
            }
        });

        Ok(())
    }

    /// Applies an update to a session's state fields.
    ///
    /// This method updates the session matching `update.session_id` in `current_sessions`
    /// with any non-`None` fields from the update, and records whether its player
    /// is waiting for audio in `buffering_sessions`. This is a pure state mutation
    /// without player interaction or event triggering.
    pub async fn apply_session_update(&self, update: &ApiUpdateSession) {
        self.note_volume(update).await;

        let mut binding = self.current_sessions.write().await;
        let session = binding
            .iter_mut()
            .find(|x| x.session_id == update.session_id);

        if let Some(session) = session {
            if let Some(seek) = update.seek {
                session.seek.replace(seek);
            }
            if let Some(name) = update.name.clone() {
                session.name = name;
            }
            if let Some(active) = update.active {
                session.active = active;
            }
            if let Some(playing) = update.sets_playing() {
                session.playing = playing;
            }
            if let Some(volume) = update.volume {
                session.volume.replace(volume);
            }
            if let Some(position) = update.position {
                session.position.replace(position);
            }
            if let Some(playlist) = update.playlist.clone() {
                session.playlist.items = playlist.items;
            }
            if let Some(media_quality) = update.media_quality {
                session.media_quality = media_quality;
            }
            if let Some(repeat) = update.repeat {
                session.repeat = repeat;
            }
            if let Some(shuffle) = update.shuffle.clone() {
                session.shuffle = shuffle;
            }
            if !matches!(
                update.playback_target,
                moosicbox_session::models::ApiPlaybackTarget::AudioZone { audio_zone_id: 0 }
            ) {
                session
                    .playback_target
                    .replace(update.playback_target.clone().into());
            }
        }
        drop(binding);

        // A paused or stopped session isn't waiting for audio
        let halted = update.sets_playing() == Some(false);
        let buffering = if halted {
            Some(false)
        } else {
            update.buffering
        };
        if let Some(buffering) = buffering {
            let mut sessions = self.buffering_sessions.write().await;
            if buffering {
                sessions.insert(update.session_id);
            } else {
                sessions.remove(&update.session_id);
            }
        }
    }

    /// Updates the playlist for the current session.
    ///
    /// Fetches the current session and triggers all registered playlist update
    /// listeners with the session data. If no current session is set or the
    /// session doesn't exist, the method returns early.
    pub async fn update_playlist(&self) {
        log::trace!("update_playlist");

        for listener in &self.on_before_update_playlist_listeners {
            listener().await;
        }

        let current_session_id = { *self.current_session_id.read().await };
        let Some(current_session_id) = current_session_id else {
            log::debug!("update_playlist: no CURRENT_SESSION_ID");
            return;
        };

        log::trace!("update_playlist: current_session_id={current_session_id}");

        let session = {
            let binding = self.current_sessions.read().await;
            let sessions: &[ApiSession] = &binding;
            let session = sessions
                .iter()
                .find(|x| x.session_id == current_session_id)
                .cloned();
            drop(binding);
            session
        };

        let Some(session) = session else {
            log::debug!("update_playlist: no session exists");
            return;
        };

        log::debug!("update_playlist: session={session:?}");

        for listener in &self.on_after_update_playlist_listeners {
            listener(&session).await;
        }
    }

    /// Applies a playback update to local players and session state.
    ///
    /// Updates the local session state and applies the changes to all matching players.
    /// Optionally triggers before/after event listeners based on `trigger_events`.
    ///
    /// # Errors
    ///
    /// * If fails to update playback
    ///
    /// # Examples
    ///
    /// ```ignore
    /// # use moosicbox_app_state::AppState;
    /// # use moosicbox_session::models::ApiUpdateSession;
    /// # async fn example(state: AppState, update: ApiUpdateSession) -> Result<(), Box<dyn std::error::Error>> {
    /// state.handle_playback_update(&update, true).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn handle_playback_update(
        &self,
        update: &ApiUpdateSession,
        trigger_events: bool,
    ) -> Result<(), AppStateError> {
        self.play_update(update, trigger_events, false).await
    }

    /// [`Self::handle_playback_update`], for an update that may be `applied` to its session
    /// already: doing that again could undo a later one.
    #[allow(clippy::cognitive_complexity)]
    async fn play_update(
        &self,
        update: &ApiUpdateSession,
        trigger_events: bool,
        applied: bool,
    ) -> Result<(), AppStateError> {
        log::debug!("handle_playback_update: {update:?}");

        if trigger_events {
            for listener in &self.on_before_handle_playback_update_listeners {
                listener(update).await;
            }
        }

        if !applied {
            self.apply_session_update(update).await;
        }

        let players = self
            .get_players(update.session_id, Some(&update.playback_target))
            .await;

        moosicbox_logging::debug_or_trace!(
            ("handle_playback_update: player count={}", players.len()),
            (
                "handle_playback_update: player count={} players={players:?}",
                players.len()
            )
        );

        for mut player in players {
            let update = self
                .get_session_playback_for_player(update.to_owned(), &player)
                .await;

            log::debug!("handle_playback_update: player={}", player.id);

            if let Some(quality) = update.quality {
                self.playback_quality.write().await.replace(quality);
            }
            if let Some(repeat) = update.repeat {
                player.set_repeat(repeat);
            }

            let updated = player
                .update_playback(
                    true,
                    update.play,
                    update.stop,
                    update.playing,
                    update.position,
                    update.seek,
                    update.volume,
                    update
                        .playlist
                        .map(|x| x.items.into_iter().map(Into::into).collect()),
                    update.quality,
                    update.media_quality,
                    Some(update.session_id),
                    Some(update.profile.clone()),
                    Some(update.playback_target.into()),
                    false,
                    Some(DEFAULT_PLAYBACK_RETRY_OPTIONS),
                )
                .await;
            if let Err(e) = updated {
                // Nobody waits for this: the listeners tell the user
                player.report_error(&e);
                return Err(e.into());
            }
        }

        if trigger_events {
            for listener in &self.on_after_handle_playback_update_listeners {
                listener(update).await;
            }
        }

        Ok(())
    }
}

/// What a message to the server changes about a session, if anything.
fn own_update(message: InboundPayload) -> Option<ApiUpdateSession> {
    match message {
        InboundPayload::UpdateSession(payload) => Some(payload.payload.into()),
        InboundPayload::SetSeek(payload) => Some(seek_update(payload.payload)),
        _ => None,
    }
}

/// `message` as it is sent, with what the queue may do to it.
fn outgoing(message: &InboundPayload) -> OutgoingMessage {
    let json = serde_json::to_value(message).unwrap();
    let outgoing = OutgoingMessage::new(json.to_string());
    match message {
        // Everything it has is what it sets, but for where it does
        InboundPayload::UpdateSession(update) => {
            let update = &update.payload;
            let fields = json["payload"].as_object().map(|payload| {
                payload
                    .iter()
                    .filter(|(name, value)| {
                        !value.is_null()
                            && !["sessionId", "profile", "playbackTarget"].contains(&name.as_str())
                    })
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>()
            });
            outgoing.setting(
                format!(
                    "{message} {} {} {:?}",
                    update.session_id, update.profile, update.playback_target
                ),
                fields.unwrap_or_default(),
            )
        }
        InboundPayload::SetSeek(seek) => {
            let seek = &seek.payload;
            outgoing.setting(
                format!(
                    "{message} {} {} {:?}",
                    seek.session_id, seek.profile, seek.playback_target
                ),
                [],
            )
        }
        // Asking once is enough, and a new connection asks by itself
        InboundPayload::Ping(_)
        | InboundPayload::GetConnectionId(_)
        | InboundPayload::GetSessions(_) => outgoing.setting(message.to_string(), []).once(),
        // Someone who asks again while it waits is impatient, and wants no second one
        InboundPayload::CreateSession(_) | InboundPayload::CreateAudioZone(_) => {
            outgoing.setting(json.to_string(), []).once()
        }
        InboundPayload::DeleteSession(_)
        | InboundPayload::RegisterConnection(_)
        | InboundPayload::RegisterPlayers(_) => outgoing,
    }
}

/// The session update that `seek` is.
fn seek_update(seek: SetSeek) -> ApiUpdateSession {
    ApiUpdateSession {
        session_id: seek.session_id,
        profile: seek.profile,
        playback_target: seek.playback_target,
        #[allow(clippy::cast_precision_loss)]
        seek: Some(seek.seek as f64),
        ..ApiUpdateSession::default()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    };

    use moosicbox_auth_models::DeviceRights;
    use moosicbox_session::models::{
        ApiPlaybackTarget, ApiSessionPlaylist, ApiUpdateSessionPlaylist, CreateSession,
        CreateSessionPlaylist, UpdateSession,
    };
    use moosicbox_ws::models::{CreateSessionPayload, UpdateSessionPayload};

    use super::*;

    fn create_test_session(session_id: u64, name: &str) -> ApiSession {
        ApiSession {
            session_id,
            name: name.to_string(),
            active: true,
            playing: false,
            position: None,
            seek: None,
            volume: Some(0.5),
            playback_target: None,
            playlist: ApiSessionPlaylist {
                session_playlist_id: 1,
                items: vec![],
            },
            repeat: moosicbox_session::models::RepeatMode::Off,
            shuffle: moosicbox_session::models::Shuffle::Off,
            media_quality: moosicbox_music_api::models::MediaQualityRequest::default(),
            schedules: vec![],
            schedule_runs: vec![],
        }
    }

    fn create_update(session_id: u64) -> ApiUpdateSession {
        ApiUpdateSession {
            session_id,
            profile: "test".to_string(),
            playback_target: ApiPlaybackTarget::default(),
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
        }
    }

    // Tests for queue_ws_message

    fn update(set: impl FnOnce(&mut UpdateSession)) -> InboundPayload {
        let mut payload = UpdateSession {
            session_id: 1,
            profile: "test".to_string(),
            ..UpdateSession::default()
        };
        set(&mut payload);
        InboundPayload::UpdateSession(UpdateSessionPayload { payload })
    }

    #[test_log::test(switchy_async::test)]
    async fn test_a_command_that_waited_too_long_is_given_up_and_the_user_told() {
        let told = Arc::new(AtomicU32::new(0));
        let state = crate::AppState::new().with_on_commands_not_sent_listener({
            let told = told.clone();
            move || {
                let told = told.clone();
                async move {
                    told.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        *state.ws_outbox.write().await = Outbox::with_max_age(std::time::Duration::ZERO);

        state
            .queue_ws_message(update(|x| x.seek = Some(1.0)), false)
            .await
            .unwrap();
        assert!(!state.ws_outbox.read().await.is_empty());

        switchy_async::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert_eq!(told.load(Ordering::SeqCst), 1);
        assert!(state.ws_outbox.read().await.is_empty());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_rights_are_asked_for_again_while_connected() {
        let level = Arc::new(std::sync::Mutex::new(DeviceRights::ListenOnly));
        let state = crate::AppState::new();
        *state.profile.write().await = Some("master".to_string());
        *state.api_url.write().await = Some(crate::tests::rights_server(&level));
        let token = CancellationToken::new();
        state.keep_checking_rights(token.clone(), state.connection_generation());

        for rights in [DeviceRights::ListenOnly, DeviceRights::Player] {
            *level.lock().unwrap() = rights;
            for _ in 0..500 {
                if state.rights() == rights {
                    break;
                }
                switchy_async::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert_eq!(state.rights(), rights);
        }
        token.cancel();
    }

    #[test_log::test(switchy_async::test)]
    async fn test_a_command_shows_in_its_session_at_once_even_when_players_are_slow() {
        let state =
            crate::AppState::new().with_on_before_handle_playback_update_listener(|_| async {
                switchy_async::time::sleep(std::time::Duration::from_millis(100)).await;
            });
        *state.current_sessions.write().await = vec![create_test_session(1, "Session")];

        for position in 1..=3 {
            state
                .queue_ws_message(update(|x| x.position = Some(position)), true)
                .await
                .unwrap();
            let sessions = state.current_sessions.read().await.clone();
            assert_eq!(sessions[0].position, Some(position));
        }

        // The players catching up must not bring back what was before
        for _ in 0..40 {
            switchy_async::time::sleep(std::time::Duration::from_millis(10)).await;
            let sessions = state.current_sessions.read().await.clone();
            assert_eq!(sessions[0].position, Some(3));
        }
    }

    type Set = fn(&mut UpdateSession);

    #[test_log::test(switchy_async::test)]
    async fn test_starting_and_stopping_a_session_shows_whether_it_plays() {
        let state = crate::AppState::new();
        *state.current_sessions.write().await = vec![create_test_session(1, "Session")];

        let changes: [(Set, bool); 5] = [
            (|x| x.play = Some(true), true),
            (|x| x.stop = Some(true), false),
            (|x| x.playing = Some(true), true),
            (|x| x.position = Some(1), true),
            (|x| x.playing = Some(false), false),
        ];
        for (set, playing) in changes {
            state.queue_ws_message(update(set), true).await.unwrap();
            let sessions = state.current_sessions.read().await.clone();
            assert_eq!(sessions[0].playing, playing);
        }
    }

    #[test_log::test]
    fn test_only_one_of_the_same_new_sessions_waits() {
        let create = |name: &str| {
            InboundPayload::CreateSession(CreateSessionPayload {
                payload: CreateSession {
                    name: name.to_string(),
                    audio_zone_id: None,
                    playlist: CreateSessionPlaylist::default(),
                    ..CreateSession::default()
                },
            })
        };
        let outbox = Outbox::with_max_age(std::time::Duration::ZERO);
        for name in ["New Session", "New Session", "Other", "New Session"] {
            outbox.push(outgoing(&create(name)).command()).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(5));

        assert_eq!(outbox.drop_old(), (2, false));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_commands_for_another_home_behind_the_same_tunnel_are_forgotten() {
        let state = crate::AppState::new();
        let home = |client_id: &str| {
            crate::ConnectionConfig::new("https://tunnel.example", "master", "device")
                .unwrap()
                .with_credentials(Some(client_id.to_string()), None, None)
        };
        state.enter_connection_scope(&home("a")).await;
        state
            .queue_ws_message(update(|x| x.playing = Some(false)), false)
            .await
            .unwrap();
        state.enter_connection_scope(&home("a")).await;
        assert!(!state.ws_outbox.read().await.is_empty());

        state.enter_connection_scope(&home("b")).await;
        assert!(state.ws_outbox.read().await.is_empty());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_commands_for_a_server_the_app_left_are_forgotten() {
        let state = crate::AppState::new();
        state
            .queue_ws_message(update(|x| x.playing = Some(false)), false)
            .await
            .unwrap();
        let outbox = state.ws_outbox.read().await.clone();

        state.disconnect().await.unwrap();

        assert!(outbox.is_empty());
        assert_eq!(outbox.drop_old(), (0, false));
    }

    // Tests for update_playlist

    #[test_log::test(switchy_async::test)]
    async fn test_update_playlist_calls_before_listeners_even_without_session_id() {
        let before_count = Arc::new(AtomicU32::new(0));
        let before_count_clone = before_count.clone();

        let state = crate::AppState::new().with_on_before_update_playlist_listener(move || {
            let count = before_count_clone.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
            }
        });

        // No session ID is set, but before listener should still be called
        state.update_playlist().await;

        assert_eq!(before_count.load(Ordering::SeqCst), 1);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_update_playlist_does_not_call_after_listeners_without_session_id() {
        let after_count = Arc::new(AtomicU32::new(0));
        let after_count_clone = after_count.clone();

        let state =
            crate::AppState::new().with_on_after_update_playlist_listener(move |_session| {
                let count = after_count_clone.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                }
            });

        // No session ID is set
        state.update_playlist().await;

        // After listener should NOT be called when no session ID
        assert_eq!(after_count.load(Ordering::SeqCst), 0);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_update_playlist_does_not_call_after_listeners_when_session_not_found() {
        let after_count = Arc::new(AtomicU32::new(0));
        let after_count_clone = after_count.clone();

        let state =
            crate::AppState::new().with_on_after_update_playlist_listener(move |_session| {
                let count = after_count_clone.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                }
            });

        // Set session ID but don't add any sessions
        *state.current_session_id.write().await = Some(999);

        state.update_playlist().await;

        // After listener should NOT be called when session not found
        assert_eq!(after_count.load(Ordering::SeqCst), 0);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_update_playlist_calls_after_listeners_when_session_exists() {
        let before_count = Arc::new(AtomicU32::new(0));
        let before_count_clone = before_count.clone();
        let after_count = Arc::new(AtomicU32::new(0));
        let after_count_clone = after_count.clone();
        let received_session_id = Arc::new(AtomicU32::new(0));
        let received_session_id_clone = received_session_id.clone();

        let state = crate::AppState::new()
            .with_on_before_update_playlist_listener(move || {
                let count = before_count_clone.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                }
            })
            .with_on_after_update_playlist_listener(move |session| {
                let count = after_count_clone.clone();
                let session_id_store = received_session_id_clone.clone();
                let session_id = session.session_id;
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    #[allow(clippy::cast_possible_truncation)]
                    session_id_store.store(session_id as u32, Ordering::SeqCst);
                }
            });

        // Add a session and set it as current
        let session = create_test_session(42, "Test Session");
        *state.current_sessions.write().await = vec![session];
        *state.current_session_id.write().await = Some(42);

        state.update_playlist().await;

        // Both listeners should be called
        assert_eq!(before_count.load(Ordering::SeqCst), 1);
        assert_eq!(after_count.load(Ordering::SeqCst), 1);
        // And should receive the correct session
        assert_eq!(received_session_id.load(Ordering::SeqCst), 42);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_update_playlist_finds_correct_session_among_multiple() {
        let received_session_name = Arc::new(std::sync::RwLock::new(String::new()));
        let received_session_name_clone = received_session_name.clone();

        let state = crate::AppState::new().with_on_after_update_playlist_listener(move |session| {
            let name_store = received_session_name_clone.clone();
            let name = session.name;
            async move {
                *name_store.write().unwrap() = name;
            }
        });

        // Add multiple sessions
        let session1 = create_test_session(1, "First");
        let session2 = create_test_session(2, "Target");
        let session3 = create_test_session(3, "Third");
        *state.current_sessions.write().await = vec![session1, session2, session3];
        *state.current_session_id.write().await = Some(2);

        state.update_playlist().await;

        // Should receive the correct session
        assert_eq!(*received_session_name.read().unwrap(), "Target");
    }

    // Tests for apply_session_update

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_does_nothing_when_session_not_found() {
        let state = crate::AppState::new();

        // Add a session with ID 1
        let session = create_test_session(1, "Session 1");
        *state.current_sessions.write().await = vec![session];

        // Try to update session with ID 999 (doesn't exist)
        let update = create_update(999);
        state.apply_session_update(&update).await;

        // Session 1 should remain unchanged
        let sessions = state.current_sessions.read().await;
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, 1);
        assert_eq!(sessions[0].name, "Session 1");
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_updates_seek() {
        let state = crate::AppState::new();

        let session = create_test_session(1, "Test Session");
        *state.current_sessions.write().await = vec![session];

        let mut update = create_update(1);
        update.seek = Some(42.5);
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        assert_eq!(sessions[0].seek, Some(42.5));
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_tracks_buffering_until_paused() {
        let state = crate::AppState::new();
        *state.current_sessions.write().await = vec![create_test_session(1, "Test Session")];
        let buffering = || async { state.buffering_sessions.read().await.contains(&1) };

        let mut update = create_update(1);
        update.buffering = Some(true);
        state.apply_session_update(&update).await;
        assert!(buffering().await);

        // Other updates leave it as it is
        let mut update = create_update(1);
        update.seek = Some(1.0);
        state.apply_session_update(&update).await;
        assert!(buffering().await);

        // A paused session isn't waiting for audio
        let mut update = create_update(1);
        update.playing = Some(false);
        state.apply_session_update(&update).await;
        assert!(!buffering().await);

        let mut update = create_update(1);
        update.buffering = Some(true);
        state.apply_session_update(&update).await;
        let mut update = create_update(1);
        update.buffering = Some(false);
        state.apply_session_update(&update).await;
        assert!(!buffering().await);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_updates_name() {
        let state = crate::AppState::new();

        let session = create_test_session(1, "Original Name");
        *state.current_sessions.write().await = vec![session];

        let mut update = create_update(1);
        update.name = Some("New Name".to_string());
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        assert_eq!(sessions[0].name, "New Name");
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_updates_active() {
        let state = crate::AppState::new();

        let mut session = create_test_session(1, "Test Session");
        session.active = true;
        *state.current_sessions.write().await = vec![session];

        let mut update = create_update(1);
        update.active = Some(false);
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        assert!(!sessions[0].active);
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_updates_playing() {
        let state = crate::AppState::new();

        let mut session = create_test_session(1, "Test Session");
        session.playing = false;
        *state.current_sessions.write().await = vec![session];

        let mut update = create_update(1);
        update.playing = Some(true);
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        assert!(sessions[0].playing);
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_updates_volume() {
        let state = crate::AppState::new();

        let session = create_test_session(1, "Test Session");
        *state.current_sessions.write().await = vec![session];

        let mut update = create_update(1);
        update.volume = Some(0.8);
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        assert_eq!(sessions[0].volume, Some(0.8));
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_updates_position() {
        let state = crate::AppState::new();

        let session = create_test_session(1, "Test Session");
        *state.current_sessions.write().await = vec![session];

        let mut update = create_update(1);
        update.position = Some(5);
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        assert_eq!(sessions[0].position, Some(5));
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_updates_playlist_tracks() {
        let state = crate::AppState::new();

        let session = create_test_session(1, "Test Session");
        *state.current_sessions.write().await = vec![session];

        let mut update = create_update(1);
        let track = moosicbox_music_models::api::ApiTrack::default();
        update.playlist = Some(ApiUpdateSessionPlaylist {
            session_playlist_id: 1,
            items: vec![track.clone().into()],
        });
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        assert_eq!(sessions[0].playlist.items.len(), 1);
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_does_not_update_unset_fields() {
        let state = crate::AppState::new();

        let mut session = create_test_session(1, "Original");
        session.seek = Some(10.0);
        session.volume = Some(0.5);
        session.position = Some(3);
        session.active = true;
        session.playing = true;
        *state.current_sessions.write().await = vec![session];

        // Update with only name set, others None
        let mut update = create_update(1);
        update.name = Some("Updated Name".to_string());
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        // Name should be updated
        assert_eq!(sessions[0].name, "Updated Name");
        // Other fields should remain unchanged
        assert_eq!(sessions[0].seek, Some(10.0));
        assert_eq!(sessions[0].volume, Some(0.5));
        assert_eq!(sessions[0].position, Some(3));
        assert!(sessions[0].active);
        assert!(sessions[0].playing);
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_updates_playback_target() {
        let state = crate::AppState::new();
        *state.current_sessions.write().await = vec![create_test_session(1, "Test")];

        let mut update = create_update(1);
        update.playback_target = ApiPlaybackTarget::AudioZone { audio_zone_id: 7 };
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        assert_eq!(
            sessions[0].playback_target,
            Some(moosicbox_session::models::PlaybackTarget::AudioZone { audio_zone_id: 7 })
        );
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_multiple_fields_at_once() {
        let state = crate::AppState::new();

        let session = create_test_session(1, "Original");
        *state.current_sessions.write().await = vec![session];

        let mut update = create_update(1);
        update.name = Some("New Name".to_string());
        update.seek = Some(25.0);
        update.volume = Some(0.9);
        update.playing = Some(true);
        update.active = Some(false);
        update.position = Some(7);
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        assert_eq!(sessions[0].name, "New Name");
        assert_eq!(sessions[0].seek, Some(25.0));
        assert_eq!(sessions[0].volume, Some(0.9));
        assert!(sessions[0].playing);
        assert!(!sessions[0].active);
        assert_eq!(sessions[0].position, Some(7));
        drop(sessions);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_apply_session_update_updates_correct_session_among_multiple() {
        let state = crate::AppState::new();

        let session1 = create_test_session(1, "Session 1");
        let session2 = create_test_session(2, "Session 2");
        let session3 = create_test_session(3, "Session 3");
        *state.current_sessions.write().await = vec![session1, session2, session3];

        // Update session 2 only
        let mut update = create_update(2);
        update.name = Some("Updated Session 2".to_string());
        update.volume = Some(0.3);
        state.apply_session_update(&update).await;

        let sessions = state.current_sessions.read().await;
        // Session 1 unchanged
        assert_eq!(sessions[0].name, "Session 1");
        assert_eq!(sessions[0].volume, Some(0.5));
        // Session 2 updated
        assert_eq!(sessions[1].name, "Updated Session 2");
        assert_eq!(sessions[1].volume, Some(0.3));
        // Session 3 unchanged
        assert_eq!(sessions[2].name, "Session 3");
        assert_eq!(sessions[2].volume, Some(0.5));
        drop(sessions);
    }
}
