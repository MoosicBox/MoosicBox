//! Persistent storage functionality for `MoosicBox` application state.
//!
//! This module provides persistence capabilities using `SQLite` as the backing store,
//! allowing application state to be saved and restored across application restarts.
//!
//! # Features
//!
//! * File-based or in-memory `SQLite` storage
//! * Connection management (add, update, delete, list)
//! * Connection name and ID persistence
//! * Default download location storage
//!
//! # Example
//!
//! ```no_run
//! # use moosicbox_app_state::AppState;
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Create state with file-based persistence
//! let state = AppState::new()
//!     .with_persistence("/path/to/state.db")
//!     .await?;
//!
//! // Or use in-memory persistence for testing
//! let test_state = AppState::new()
//!     .with_persistence_in_memory()
//!     .await?;
//! # Ok(())
//! # }
//! ```

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, PoisonError},
};

use hyperchad::state::{StatePersistence as _, sqlite::SqlitePersistence};
use moosicbox_app_models::Connection;
use strum::{AsRefStr, EnumString};

use moosicbox_music_models::PlaybackQuality;

use crate::{
    AppState, AppStateError, BUILT_IN_SERVER_NAME, ConnectionConfig, ConnectionStatus,
    DEFAULT_PROFILE, PlaybackTarget, ServerSelection,
};

/// The name earlier versions registered an app with a built-in server as,
/// whatever its own name was.
const LEGACY_BUNDLED_DEVICE_NAME: &str = "Bundled server";

/// Keys used for persisting application state to storage.
///
/// These keys are used to store and retrieve various pieces of state
/// from the persistence layer (`SQLite` database).
#[derive(Debug, Clone, Copy, EnumString, AsRefStr)]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum PersistenceKey {
    /// Unique identifier for the current connection
    ConnectionId,
    /// The name this device registers with servers as, from before it had
    /// its own key. Selecting a connection used to save over it.
    ConnectionName,
    /// The name this device registers with servers as
    DeviceName,
    /// The selected connection's details, saved with the selection. Earlier
    /// versions saved only this.
    Connection,
    /// Which server the app connects to: a [`ServerSelection`]
    ServerSelection,
    /// List of all saved connections
    Connections,
    /// Default location for downloaded files
    DefaultDownloadLocation,
    /// The zone or output that playback is sent to, from before targets
    /// were remembered per server
    PlaybackTarget,
    /// The zone or output that playback is sent to on each server, by
    /// [`ConnectionConfig::server_scope`]
    PlaybackTargets,
    /// The audio format playback is transcoded to
    PlaybackQuality,
    /// Whether closing the window keeps the app running in the tray
    CloseToTray,
    /// Whether every audio output is registered, including aliases
    ShowAllAudioOutputs,
    /// This app's sign-in to each server it paired with, by server address
    DeviceCredentials,
    /// Whether related videos play when the queue ends on a video
    AutoplayRelated,
    /// Whether the sidebar is collapsed to a rail of icons
    SidebarCollapsed,
    /// The side the navigation opens from on narrow screens
    NavigationSide,
}

impl From<PersistenceKey> for String {
    fn from(value: PersistenceKey) -> Self {
        value.to_string()
    }
}

impl std::fmt::Display for PersistenceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_ref().fmt(f)
    }
}

impl AppState {
    /// Initializes persistence with a file-based `SQLite` database at the specified location.
    ///
    /// This method sets up the persistence layer and loads any previously saved state.
    /// Use this when you need persistent storage across application restarts.
    ///
    /// # Errors
    ///
    /// * If the persistence fails to initialize
    pub async fn set_persistence(
        &mut self,
        location: impl AsRef<Path>,
    ) -> Result<&mut Self, AppStateError> {
        *self.persistence.write().await = Some(Arc::new(SqlitePersistence::new(location).await?));
        self.init_persistence().await?;
        Ok(self)
    }

    /// Builder method to initialize persistence with a file-based `SQLite` database.
    ///
    /// Consumes self and returns the configured instance. Equivalent to `set_persistence`
    /// but designed for method chaining during initialization.
    ///
    /// # Errors
    ///
    /// * If the persistence fails to initialize
    pub async fn with_persistence(
        mut self,
        location: impl AsRef<Path>,
    ) -> Result<Self, AppStateError> {
        self.set_persistence(location).await?;
        Ok(self)
    }

    /// Initializes persistence with an in-memory `SQLite` database.
    ///
    /// State will be lost when the application terminates. Useful for testing
    /// or when persistent storage is not needed.
    ///
    /// # Errors
    ///
    /// * If the persistence fails to initialize
    pub async fn set_persistence_in_memory(&mut self) -> Result<&mut Self, AppStateError> {
        *self.persistence.write().await = Some(Arc::new(SqlitePersistence::new_in_memory().await?));
        self.init_persistence().await?;
        Ok(self)
    }

    /// Builder method to initialize persistence with an in-memory `SQLite` database.
    ///
    /// Consumes self and returns the configured instance. Equivalent to `set_persistence_in_memory`
    /// but designed for method chaining during initialization.
    ///
    /// # Errors
    ///
    /// * If the persistence fails to initialize
    pub async fn with_persistence_in_memory(mut self) -> Result<Self, AppStateError> {
        self.set_persistence_in_memory().await?;
        Ok(self)
    }

    /// Gets the persistence layer instance.
    ///
    /// Returns a reference to the `SQLite` persistence layer for direct access
    /// to persistence operations.
    ///
    /// # Panics
    ///
    /// * If the persistence is not set
    #[must_use]
    pub async fn persistence(&self) -> Arc<SqlitePersistence> {
        self.persistence.read().await.clone().unwrap()
    }

    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
    /// Loads the persisted settings that live in memory while the app runs.
    pub(crate) async fn init_persistence(&self) -> Result<(), AppStateError> {
        let persistence = self.persistence().await;

        let default_download_location: Option<String> = persistence
            .get(PersistenceKey::DefaultDownloadLocation)
            .await?;
        let playback_target: Option<PlaybackTarget> =
            persistence.get(PersistenceKey::PlaybackTarget).await?;
        let playback_quality: Option<PlaybackQuality> =
            persistence.get(PersistenceKey::PlaybackQuality).await?;

        let show_all_audio_outputs: Option<bool> =
            persistence.get(PersistenceKey::ShowAllAudioOutputs).await?;
        moosicbox_audio_output::set_show_all_outputs(show_all_audio_outputs.unwrap_or(false));

        *self.default_download_location.write().unwrap() = default_download_location;
        *self.current_playback_target.write().await = playback_target;
        *self.playback_quality.write().await = playback_quality;

        Ok(())
    }

    /// Tells the state the app runs a server of its own at `endpoint`.
    ///
    /// The built-in server is then a connection the app can select (see
    /// [`ServerSelection::BuiltIn`]), and the one it uses until another is
    /// selected. Its address can change from run to run, so nothing about it
    /// is remembered by address.
    pub fn set_built_in_endpoint(&self, endpoint: impl Into<String>) {
        *self
            .built_in_endpoint
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(endpoint.into());
    }

    /// The address of the server built into the app, when it has one.
    #[must_use]
    pub fn built_in_endpoint(&self) -> Option<String> {
        self.built_in_endpoint
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The server built into the app as a connection, when it has one. It's
    /// named [`BUILT_IN_SERVER_NAME`] and uses the default profile.
    #[must_use]
    pub fn built_in_connection(&self) -> Option<Connection> {
        self.built_in_endpoint().map(|api_url| Connection {
            name: BUILT_IN_SERVER_NAME.to_string(),
            api_url,
            profile: None,
            token: None,
        })
    }

    /// Activates the selected server (see [`Self::get_server_selection`])
    /// with a complete runtime context, using the connection's own profile,
    /// else `default_profile`. With nothing selected, it disconnects.
    ///
    /// The endpoint, profile, device name, and stable connection identifier
    /// are applied in one state update so connection-dependent services
    /// cannot observe a partially initialized context. When the selected
    /// connection is already active, nothing restarts.
    ///
    /// A selection that can't form a connection (one without a valid address,
    /// say) stays selected and fails the connection, so the app can say
    /// which server it can't use rather than failing to start.
    ///
    /// # Errors
    ///
    /// * If the persistence layer cannot load the selection or identity
    /// * If activating the connection state fails
    pub async fn activate_persisted_connection(
        &self,
        default_profile: impl Into<String>,
    ) -> Result<(), AppStateError> {
        let Some(selection) = self.get_server_selection().await? else {
            self.disconnect().await?;
            return Ok(());
        };

        match self.server_config(&selection, default_profile.into()).await {
            Ok(config) => {
                let unchanged = self.active_server.read().await.as_ref() == Some(&selection)
                    && self.connection_config.read().await.as_ref() == Some(&config);
                if unchanged {
                    return Ok(());
                }
                self.activate_server(selection, config).await
            }
            Err(AppStateError::InvalidConnectionConfiguration(reason)) => {
                log::warn!("Can't connect to the selected server {selection:?}: {reason}");
                self.disconnect().await?;
                *self.active_server.write().await = Some(selection);
                self.set_connection_status(ConnectionStatus::Failed {
                    message: format!("The connection can't be used: {reason}"),
                })
                .await;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Selects and immediately activates a remote connection.
    ///
    /// The connection is checked before it's remembered, so one that can't
    /// connect never replaces the selection. Persistence remains the owner
    /// of the user's backend selection while the runtime lifecycle receives
    /// one complete validated configuration. The connection's own profile
    /// is used, else `default_profile`.
    ///
    /// # Errors
    ///
    /// * If the connection identity cannot be loaded or created
    /// * If the connection cannot form a valid runtime configuration
    /// * If persistence cannot save the selected connection
    /// * If activation fails
    pub async fn select_connection(
        &self,
        connection: impl AsRef<Connection>,
        default_profile: impl Into<String>,
    ) -> Result<(), AppStateError> {
        let connection = connection.as_ref();
        let config = self
            .connection_config_for(connection, false, default_profile.into())
            .await?;
        self.save_named_selection(connection).await?;
        self.activate_server(ServerSelection::Named(connection.name.clone()), config)
            .await
    }

    /// Selects and immediately activates `selection`: the server built into
    /// the app, or a saved connection.
    ///
    /// The selection is checked before it's remembered, so one that can't
    /// connect never replaces it. The connection's own profile is used, else
    /// `default_profile`.
    ///
    /// # Errors
    ///
    /// * [`AppStateError::InvalidConnectionConfiguration`] if the app has no
    ///   built-in server, or no saved connection by that name, or it can't
    ///   form a valid runtime configuration
    /// * If the persistence fails
    /// * If activation fails
    pub async fn select_server(
        &self,
        selection: &ServerSelection,
        default_profile: impl Into<String>,
    ) -> Result<(), AppStateError> {
        let connection = self.server_connection(selection).await?.ok_or(
            AppStateError::InvalidConnectionConfiguration("no such server to connect to"),
        )?;
        let built_in = matches!(selection, ServerSelection::BuiltIn);
        let config = self
            .connection_config_for(&connection, built_in, default_profile.into())
            .await?;
        if built_in {
            let persistence = self.persistence().await;
            persistence
                .set(PersistenceKey::ServerSelection, &ServerSelection::BuiltIn)
                .await?;
            persistence.remove(PersistenceKey::Connection).await?;
        } else {
            self.save_named_selection(&connection).await?;
        }
        self.activate_server(selection.clone(), config).await
    }

    /// Reconnects to the selected server, picking up any change to it.
    ///
    /// # Errors
    ///
    /// * [`AppStateError::InvalidConnectionConfiguration`] if nothing is
    ///   selected, or the selection can't form a valid runtime configuration
    /// * If the persistence fails
    /// * If activation fails
    pub async fn reconnect(&self, default_profile: impl Into<String>) -> Result<(), AppStateError> {
        let selection = self.get_server_selection().await?.ok_or(
            AppStateError::InvalidConnectionConfiguration("no server to reconnect to"),
        )?;
        self.select_server(&selection, default_profile).await
    }

    /// Activates `config`, the connection to `selection`, and keeps its
    /// sign-in fresh.
    async fn activate_server(
        &self,
        selection: ServerSelection,
        config: ConnectionConfig,
    ) -> Result<(), AppStateError> {
        *self.active_server.write().await = Some(selection);
        self.activate_connection(config).await?;
        self.spawn_token_refresher(self.connection_generation())
            .await;
        Ok(())
    }

    /// The runtime configuration to connect to `selection` with.
    ///
    /// # Errors
    ///
    /// * [`AppStateError::InvalidConnectionConfiguration`] if there's no such
    ///   server, or it can't form a valid runtime configuration
    /// * If the persistence fails
    async fn server_config(
        &self,
        selection: &ServerSelection,
        default_profile: String,
    ) -> Result<ConnectionConfig, AppStateError> {
        let connection = self.server_connection(selection).await?.ok_or(
            AppStateError::InvalidConnectionConfiguration("no such server to connect to"),
        )?;
        self.connection_config_for(
            &connection,
            matches!(selection, ServerSelection::BuiltIn),
            default_profile,
        )
        .await
    }

    /// The runtime configuration to connect to `connection` with, as this
    /// device. It's checked before the server is asked for a sign-in.
    ///
    /// # Errors
    ///
    /// * [`AppStateError::InvalidConnectionConfiguration`] if the connection
    ///   can't form a valid runtime configuration
    /// * If the persistence fails
    async fn connection_config_for(
        &self,
        connection: &Connection,
        built_in: bool,
        default_profile: String,
    ) -> Result<ConnectionConfig, AppStateError> {
        let profile = connection.profile.clone().unwrap_or(default_profile);
        let connection_id = self.get_or_init_connection_id().await?;
        let config = ConnectionConfig::new(connection.api_url.clone(), profile, connection_id)?;
        let config = if built_in { config.built_in() } else { config };
        let token = self.connection_access_token(connection).await;
        Ok(config
            .with_connection_name(Some(
                self.get_device_name()
                    .await?
                    .unwrap_or_else(default_device_name),
            ))
            .with_credentials(None, None, token))
    }

    /// Remembers `connection` as the selected server, with its details, so
    /// it can be connected to again even when it isn't saved.
    async fn save_named_selection(&self, connection: &Connection) -> Result<(), AppStateError> {
        let persistence = self.persistence().await;
        persistence
            .set(
                PersistenceKey::ServerSelection,
                &ServerSelection::Named(connection.name.clone()),
            )
            .await?;
        persistence
            .set(PersistenceKey::Connection, connection)
            .await?;
        Ok(())
    }

    /// Retrieves all saved connections from persistent storage.
    ///
    /// Returns an empty list if no connections have been saved. The built-in
    /// server isn't a saved connection (see [`Self::built_in_connection`]).
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn get_connections(&self) -> Result<Vec<Connection>, AppStateError> {
        let persistence = self.persistence().await;
        load_connections(&persistence).await
    }

    /// Which server the app is set to connect to.
    ///
    /// An app with a built-in server uses it until another is selected. A
    /// connection selected by an earlier version, which saved the whole
    /// connection, is selected by its name. Returns `None` when nothing is
    /// selected.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn get_server_selection(&self) -> Result<Option<ServerSelection>, AppStateError> {
        let persistence = self.persistence().await;
        let saved: Option<ServerSelection> =
            persistence.get(PersistenceKey::ServerSelection).await?;
        let saved = match saved {
            Some(selection) => Some(selection),
            None => persistence
                .get::<Connection>(PersistenceKey::Connection)
                .await?
                .map(|connection| ServerSelection::Named(connection.name)),
        };
        let built_in = self.built_in_endpoint().is_some();

        Ok(match saved {
            // A built-in server selected by a build that had one
            Some(ServerSelection::BuiltIn) if !built_in => None,
            None if built_in => Some(ServerSelection::BuiltIn),
            saved => saved,
        })
    }

    /// The connection `selection` stands for: the built-in server, or the
    /// saved connection by that name. Returns `None` when there's no such
    /// server.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn server_connection(
        &self,
        selection: &ServerSelection,
    ) -> Result<Option<Connection>, AppStateError> {
        let name = match selection {
            ServerSelection::BuiltIn => return Ok(self.built_in_connection()),
            ServerSelection::Named(name) => name,
        };
        let persistence = self.persistence().await;
        if let Some(connection) = load_connections(&persistence)
            .await?
            .into_iter()
            .find(|connection| &connection.name == name)
        {
            return Ok(Some(connection));
        }

        // A connection selected without being saved
        let selected: Option<Connection> = persistence.get(PersistenceKey::Connection).await?;
        Ok(selected.filter(|connection| &connection.name == name))
    }

    /// The connection the app is set to connect to (see
    /// [`Self::get_server_selection`]), which may be the built-in server.
    ///
    /// Returns `None` when nothing is selected, or the selection is gone.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn get_selected_connection(&self) -> Result<Option<Connection>, AppStateError> {
        match self.get_server_selection().await? {
            Some(selection) => self.server_connection(&selection).await,
            None => Ok(None),
        }
    }

    /// The saved connection the app is set to connect to.
    ///
    /// Returns `None` when none is selected, including when the built-in
    /// server is.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn get_current_connection(&self) -> Result<Option<Connection>, AppStateError> {
        match self.get_server_selection().await? {
            Some(selection @ ServerSelection::Named(_)) => self.server_connection(&selection).await,
            Some(ServerSelection::BuiltIn) | None => Ok(None),
        }
    }

    /// The connection the app is using: the active one, named after the
    /// server it was selected as, else the selected one, when it couldn't be
    /// activated.
    ///
    /// Everything that shows or talks to "the server" uses this, so it's
    /// always the server the `WebSocket` and players use.
    ///
    /// Returns `None` when there's neither.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn get_active_connection(&self) -> Result<Option<Connection>, AppStateError> {
        let Some(config) = self.connection_config.read().await.clone() else {
            return self.get_selected_connection().await;
        };

        let active_server = self.active_server.read().await.clone();
        let name = match active_server {
            Some(ServerSelection::BuiltIn) => BUILT_IN_SERVER_NAME.to_string(),
            Some(ServerSelection::Named(name)) => name,
            None if config.is_built_in() => BUILT_IN_SERVER_NAME.to_string(),
            // Activated directly: named after the selection when that's
            // the same server
            None => self
                .get_selected_connection()
                .await?
                .filter(|selected| {
                    selected.api_url.trim_end_matches('/') == config.api_url.trim_end_matches('/')
                })
                .map_or_else(|| config.api_url.clone(), |selected| selected.name),
        };
        let token = self
            .api_token
            .read()
            .await
            .clone()
            .or_else(|| config.api_token.clone());

        Ok(Some(Connection {
            name,
            api_url: config.api_url.clone(),
            profile: Some(config.profile.clone()),
            token,
        }))
    }

    /// Saves the currently selected remote connection without changing runtime state.
    ///
    /// Use [`Self::select_connection`] when a user action must both persist and
    /// activate a remote connection.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn set_current_connection(
        &self,
        connection: impl AsRef<Connection>,
    ) -> Result<(), AppStateError> {
        self.save_named_selection(connection.as_ref()).await
    }

    /// Forgets which saved connection is selected, leaving the built-in
    /// server selected when the app has one. The runtime state doesn't
    /// change.
    ///
    /// Returns the connection that was selected, or `None` if no saved one
    /// was.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn remove_current_connection(&self) -> Result<Option<Connection>, AppStateError> {
        let current = self.get_current_connection().await?;
        let persistence = self.persistence().await;
        persistence.remove(PersistenceKey::ServerSelection).await?;
        persistence.remove(PersistenceKey::Connection).await?;
        Ok(current)
    }

    /// The name this device registers with servers as.
    ///
    /// Returns `None` until a name is set. A name saved by an earlier
    /// version is used unless it's a connection's name, which that version
    /// saved over it when a connection was selected.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn get_device_name(&self) -> Result<Option<String>, AppStateError> {
        let persistence = self.persistence().await;
        if let Some(name) = persistence
            .get::<String>(PersistenceKey::DeviceName)
            .await?
        {
            return Ok(Some(name).filter(|name| !name.trim().is_empty()));
        }

        let Some(legacy) = persistence
            .get::<String>(PersistenceKey::ConnectionName)
            .await?
        else {
            return Ok(None);
        };
        let selected: Option<Connection> = persistence.get(PersistenceKey::Connection).await?;
        let connections = load_connections(&persistence).await?;
        let is_a_server = legacy.trim().is_empty()
            || legacy == LEGACY_BUNDLED_DEVICE_NAME
            || selected.is_some_and(|selected| selected.name == legacy)
            || connections
                .iter()
                .any(|connection| connection.name == legacy);
        Ok((!is_a_server).then_some(legacy))
    }

    /// Saves the name this device registers with servers as, used from the
    /// next time it connects. An empty name clears it.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn set_device_name(&self, name: impl Into<String>) -> Result<(), AppStateError> {
        let persistence = self.persistence().await;
        let name = name.into();
        persistence.set(PersistenceKey::DeviceName, &name).await?;
        Ok(())
    }

    /// Gets the connection ID from persistent storage, or creates a new one if it doesn't exist.
    ///
    /// The connection ID is a unique identifier for this application instance. If one
    /// doesn't exist in persistence, a new ID is generated and saved automatically.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn get_or_init_connection_id(&self) -> Result<String, AppStateError> {
        const KEY: PersistenceKey = PersistenceKey::ConnectionId;

        let persistence = self.persistence().await;

        Ok(if let Some(connection_id) = persistence.get(KEY).await? {
            connection_id
        } else {
            let connection_id = nanoid::nanoid!();

            persistence.set(KEY, &connection_id).await?;

            connection_id
        })
    }

    /// Whether `name` can't name a saved connection: it's another saved
    /// connection's, or the built-in server's.
    fn is_taken_name(&self, connections: &[Connection], name: &str) -> bool {
        (self.built_in_endpoint().is_some() && name == BUILT_IN_SERVER_NAME)
            || connections.iter().any(|x| x.name == name)
    }

    /// Adds a new connection to the list of saved connections.
    ///
    /// If nothing is selected (not even a built-in server), a connection
    /// with an address is selected. Returns the updated list of all
    /// connections.
    ///
    /// # Errors
    ///
    /// * [`AppStateError::DuplicateConnectionName`] if a connection with the same
    ///   name is already saved, or it's the built-in server's name
    /// * If the persistence fails
    pub async fn add_connection(
        &self,
        connection: impl Into<Connection>,
    ) -> Result<Vec<Connection>, AppStateError> {
        let persistence = self.persistence().await;
        let connection = connection.into();
        let mut connections = load_connections(&persistence).await?;

        if self.is_taken_name(&connections, &connection.name) {
            return Err(AppStateError::DuplicateConnectionName(connection.name));
        }

        // A connection without an address can't connect, so it waits until
        // it's saved with one (see `update_connection`)
        if self.get_selected_connection().await?.is_none() && !connection.api_url.trim().is_empty()
        {
            self.set_current_connection(connection.clone()).await?;
        }

        connections.push(connection);

        persistence
            .set(PersistenceKey::Connections, &connections)
            .await?;
        Ok(connections)
    }

    /// Deletes a connection from the list of saved connections by name.
    ///
    /// If the deleted connection was the selected one, the app switches to
    /// its built-in server when it has one, and otherwise disconnects.
    /// Returns the updated list of remaining connections.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    /// * If switching to the built-in server fails
    pub async fn delete_connection(&self, name: &str) -> Result<Vec<Connection>, AppStateError> {
        let persistence = self.persistence().await;
        let mut connections = load_connections(&persistence).await?;
        let was_selected = self
            .get_server_selection()
            .await?
            .is_some_and(|selection| selection.is_named(name));

        connections.retain(|x| x.name != name);
        persistence
            .set(PersistenceKey::Connections, &connections)
            .await?;

        if was_selected {
            self.remove_current_connection().await?;
            if self.built_in_endpoint().is_some() {
                self.select_server(&ServerSelection::BuiltIn, DEFAULT_PROFILE)
                    .await?;
            } else {
                self.disconnect().await?;
            }
        }

        Ok(connections)
    }

    /// Updates an existing connection in the list of saved connections.
    ///
    /// Finds the connection with the given name and replaces it with the new
    /// connection data. If the updated connection is the selected one,
    /// it reconnects with the new data; if no usable connection is selected
    /// and the updated one has an address, it's selected. Returns the updated list
    /// of all connections.
    ///
    /// # Errors
    ///
    /// * [`AppStateError::DuplicateConnectionName`] if the connection is renamed to
    ///   the name of another saved connection, or the built-in server's
    /// * If the persistence fails
    /// * If the connection is to be selected, but can't connect
    pub async fn update_connection(
        &self,
        name: &str,
        connection: impl Into<Connection>,
    ) -> Result<Vec<Connection>, AppStateError> {
        let connection = connection.into();

        let persistence = self.persistence().await;
        let mut connections = load_connections(&persistence).await?;

        if connection.name != name && self.is_taken_name(&connections, &connection.name) {
            return Err(AppStateError::DuplicateConnectionName(connection.name));
        }

        for existing in &mut connections {
            if existing.name == name {
                *existing = connection.clone();
                persistence
                    .set(PersistenceKey::Connections, &connections)
                    .await?;
                break;
            }
        }

        // Saving the selected connection reconnects with its new details, and
        // saving one with an address selects it when nothing usable is
        let replaces_current = self
            .get_server_selection()
            .await?
            .is_some_and(|selection| selection.is_named(name));
        let nothing_usable = self
            .get_selected_connection()
            .await?
            .is_none_or(|current| current.api_url.trim().is_empty());
        if replaces_current || (nothing_usable && !connection.api_url.trim().is_empty()) {
            self.select_connection(&connection, DEFAULT_PROFILE).await?;
        }

        Ok(connections)
    }

    /// Sets the zone or output that playback is sent to, and remembers it
    /// for the current server on future application starts.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn set_playback_target(
        &self,
        playback_target: Option<PlaybackTarget>,
    ) -> Result<(), AppStateError> {
        let scope = self.connection_scope.read().await.clone();
        if let Some(scope) = scope {
            self.remember_playback_target(&scope, playback_target.as_ref())
                .await?;
        } else {
            let persistence = self.persistence().await;
            if let Some(target) = &playback_target {
                persistence
                    .set(PersistenceKey::PlaybackTarget, target)
                    .await?;
            } else {
                persistence.remove(PersistenceKey::PlaybackTarget).await?;
            }
        }

        *self.current_playback_target.write().await = playback_target;

        Ok(())
    }

    /// Saves `playback_target` as the one to use on the server `scope`, or
    /// forgets that server's target when it's `None`. Does nothing without
    /// persistence.
    ///
    /// # Errors
    ///
    /// * If reading or writing the persisted targets fails
    pub(crate) async fn remember_playback_target(
        &self,
        scope: &str,
        playback_target: Option<&PlaybackTarget>,
    ) -> Result<(), AppStateError> {
        let Some(persistence) = self.persistence.read().await.clone() else {
            return Ok(());
        };
        let mut targets: BTreeMap<String, PlaybackTarget> = persistence
            .get(PersistenceKey::PlaybackTargets)
            .await?
            .unwrap_or_default();
        if let Some(target) = playback_target {
            targets.insert(scope.to_string(), target.clone());
        } else {
            targets.remove(scope);
        }
        persistence
            .set(PersistenceKey::PlaybackTargets, &targets)
            .await?;
        // The single target from before this belonged to a server too; once
        // any server has its own, it'd only be applied to the wrong one
        persistence.remove(PersistenceKey::PlaybackTarget).await?;
        Ok(())
    }

    /// The playback target remembered for the server `scope`, if any.
    ///
    /// # Errors
    ///
    /// * If reading the persisted targets fails
    pub(crate) async fn remembered_playback_target(
        &self,
        scope: &str,
    ) -> Result<Option<PlaybackTarget>, AppStateError> {
        let Some(persistence) = self.persistence.read().await.clone() else {
            return Ok(None);
        };
        let targets: Option<BTreeMap<String, PlaybackTarget>> =
            persistence.get(PersistenceKey::PlaybackTargets).await?;
        Ok(targets.and_then(|mut targets| targets.remove(scope)))
    }

    /// Whether closing the window keeps the app running in the system tray.
    ///
    /// # Errors
    ///
    /// * If reading the persisted setting fails
    pub async fn close_to_tray(&self) -> Result<bool, AppStateError> {
        let persistence = self.persistence().await;
        Ok(persistence
            .get(PersistenceKey::CloseToTray)
            .await?
            .unwrap_or(false))
    }

    /// Sets whether closing the window keeps the app running in the system
    /// tray, and remembers it for future application starts.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn set_close_to_tray(&self, close_to_tray: bool) -> Result<(), AppStateError> {
        let persistence = self.persistence().await;
        persistence
            .set(PersistenceKey::CloseToTray, &close_to_tray)
            .await?;
        Ok(())
    }

    /// Whether the sidebar is collapsed to a rail of icons.
    ///
    /// # Errors
    ///
    /// * If reading the persisted setting fails
    pub async fn sidebar_collapsed(&self) -> Result<bool, AppStateError> {
        let persistence = self.persistence().await;
        Ok(persistence
            .get(PersistenceKey::SidebarCollapsed)
            .await?
            .unwrap_or(false))
    }

    /// Remembers whether the sidebar is collapsed for future starts.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn set_sidebar_collapsed(&self, collapsed: bool) -> Result<(), AppStateError> {
        let persistence = self.persistence().await;
        persistence
            .set(PersistenceKey::SidebarCollapsed, &collapsed)
            .await?;
        Ok(())
    }

    /// The side the navigation opens from on narrow screens.
    ///
    /// # Errors
    ///
    /// * If reading the persisted setting fails
    pub async fn navigation_side(
        &self,
    ) -> Result<moosicbox_app_models::NavigationSide, AppStateError> {
        let persistence = self.persistence().await;
        Ok(persistence
            .get(PersistenceKey::NavigationSide)
            .await?
            .unwrap_or_default())
    }

    /// Remembers the side the navigation opens from on narrow screens.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn set_navigation_side(
        &self,
        side: moosicbox_app_models::NavigationSide,
    ) -> Result<(), AppStateError> {
        let persistence = self.persistence().await;
        persistence
            .set(PersistenceKey::NavigationSide, &side)
            .await?;
        Ok(())
    }

    /// Whether every audio output this computer lists is offered, including
    /// ALSA's plugin aliases, rather than the outputs people play to.
    ///
    /// # Errors
    ///
    /// * If reading the persisted setting fails
    pub async fn show_all_audio_outputs(&self) -> Result<bool, AppStateError> {
        let persistence = self.persistence().await;
        Ok(persistence
            .get(PersistenceKey::ShowAllAudioOutputs)
            .await?
            .unwrap_or(false))
    }

    /// Sets whether every audio output this computer lists is offered,
    /// remembers it, and registers the outputs again to match.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    /// * If scanning or registering the outputs fails
    pub async fn set_show_all_audio_outputs(&self, show_all: bool) -> Result<(), AppStateError> {
        let persistence = self.persistence().await;
        persistence
            .set(PersistenceKey::ShowAllAudioOutputs, &show_all)
            .await?;
        moosicbox_audio_output::set_show_all_outputs(show_all);
        self.rescan_outputs().await
    }

    /// Whether related videos play when the queue ends on a video. Off
    /// until it's turned on.
    ///
    /// # Errors
    ///
    /// * If reading the persisted setting fails
    pub async fn autoplay_related(&self) -> Result<bool, AppStateError> {
        let persistence = self.persistence().await;
        Ok(persistence
            .get(PersistenceKey::AutoplayRelated)
            .await?
            .unwrap_or(false))
    }

    /// Sets whether related videos play when the queue ends on a video,
    /// and remembers it.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn set_autoplay_related(&self, on: bool) -> Result<(), AppStateError> {
        let persistence = self.persistence().await;
        persistence
            .set(PersistenceKey::AutoplayRelated, &on)
            .await?;
        Ok(())
    }

    /// Forgets everything the app saved: its connections and settings. The
    /// settings it keeps in memory go back to their defaults. The app's
    /// identity (see [`Self::get_or_init_connection_id`]) is kept, so a server
    /// it connects to again still knows it.
    ///
    /// The active connection is left running; disconnect it as well to leave
    /// the app as it was on first run.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    /// * If registering this computer's audio outputs again fails
    ///
    /// # Panics
    ///
    /// * If the default download location's lock is poisoned
    pub async fn forget_saved_state(&self) -> Result<(), AppStateError> {
        let connection_id = self.get_or_init_connection_id().await?;
        let persistence = self.persistence().await;
        persistence.clear().await?;
        persistence
            .set(PersistenceKey::ConnectionId, &connection_id)
            .await?;

        *self.default_download_location.write().unwrap() = None;
        *self.current_playback_target.write().await = None;
        *self.playback_quality.write().await = None;
        if moosicbox_audio_output::show_all_outputs() {
            moosicbox_audio_output::set_show_all_outputs(false);
            self.rescan_outputs().await?;
        }

        Ok(())
    }

    pub(crate) async fn persist_playback_quality(
        &self,
        playback_quality: &PlaybackQuality,
    ) -> Result<(), AppStateError> {
        let persistence = self.persistence().await;
        persistence
            .set(PersistenceKey::PlaybackQuality, playback_quality)
            .await?;
        Ok(())
    }

    pub(crate) async fn persist_default_download_location(
        &self,
        path: impl AsRef<str>,
    ) -> Result<(), AppStateError> {
        let path = path.as_ref();
        let persistence = self.persistence().await;
        persistence
            .set(PersistenceKey::DefaultDownloadLocation, &path.to_string())
            .await?;
        Ok(())
    }
}

/// Reads the saved connections, repairing any that share a name.
///
/// Names identify connections, so duplicates (saved before names were
/// required to be unique) would make them ambiguous. Each later duplicate is
/// renamed with a numeric suffix, and the repaired list is saved.
async fn load_connections(
    persistence: &SqlitePersistence,
) -> Result<Vec<Connection>, AppStateError> {
    let mut connections: Vec<Connection> = persistence
        .get(PersistenceKey::Connections)
        .await?
        .unwrap_or_default();

    if dedupe_connection_names(&mut connections) {
        log::warn!("Renamed saved connections that shared a name");
        persistence
            .set(PersistenceKey::Connections, &connections)
            .await?;
    }

    Ok(connections)
}

/// Renames connections whose names are already taken by an earlier one, by
/// appending the first free numeric suffix (`"Name 2"`, `"Name 3"`, ...).
///
/// Returns whether any connection was renamed.
/// The name a device registers with servers as until one is set: its
/// hostname, where it has a telling one. A device always registers, as the
/// server only lets a registered device's outputs be played to.
fn default_device_name() -> String {
    hostname::get()
        .ok()
        .and_then(|name| name.into_string().ok())
        .filter(|name| !name.trim().is_empty() && name != "localhost")
        .unwrap_or_else(|| {
            if cfg!(target_os = "android") {
                "Android device".to_string()
            } else {
                "MoosicBox app".to_string()
            }
        })
}

fn dedupe_connection_names(connections: &mut [Connection]) -> bool {
    let mut taken: BTreeSet<String> = BTreeSet::new();
    let mut renamed = false;

    for i in 0..connections.len() {
        let name = &connections[i].name;
        if taken.insert(name.clone()) {
            continue;
        }

        let mut n = 2;
        let unique = loop {
            let candidate = format!("{name} {n}");
            if !taken.contains(&candidate) && connections.iter().all(|x| x.name != candidate) {
                break candidate;
            }
            n += 1;
        };
        taken.insert(unique.clone());
        connections[i].name = unique;
        renamed = true;
    }

    renamed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_connection_config_rejects_incomplete_values() {
        assert!(ConnectionConfig::new("", "master", "connection").is_err());
        assert!(ConnectionConfig::new("ftp://example.com", "master", "connection").is_err());
        assert!(ConnectionConfig::new("https://example.com", "", "connection").is_err());
        assert!(ConnectionConfig::new("https://example.com", "master", "").is_err());
    }

    #[test]
    fn test_connection_status_defaults_to_unconfigured() {
        assert_eq!(ConnectionStatus::default(), ConnectionStatus::Unconfigured);
    }

    #[test_log::test(switchy_async::test)]
    async fn unchanged_connection_does_not_restart_lifecycle() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        let config = ConnectionConfig::new("http://127.0.0.1:9", "master", "stable")
            .expect("Invalid connection");

        assert!(
            state
                .replace_connection_if_changed(config.clone())
                .await
                .expect("Failed to activate connection")
        );
        let generation = state.connection_generation();
        assert!(
            !state
                .replace_connection_if_changed(config)
                .await
                .expect("Failed to compare connection")
        );
        assert_eq!(state.connection_generation(), generation);
    }

    #[test_log::test(switchy_async::test)]
    async fn changed_credentials_replace_connection_atomically() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        let first = ConnectionConfig::new("http://127.0.0.1:9", "master", "stable")
            .expect("Invalid connection")
            .with_credentials(Some("client".to_string()), None, None);
        let replacement = first.clone().with_credentials(
            Some("client".to_string()),
            Some("signature".to_string()),
            None,
        );

        state
            .replace_connection(first)
            .await
            .expect("Failed to activate connection");
        let generation = state.connection_generation();
        assert!(
            state
                .replace_connection_if_changed(replacement.clone())
                .await
                .expect("Failed to replace credentials")
        );
        assert!(state.connection_generation() > generation);
        assert_eq!(
            state.connection_config.read().await.as_ref(),
            Some(&replacement)
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn switching_while_retrying_invalidates_the_retry_generation() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        let first = ConnectionConfig::new("http://127.0.0.1:9", "master", "first")
            .expect("Invalid first connection");
        let second = ConnectionConfig::new("http://127.0.0.1:10", "master", "second")
            .expect("Invalid second connection");

        state
            .activate_connection(first)
            .await
            .expect("Failed to activate first connection");
        state
            .retry_connection()
            .await
            .expect("Failed to retry connection");
        let retry_generation = state.connection_generation();

        state
            .replace_connection(second.clone())
            .await
            .expect("Failed to switch connection");

        assert!(!state.is_active_connection_generation(retry_generation));
        assert!(
            !state
                .fail_connection(retry_generation, "stale retry failed")
                .await
        );
        assert_eq!(state.connection_config.read().await.as_ref(), Some(&second));
        assert_eq!(
            state.connection_status().await,
            ConnectionStatus::Connecting
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn shutdown_during_retry_clears_runtime_ownership() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        let config = ConnectionConfig::new("http://127.0.0.1:9", "master", "connection")
            .expect("Invalid connection");

        state
            .activate_connection(config)
            .await
            .expect("Failed to activate connection");
        state
            .retry_connection()
            .await
            .expect("Failed to retry connection");
        let retry_generation = state.connection_generation();

        state.disconnect().await.expect("Failed to disconnect");

        assert!(!state.is_active_connection_generation(retry_generation));
        assert!(state.connection_config.read().await.is_none());
        assert_eq!(
            state.connection_status().await,
            ConnectionStatus::Unconfigured
        );
        assert!(
            !state
                .fail_connection(retry_generation, "stale retry failed")
                .await
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_replace_retry_and_disconnect_advance_generation() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        let first = ConnectionConfig::new("http://127.0.0.1:9", "master", "first")
            .expect("Invalid first connection");
        let second = ConnectionConfig::new("http://127.0.0.1:10", "master", "second")
            .expect("Invalid second connection");

        state
            .activate_connection(first)
            .await
            .expect("Failed to activate first connection");
        let first_generation = state.connection_generation();

        state
            .replace_connection(second)
            .await
            .expect("Failed to replace connection");
        let second_generation = state.connection_generation();
        assert!(second_generation > first_generation);
        assert!(!state.is_active_connection_generation(first_generation));

        state
            .retry_connection()
            .await
            .expect("Failed to retry connection");
        let retry_generation = state.connection_generation();
        assert!(retry_generation > second_generation);

        state.disconnect().await.expect("Failed to disconnect");
        assert!(state.connection_generation() > retry_generation);
        assert_eq!(
            state.connection_status().await,
            ConnectionStatus::Unconfigured
        );
        assert!(state.connection_config.read().await.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_activate_persisted_connection_applies_complete_context() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        let connection = Connection {
            name: "Test Server".to_string(),
            api_url: "http://127.0.0.1:9".to_string(),
            profile: None,
            token: None,
        };
        let persistence = state.persistence().await;
        persistence
            .set(PersistenceKey::Connection, &connection)
            .await
            .expect("Failed to persist current connection");
        state
            .set_device_name("Living room")
            .await
            .expect("Failed to persist the device name");

        state
            .activate_persisted_connection("master")
            .await
            .expect("Failed to activate persisted connection");

        assert_eq!(
            state.api_url.read().await.as_deref(),
            Some("http://127.0.0.1:9")
        );
        assert_eq!(state.profile.read().await.as_deref(), Some("master"));
        assert_eq!(
            state.connection_name.read().await.as_deref(),
            Some("Living room")
        );
        assert!(state.connection_id.read().await.is_some());
        assert_eq!(
            state.connection_status().await,
            ConnectionStatus::Connecting
        );
        let config = state
            .connection_config
            .read()
            .await
            .clone()
            .expect("Missing active connection configuration");
        assert_eq!(config.api_url(), "http://127.0.0.1:9");
        assert_eq!(config.profile(), "master");
        assert_ne!(config.connection_id().len(), 0);

        state
            .close_ws_connection()
            .await
            .expect("Failed to close websocket connection");
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_with_persistence_in_memory() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        assert!(state.persistence.read().await.is_some());
    }

    #[test_log::test(switchy_async::test)]
    async fn autoplaying_related_videos_is_off_until_turned_on_and_remembered() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        assert!(!state.autoplay_related().await.unwrap());
        state.set_autoplay_related(true).await.unwrap();
        assert!(state.autoplay_related().await.unwrap());
        state.set_autoplay_related(false).await.unwrap();
        assert!(!state.autoplay_related().await.unwrap());

        state.set_autoplay_related(true).await.unwrap();
        state.forget_saved_state().await.unwrap();
        assert!(!state.autoplay_related().await.unwrap(), "forgotten");
    }

    #[test_log::test(switchy_async::test)]
    async fn forgetting_saved_state_clears_connections_and_settings_but_keeps_the_identity() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        let connection_id = state
            .get_or_init_connection_id()
            .await
            .expect("Failed to create the identity");
        state
            .add_connection(Connection {
                name: "Test Server".to_string(),
                api_url: "https://test.example.com".to_string(),
                profile: None,
                token: Some("token".to_string()),
            })
            .await
            .expect("Failed to add connection");
        state
            .set_close_to_tray(true)
            .await
            .expect("Failed to save a setting");
        state
            .set_default_download_location("/music".to_string())
            .await
            .expect("Failed to save the download location");

        state
            .forget_saved_state()
            .await
            .expect("Failed to forget the saved state");

        assert_eq!(state.get_connections().await.unwrap(), vec![]);
        assert!(state.get_current_connection().await.unwrap().is_none());
        assert!(!state.close_to_tray().await.unwrap());
        assert!(state.get_default_download_location().is_none());
        assert_eq!(
            state.get_or_init_connection_id().await.unwrap(),
            connection_id
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_add_and_get_connections() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        let connection = Connection {
            name: "Test Server".to_string(),
            api_url: "https://test.example.com".to_string(),
            profile: None,
            token: None,
        };

        let connections = state
            .add_connection(connection.clone())
            .await
            .expect("Failed to add connection");

        assert_eq!(connections.len(), 1);
        assert_eq!(connections[0].name, "Test Server");

        let retrieved_connections = state
            .get_connections()
            .await
            .expect("Failed to get connections");

        assert_eq!(retrieved_connections.len(), 1);
        assert_eq!(retrieved_connections[0], connection);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_set_and_get_current_connection() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        let connection = Connection {
            name: "Current Server".to_string(),
            api_url: "https://current.example.com".to_string(),
            profile: None,
            token: None,
        };

        state
            .set_current_connection(&connection)
            .await
            .expect("Failed to set current connection");

        let current = state
            .get_current_connection()
            .await
            .expect("Failed to get current connection")
            .expect("No current connection found");

        assert_eq!(current, connection);
        assert_eq!(
            state.connection_status().await,
            ConnectionStatus::Unconfigured
        );
        assert!(state.connection_config.read().await.is_none());
    }

    const BUILT_IN: &str = "http://127.0.0.1:9";

    fn lan(name: &str) -> Connection {
        Connection {
            name: name.to_string(),
            api_url: "http://127.0.0.1:10".to_string(),
            profile: None,
            token: None,
        }
    }

    /// A state with a built-in server at `endpoint`, sharing `state`'s
    /// persistence, as the next run of the app would.
    async fn next_run(state: &AppState, endpoint: &str) -> AppState {
        let next_run = AppState::new();
        *next_run.persistence.write().await = state.persistence.read().await.clone();
        next_run.set_built_in_endpoint(endpoint);
        next_run
    }

    /// The live connection's address, which the `WebSocket` and players use.
    async fn live_url(state: &AppState) -> Option<String> {
        state
            .connection_config
            .read()
            .await
            .as_ref()
            .map(|config| config.api_url().to_string())
    }

    /// Asserts the app uses the server `name` at `api_url`, and everything
    /// that shows the server agrees.
    async fn assert_uses(state: &AppState, name: &str, api_url: &str) {
        assert_eq!(live_url(state).await.as_deref(), Some(api_url));
        let active = state.get_active_connection().await.unwrap().unwrap();
        assert_eq!(
            (active.name.as_str(), active.api_url.as_str()),
            (name, api_url)
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn active_connection_is_the_built_in_server_until_another_is_selected() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        assert_eq!(state.get_server_selection().await.unwrap(), None);
        assert_eq!(state.get_active_connection().await.unwrap(), None);

        state.set_built_in_endpoint(BUILT_IN);
        assert_eq!(
            state.get_server_selection().await.unwrap(),
            Some(ServerSelection::BuiltIn)
        );
        state.activate_persisted_connection("master").await.unwrap();

        assert_uses(&state, BUILT_IN_SERVER_NAME, BUILT_IN).await;
        assert!(
            state
                .connection_config
                .read()
                .await
                .as_ref()
                .unwrap()
                .is_built_in()
        );
        // The built-in server isn't a saved connection
        assert_eq!(state.get_current_connection().await.unwrap(), None);
        assert_eq!(
            state.get_selected_connection().await.unwrap(),
            state.built_in_connection()
        );

        // Saving a selection without activating it doesn't change what the
        // app shows it's using: that's what it really uses
        state.set_current_connection(lan("Home")).await.unwrap();
        assert_uses(&state, BUILT_IN_SERVER_NAME, BUILT_IN).await;

        state.disconnect().await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn starting_with_a_built_in_server_honours_a_saved_lan_selection() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        state.set_built_in_endpoint(BUILT_IN);
        state.add_connection(lan("Home")).await.unwrap();
        state
            .select_server(&ServerSelection::Named("Home".to_string()), "master")
            .await
            .unwrap();
        state.disconnect().await.unwrap();

        // The built-in server runs on another port next time
        let next_run = next_run(&state, "http://127.0.0.1:11").await;
        next_run
            .activate_persisted_connection("master")
            .await
            .unwrap();

        assert_uses(&next_run, "Home", "http://127.0.0.1:10").await;
        // Nothing answers there, and it stays selected all the same
        assert_ne!(
            next_run.connection_status().await,
            ConnectionStatus::Unconfigured
        );
        assert_eq!(
            next_run.get_server_selection().await.unwrap(),
            Some(ServerSelection::Named("Home".to_string()))
        );

        next_run.disconnect().await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn a_selection_that_cant_connect_fails_the_connection_instead_of_the_start() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        state.set_built_in_endpoint(BUILT_IN);
        state
            .set_current_connection(Connection {
                api_url: String::new(),
                ..lan("Broken")
            })
            .await
            .unwrap();

        state
            .activate_persisted_connection("master")
            .await
            .expect("A bad selection mustn't stop the app starting");

        assert!(matches!(
            state.connection_status().await,
            ConnectionStatus::Failed { .. }
        ));
        assert_eq!(live_url(&state).await, None);
        // The app can say which server it can't use
        assert_eq!(
            state.get_active_connection().await.unwrap().unwrap().name,
            "Broken"
        );

        // And the built-in server is a tap away
        state
            .select_server(&ServerSelection::BuiltIn, "master")
            .await
            .unwrap();
        assert_uses(&state, BUILT_IN_SERVER_NAME, BUILT_IN).await;

        state.disconnect().await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn switching_between_a_lan_server_and_the_built_in_one_needs_no_restart() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        state.set_built_in_endpoint(BUILT_IN);
        state.activate_persisted_connection("master").await.unwrap();
        state.add_connection(lan("Home")).await.unwrap();
        // Adding a connection doesn't take over from the built-in server
        assert_uses(&state, BUILT_IN_SERVER_NAME, BUILT_IN).await;

        let home = ServerSelection::Named("Home".to_string());
        for selection in [&home, &ServerSelection::BuiltIn, &home] {
            let generation = state.connection_generation();
            state.select_server(selection, "master").await.unwrap();
            assert!(state.connection_generation() > generation);

            let (name, api_url) = match selection {
                ServerSelection::BuiltIn => (BUILT_IN_SERVER_NAME, BUILT_IN),
                ServerSelection::Named(_) => ("Home", "http://127.0.0.1:10"),
            };
            assert_uses(&state, name, api_url).await;
            assert_eq!(
                state.get_server_selection().await.unwrap().as_ref(),
                Some(selection)
            );
        }

        state.disconnect().await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn deleting_the_selected_connection_falls_back_to_the_built_in_server() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        state.set_built_in_endpoint(BUILT_IN);
        state.add_connection(lan("Home")).await.unwrap();
        state
            .select_server(&ServerSelection::Named("Home".to_string()), "master")
            .await
            .unwrap();

        state.delete_connection("Home").await.unwrap();

        assert_uses(&state, BUILT_IN_SERVER_NAME, BUILT_IN).await;
        assert_eq!(
            state.get_server_selection().await.unwrap(),
            Some(ServerSelection::BuiltIn)
        );
        assert_ne!(
            state.connection_status().await,
            ConnectionStatus::Unconfigured
        );

        // The built-in server isn't a saved connection to delete, and its
        // name can't be taken by one
        let generation = state.connection_generation();
        state.delete_connection(BUILT_IN_SERVER_NAME).await.unwrap();
        assert_eq!(state.connection_generation(), generation);
        assert_uses(&state, BUILT_IN_SERVER_NAME, BUILT_IN).await;
        assert!(matches!(
            state.add_connection(lan(BUILT_IN_SERVER_NAME)).await,
            Err(AppStateError::DuplicateConnectionName(_))
        ));

        state.disconnect().await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn a_connection_that_cant_connect_is_never_selected() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        state.set_built_in_endpoint(BUILT_IN);
        state.activate_persisted_connection("master").await.unwrap();

        let invalid = Connection {
            api_url: "not a server".to_string(),
            ..lan("Typo")
        };
        assert!(matches!(
            state.select_connection(&invalid, "master").await,
            Err(AppStateError::InvalidConnectionConfiguration(_))
        ));
        assert!(matches!(
            state
                .select_server(&ServerSelection::Named("Missing".to_string()), "master")
                .await,
            Err(AppStateError::InvalidConnectionConfiguration(_))
        ));

        assert_eq!(
            state.get_server_selection().await.unwrap(),
            Some(ServerSelection::BuiltIn)
        );
        assert_uses(&state, BUILT_IN_SERVER_NAME, BUILT_IN).await;

        state.disconnect().await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn a_connection_selected_by_an_earlier_version_stays_selected() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        // What an earlier version saved: the whole connection, with its name
        // over the device's
        let persistence = state.persistence().await;
        persistence
            .set(PersistenceKey::Connections, &vec![lan("Home")])
            .await
            .unwrap();
        persistence
            .set(PersistenceKey::Connection, &lan("Home"))
            .await
            .unwrap();
        persistence
            .set(PersistenceKey::ConnectionName, &"Home".to_string())
            .await
            .unwrap();

        state.set_built_in_endpoint(BUILT_IN);
        assert_eq!(
            state.get_server_selection().await.unwrap(),
            Some(ServerSelection::Named("Home".to_string()))
        );
        assert_eq!(state.get_device_name().await.unwrap(), None);

        state.activate_persisted_connection("master").await.unwrap();
        assert_uses(&state, "Home", "http://127.0.0.1:10").await;

        // A device name the user gave is kept
        persistence
            .set(PersistenceKey::ConnectionName, &"Kitchen".to_string())
            .await
            .unwrap();
        assert_eq!(
            state.get_device_name().await.unwrap().as_deref(),
            Some("Kitchen")
        );

        state.disconnect().await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn a_device_without_a_name_still_registers_under_one() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        state.set_built_in_endpoint(BUILT_IN);
        assert_eq!(state.get_device_name().await.unwrap(), None);

        state.activate_persisted_connection("master").await.unwrap();

        // The server only lets a registered device's outputs be played to
        let name = state.connection_name.read().await.clone();
        assert!(name.is_some_and(|name| !name.trim().is_empty()));

        state.disconnect().await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn selecting_a_connection_keeps_the_device_name() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        state.set_built_in_endpoint(BUILT_IN);
        state.set_device_name("Kitchen").await.unwrap();
        state.add_connection(lan("Home")).await.unwrap();

        for selection in [
            ServerSelection::Named("Home".to_string()),
            ServerSelection::BuiltIn,
        ] {
            state.select_server(&selection, "master").await.unwrap();
            assert_eq!(
                state.get_device_name().await.unwrap().as_deref(),
                Some("Kitchen")
            );
            // It's the name the device registers with the server as
            assert_eq!(
                state.connection_name.read().await.as_deref(),
                Some("Kitchen")
            );
        }

        state.disconnect().await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn the_built_in_server_is_the_same_server_on_any_port() {
        let scope = |endpoint| {
            ConnectionConfig::new(endpoint, "master", "device")
                .unwrap()
                .built_in()
                .server_scope()
        };
        assert_eq!(scope("http://127.0.0.1:9"), "builtin#master");
        assert_eq!(scope("http://127.0.0.1:9"), scope("http://127.0.0.1:11/"));

        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        state.set_built_in_endpoint(BUILT_IN);
        state
            .select_server(&ServerSelection::BuiltIn, "master")
            .await
            .unwrap();
        let zone = Some(PlaybackTarget::AudioZone { audio_zone_id: 4 });
        state.set_playback_target(zone.clone()).await.unwrap();
        let credentials = crate::DeviceCredentials {
            device_id: "device".to_string(),
            access_token: "access".to_string(),
            refresh_token: "refresh".to_string(),
        };
        state
            .save_device_credentials(BUILT_IN, Some(&credentials))
            .await
            .unwrap();
        state.disconnect().await.unwrap();

        // The next run's built-in server is on another port, and still has
        // its playback target and sign-in
        let next_run = next_run(&state, "http://127.0.0.1:11").await;
        assert_eq!(
            next_run
                .device_credentials("http://127.0.0.1:11")
                .await
                .unwrap(),
            Some(credentials)
        );
        next_run
            .select_server(&ServerSelection::BuiltIn, "master")
            .await
            .unwrap();
        assert_eq!(*next_run.current_playback_target.read().await, zone);

        next_run.disconnect().await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn test_new_connection_is_selected_once_saved_with_an_address() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        let blank = |name: &str| Connection {
            name: name.to_string(),
            api_url: String::new(),
            profile: None,
            token: None,
        };

        // Settings' "New connection" adds one with no address yet
        state.add_connection(blank("New connection")).await.unwrap();
        state
            .add_connection(blank("New connection 2"))
            .await
            .unwrap();
        assert_eq!(state.get_current_connection().await.unwrap(), None);

        let saved = Connection {
            api_url: "http://127.0.0.1:9".to_string(),
            profile: Some("master".to_string()),
            ..blank("Home")
        };
        state
            .update_connection("New connection 2", saved.clone())
            .await
            .unwrap();
        assert_eq!(
            state.get_current_connection().await.unwrap(),
            Some(saved.clone())
        );

        // Saving another doesn't take over a usable selection
        let other = Connection {
            api_url: "http://127.0.0.1:10".to_string(),
            ..blank("Other")
        };
        state
            .update_connection("New connection", other.clone())
            .await
            .unwrap();
        assert_eq!(state.get_current_connection().await.unwrap(), Some(saved));
        assert!(state.get_connections().await.unwrap().contains(&other));
    }

    #[test_log::test(switchy_async::test)]
    async fn test_select_connection_persists_and_replaces_runtime_atomically() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");
        let connection = Connection {
            name: "Selected Server".to_string(),
            api_url: "http://127.0.0.1:9".to_string(),
            profile: None,
            token: None,
        };

        state
            .select_connection(&connection, "master")
            .await
            .expect("Failed to select connection");

        assert_eq!(
            state
                .get_current_connection()
                .await
                .expect("Failed to load selected connection"),
            Some(connection.clone())
        );
        // Activation schedules the WebSocket task before returning. The unavailable
        // endpoint can already have advanced it to its first reconnect attempt.
        assert!(matches!(
            state.connection_status().await,
            ConnectionStatus::Connecting | ConnectionStatus::Reconnecting { .. }
        ));
        let config = state
            .connection_config
            .read()
            .await
            .clone()
            .expect("Missing active runtime connection");
        assert_eq!(config.api_url(), connection.api_url);
        assert_eq!(config.profile(), "master");
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_remove_current_connection() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        let connection = Connection {
            name: "Temp Server".to_string(),
            api_url: "https://temp.example.com".to_string(),
            profile: None,
            token: None,
        };

        state
            .set_current_connection(&connection)
            .await
            .expect("Failed to set current connection");

        let removed = state
            .remove_current_connection()
            .await
            .expect("Failed to remove current connection")
            .expect("No connection to remove");

        assert_eq!(removed, connection);

        let current = state
            .get_current_connection()
            .await
            .expect("Failed to get current connection");

        assert!(current.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_delete_connection() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        let connection1 = Connection {
            name: "Server 1".to_string(),
            api_url: "https://server1.example.com".to_string(),
            profile: None,
            token: None,
        };

        let connection2 = Connection {
            name: "Server 2".to_string(),
            api_url: "https://server2.example.com".to_string(),
            profile: None,
            token: None,
        };

        state
            .add_connection(connection1.clone())
            .await
            .expect("Failed to add connection 1");
        state
            .add_connection(connection2.clone())
            .await
            .expect("Failed to add connection 2");

        let remaining = state
            .delete_connection("Server 1")
            .await
            .expect("Failed to delete connection");

        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].name, "Server 2");
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_delete_current_connection() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        let connection = Connection {
            name: "Current".to_string(),
            api_url: "https://current.example.com".to_string(),
            profile: None,
            token: None,
        };

        state
            .add_connection(connection.clone())
            .await
            .expect("Failed to add connection");

        // First connection is automatically set as current
        let current = state
            .get_current_connection()
            .await
            .expect("Failed to get current connection");
        assert!(current.is_some());

        state
            .delete_connection("Current")
            .await
            .expect("Failed to delete connection");

        let current_after = state
            .get_current_connection()
            .await
            .expect("Failed to get current connection");
        assert!(current_after.is_none());
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_update_connection() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        let connection = Connection {
            name: "Original".to_string(),
            api_url: "https://original.example.com".to_string(),
            profile: None,
            token: None,
        };

        state
            .add_connection(connection.clone())
            .await
            .expect("Failed to add connection");

        let updated_connection = Connection {
            name: "Updated".to_string(),
            api_url: "https://updated.example.com".to_string(),
            profile: None,
            token: None,
        };

        let connections = state
            .update_connection("Original", updated_connection.clone())
            .await
            .expect("Failed to update connection");

        assert_eq!(connections.len(), 1);
        assert_eq!(connections[0].name, "Updated");
        assert_eq!(connections[0].api_url, "https://updated.example.com");
    }

    fn named(name: &str) -> Connection {
        Connection {
            name: name.to_string(),
            api_url: format!("https://{name}.example.com"),
            profile: None,
            token: None,
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_add_connection_rejects_duplicate_name() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        state.add_connection(named("Bundled")).await.unwrap();
        let result = state.add_connection(named("Bundled")).await;

        assert!(matches!(
            result,
            Err(AppStateError::DuplicateConnectionName(name)) if name == "Bundled"
        ));
        assert_eq!(state.get_connections().await.unwrap().len(), 1);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_update_connection_rejects_renaming_onto_another() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        state.add_connection(named("A")).await.unwrap();
        state.add_connection(named("B")).await.unwrap();

        let result = state.update_connection("B", named("A")).await;
        assert!(matches!(
            result,
            Err(AppStateError::DuplicateConnectionName(name)) if name == "A"
        ));

        // Saving a connection under its own name is still fine
        state.update_connection("B", named("B")).await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn test_saved_duplicate_names_are_repaired_on_load() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        let saved = vec![
            named("Bundled"),
            named("Bundled"),
            named("Bundled 2"),
            named("Bundled"),
        ];
        state
            .persistence()
            .await
            .set(PersistenceKey::Connections, &saved)
            .await
            .unwrap();

        let names: Vec<String> = state
            .get_connections()
            .await
            .unwrap()
            .into_iter()
            .map(|x| x.name)
            .collect();
        assert_eq!(names, ["Bundled", "Bundled 3", "Bundled 2", "Bundled 4"]);

        // The repair is saved
        let persisted: Vec<Connection> = state
            .persistence()
            .await
            .get(PersistenceKey::Connections)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            persisted.into_iter().map(|x| x.name).collect::<Vec<_>>(),
            names
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_get_or_init_connection_id() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        let connection_id1 = state
            .get_or_init_connection_id()
            .await
            .expect("Failed to get connection ID");

        assert_ne!(connection_id1.len(), 0);

        // Getting again should return the same ID
        let connection_id2 = state
            .get_or_init_connection_id()
            .await
            .expect("Failed to get connection ID");

        assert_eq!(connection_id1, connection_id2);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_device_name_persistence() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        state
            .set_device_name("My Connection")
            .await
            .expect("Failed to update the device name");

        let name = state
            .get_device_name()
            .await
            .expect("Failed to get the device name")
            .expect("No device name found");

        assert_eq!(name, "My Connection");
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_restores_playback_target() {
        let state = AppState::new().with_persistence_in_memory().await.unwrap();
        let target = PlaybackTarget::AudioZone { audio_zone_id: 7 };

        state
            .set_playback_target(Some(target.clone()))
            .await
            .unwrap();
        *state.current_playback_target.write().await = None;
        state.init_persistence().await.unwrap();
        assert_eq!(*state.current_playback_target.read().await, Some(target));

        state.set_playback_target(None).await.unwrap();
        state.init_persistence().await.unwrap();
        assert_eq!(*state.current_playback_target.read().await, None);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_app_state_default_download_location() {
        let state = AppState::new()
            .with_persistence_in_memory()
            .await
            .expect("Failed to create in-memory persistence");

        let path = "/downloads/music";
        state
            .set_default_download_location(path.to_string())
            .await
            .expect("Failed to set default download location");

        let retrieved_path = state.get_default_download_location();

        assert_eq!(retrieved_path, Some(path.to_string()));
    }
}
