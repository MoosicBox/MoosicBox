//! Audio playback engine for `MoosicBox`.
//!
//! This crate provides the core playback functionality for the `MoosicBox` music player,
//! handling audio decoding, streaming, and playback control. It supports both local file
//! playback and remote streaming from various audio sources.
//!
//! # Features
//!
//! * Playback session management with [`Playback`] and [`PlaybackHandler`]
//! * Multiple audio formats (AAC, FLAC, MP3, Opus) via feature flags
//! * Audio streaming and buffering with configurable quality settings
//! * Retry logic for robust playback with [`PlaybackRetryOptions`]
//! * Volume control and seeking capabilities
//! * Support for both local and remote playback sources
//!
//! # Main Entry Points
//!
//! * [`PlaybackHandler`] - Manages playback operations for tracks and albums
//! * [`Player`] - Trait for implementing custom playback players
//! * [`Playback`] - Represents an active playback session
//! * [`PlayerError`] - Error types for player operations
//!
//! # Examples
//!
//! ```rust,no_run
//! # use moosicbox_player::{PlaybackHandler, Player};
//! # use moosicbox_music_models::{Track, PlaybackQuality};
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! # struct MyPlayer;
//! # impl std::fmt::Debug for MyPlayer {
//! #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
//! #         write!(f, "MyPlayer")
//! #     }
//! # }
//! # #[async_trait::async_trait]
//! # impl Player for MyPlayer {
//! #     async fn trigger_play(&self, _seek: Option<f64>) -> Result<(), moosicbox_player::PlayerError> { Ok(()) }
//! #     async fn trigger_stop(&self) -> Result<(), moosicbox_player::PlayerError> { Ok(()) }
//! #     async fn trigger_seek(&self, _seek: f64) -> Result<(), moosicbox_player::PlayerError> { Ok(()) }
//! #     async fn trigger_pause(&self) -> Result<(), moosicbox_player::PlayerError> { Ok(()) }
//! #     async fn trigger_resume(&self) -> Result<(), moosicbox_player::PlayerError> { Ok(()) }
//! #     fn player_status(&self) -> Result<moosicbox_player::ApiPlaybackStatus, moosicbox_player::PlayerError> { unimplemented!() }
//! #     fn get_source(&self) -> &moosicbox_player::PlayerSource { unimplemented!() }
//! # }
//! # let player = MyPlayer;
//! # let session_id = 1;
//! # let profile = "default".to_string();
//! # let track = Track::default();
//! # let quality = PlaybackQuality::default();
//! // Create a playback handler with a custom player implementation
//! let mut handler = PlaybackHandler::new(player);
//!
//! // Play a track
//! handler.play_track(
//!     session_id,
//!     profile,
//!     track,
//!     None,           // seek position
//!     Some(0.8),      // volume
//!     quality,
//!     None,           // playback target
//!     None,           // retry options
//! ).await?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock, RwLock},
};

/// Decoder options for playback.
pub use moosicbox_audio_decoder::DecodeOptions;

use async_trait::async_trait;
use atomic_float::AtomicF64;
use flume::SendError;
use futures::Future;
use local_ip_address::local_ip;
use moosicbox_audio_output::AudioOutputInfo;
use moosicbox_json_utils::{ParseError, database::DatabaseFetchError};
use moosicbox_media_models::ApiMediaItem;
use moosicbox_music_api::{MusicApi, models::MediaQualityRequest};
use moosicbox_music_models::{ApiSource, AudioFormat, PlaybackQuality, Track, id::Id};
use moosicbox_session::{
    get_session_playlist,
    models::{
        ApiSession, PlaybackTarget, RepeatMode, Session, UpdateSession, UpdateSessionPlaylist,
    },
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use switchy_async::util::CancellationToken;
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;

#[cfg(feature = "api")]
/// HTTP API endpoints for playback control.
///
/// This module provides `RESTful` API endpoints for controlling playback, including
/// play, pause, stop, seek, and status operations. It uses Actix-web for HTTP handling
/// and integrates with the core playback functionality.
pub mod api;

#[cfg(feature = "local")]
/// Local audio player implementation.
///
/// A player on a persistent playback session: the audio pipeline plays to the device, and
/// seeking, pausing, volume, gapless playlists, and crossfades act on it directly.
pub mod local;
pub mod session;
pub mod signal_path;

/// Default retry options for seek operations.
///
/// Configures 10 attempts with 100ms delay between retries.
pub const DEFAULT_SEEK_RETRY_OPTIONS: PlaybackRetryOptions = PlaybackRetryOptions {
    max_attempts: 10,
    retry_delay: std::time::Duration::from_millis(100),
};

/// Default retry options for playback operations.
///
/// Configures 10 attempts with 500ms delay between retries.
pub const DEFAULT_PLAYBACK_RETRY_OPTIONS: PlaybackRetryOptions = PlaybackRetryOptions {
    max_attempts: 10,
    retry_delay: std::time::Duration::from_millis(500),
};

/// Global HTTP client for making requests.
pub static CLIENT: LazyLock<switchy_http::Client> = LazyLock::new(switchy_http::Client::new);

/// Errors that can occur during player operations.
#[derive(Debug, Error)]
pub enum PlayerError {
    #[error(transparent)]
    Send(#[from] SendError<()>),
    #[error(transparent)]
    Http(#[from] switchy_http::Error),
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    #[error(transparent)]
    Join(#[from] switchy_async::task::JoinError),
    #[error(transparent)]
    Acquire(#[from] switchy_async::sync::AcquireError),
    #[error(transparent)]
    IO(#[from] std::io::Error),
    #[error("Format not supported: {0:?}")]
    UnsupportedFormat(AudioFormat),
    #[error("Track fetch failed: {0}")]
    TrackFetchFailed(String),
    #[error("Album fetch failed: {0}")]
    AlbumFetchFailed(Id),
    #[error("Track not found: {0}")]
    TrackNotFound(Id),
    #[error("Track not locally stored: {0}")]
    TrackNotLocal(Id),
    #[error("Failed to seek: {0}")]
    Seek(String),
    #[error("No players playing")]
    NoPlayersPlaying,
    #[error("Position out of bounds: {0}")]
    PositionOutOfBounds(u16),
    #[error("No audio outputs")]
    NoAudioOutputs,
    #[error("Playback not playing: {0}")]
    PlaybackNotPlaying(u64),
    #[error("Playback already playing: {0}")]
    PlaybackAlreadyPlaying(u64),
    #[error("Invalid Playback Type")]
    InvalidPlaybackType,
    /// Playback on the audio pipeline failed
    #[error("Playback failed: {0}")]
    Playback(String),
    #[error("Invalid state")]
    InvalidState,
    #[error("Invalid source")]
    InvalidSource,
    #[error("Playback retry requested")]
    RetryRequested,
    #[error("Playback cancelled")]
    Cancelled,
    #[error("Invalid session with id {session_id}: {message}")]
    InvalidSession { session_id: u64, message: String },
    #[error("Missing session ID")]
    MissingSessionId,
    #[error("Missing profile")]
    MissingProfile,
}

/// The tracks of `session_id`'s queue, for the player to play.
///
/// The player plays tracks; a queue with a video in it is refused until it plays media
/// items (spec/media Phase 6).
///
/// # Errors
///
/// * [`PlayerError::InvalidSession`] if the queue has an item that isn't a track
pub fn queue_tracks(session_id: u64, items: Vec<ApiMediaItem>) -> Result<Vec<Track>, PlayerError> {
    items
        .into_iter()
        .map(|item| match item {
            ApiMediaItem::Track(track) => Ok(track.into()),
            ApiMediaItem::Video(video) => Err(PlayerError::InvalidSession {
                session_id,
                message: format!(
                    "Video {} ({}) can't be played: the player only plays tracks",
                    video.video_id, video.api_source
                ),
            }),
        })
        .collect()
}

/// The player's tracks as a session queue's items.
#[must_use]
pub fn queue_items(tracks: &[Track]) -> Vec<ApiMediaItem> {
    tracks
        .iter()
        .cloned()
        .map(|track| ApiMediaItem::Track(track.into()))
        .collect()
}

/// Represents an active playback session.
#[derive(Debug, Clone)]
pub struct Playback {
    /// Unique identifier for this playback session
    pub id: u64,
    /// Session ID this playback belongs to
    pub session_id: u64,
    /// Profile name for this playback
    pub profile: String,
    /// List of tracks in the playback queue
    pub tracks: Vec<Track>,
    /// Whether playback is currently active
    pub playing: bool,
    /// Current position in the track list
    pub position: u16,
    /// Audio quality settings for playback
    pub quality: PlaybackQuality,
    /// Current playback progress in seconds
    pub progress: f64,
    /// Playback volume (0.0 to 1.0)
    pub volume: Arc<AtomicF64>,
    /// Target device or zone for playback
    pub playback_target: Option<PlaybackTarget>,
    /// Cancellation token for stopping playback
    pub abort: CancellationToken,
}

impl Playback {
    /// Creates a new playback session.
    #[must_use]
    pub fn new(
        tracks: Vec<Track>,
        position: Option<u16>,
        volume: AtomicF64,
        quality: PlaybackQuality,
        session_id: u64,
        profile: String,
        playback_target: Option<PlaybackTarget>,
    ) -> Self {
        Self {
            id: switchy_random::rng().next_u64(),
            session_id,
            profile,
            tracks,
            playing: false,
            position: position.unwrap_or_default(),
            quality,
            progress: 0.0,
            volume: Arc::new(volume),
            playback_target,
            abort: CancellationToken::new(),
        }
    }
}

/// API representation of a playback session.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiPlayback {
    /// IDs of tracks in the playback queue
    pub track_ids: Vec<String>,
    /// Whether playback is currently active
    pub playing: bool,
    /// Current position in the track list
    pub position: u16,
    /// Current seek position in seconds
    pub seek: f64,
}

impl From<Playback> for ApiPlayback {
    fn from(value: Playback) -> Self {
        Self {
            track_ids: value.tracks.iter().map(|t| t.id.to_string()).collect(),
            playing: value.playing,
            position: value.position,
            seek: value.progress,
        }
    }
}

/// API representation of playback status.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiPlaybackStatus {
    /// Currently active playback session, if any
    pub active_playbacks: Option<ApiPlayback>,
}

/// Status response for playback operations.
#[derive(Serialize, Debug, Clone, Copy)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PlaybackStatus {
    /// Whether the operation succeeded
    pub success: bool,
}

/// Constructs the URL for streaming a track.
///
/// This function builds the complete URL for accessing a track's audio stream,
/// including query parameters for format, quality, and authentication.
///
/// # Panics
///
/// * If the `SERVICE_PORT` or `REMOTE_REQUEST_HEADERS` `RwLock` is poisoned
///
/// # Errors
///
/// * If an HTTP request fails
/// * If failed to fetch the track
#[allow(clippy::too_many_lines, clippy::unused_async)]
pub async fn get_track_url(
    track_id: &Id,
    api_source: &ApiSource,
    player_source: &PlayerSource,
    format: PlaybackQuality,
    quality: MediaQualityRequest,
    use_local_network_ip: bool,
) -> Result<(String, Option<BTreeMap<String, String>>), PlayerError> {
    let (host, query, headers) = match player_source {
        PlayerSource::Remote {
            host,
            query,
            headers,
        } => {
            static LOCALHOST: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"^http://localhost[:/].*?").unwrap());

            let host_url = if use_local_network_ip && LOCALHOST.is_match(host) {
                host.replacen(
                    "localhost",
                    &local_ip().map_or_else(
                        |e| {
                            log::warn!("Failed to get local ip address: {e:?}");
                            "127.0.0.1".to_string()
                        },
                        |x| x.to_string(),
                    ),
                    1,
                )
            } else {
                host.clone()
            };
            (
                host_url,
                query,
                with_remote_request_headers(host, headers.as_ref()),
            )
        }
        PlayerSource::Local => {
            let ip = if use_local_network_ip {
                local_ip().map_or_else(
                    |e| {
                        log::warn!("Failed to get local ip address: {e:?}");
                        "127.0.0.1".to_string()
                    },
                    |x| x.to_string(),
                )
            } else {
                "127.0.0.1".to_string()
            };
            (
                format!(
                    "http://{ip}:{}",
                    SERVICE_PORT
                        .read()
                        .unwrap()
                        .expect("Missing SERVICE_PORT value")
                ),
                &None,
                Some(LOCAL_REQUEST_HEADERS.read().unwrap().clone()).filter(|x| !x.is_empty()),
            )
        }
    };

    let query_params = {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());

        if let Some(query) = query {
            for (key, value) in query {
                serializer.append_pair(key, value);
            }
        }

        serializer
            .append_pair("trackId", &track_id.to_string())
            .append_pair("quality", quality.audio.as_ref());

        if let Some(profile) = headers
            .as_ref()
            .and_then(|x| x.get("moosicbox-profile").cloned())
        {
            serializer.append_pair("moosicboxProfile", &profile);
        }

        if format.format != AudioFormat::Source {
            serializer.append_pair("format", format.format.as_ref());
        }
        if let Some(bitrate) = format.bitrate {
            serializer.append_pair("bitrate", &bitrate.to_string());
        }
        if let Some(level) = format.compression_level {
            serializer.append_pair("compressionLevel", &level.to_string());
        }
        if !api_source.is_library() {
            serializer.append_pair("source", api_source.as_ref());
        }

        serializer.finish()
    };

    let query_string = format!("?{query_params}");

    Ok((format!("{host}/files/track{query_string}"), headers))
}

/// Retrieves the playlist ID associated with a session ID.
///
/// # Errors
///
/// * If the session playlist is missing
#[cfg_attr(feature = "profiling", profiling::function)]
pub async fn get_session_playlist_id_from_session_id(
    db: &LibraryDatabase,
    session_id: Option<u64>,
) -> Result<Option<u64>, PlayerError> {
    Ok(if let Some(session_id) = session_id {
        Some(
            get_session_playlist(db, session_id)
                .await?
                .ok_or(PlayerError::DatabaseFetch(
                    DatabaseFetchError::InvalidRequest,
                ))?
                .id,
        )
    } else {
        None
    })
}

/// Specifies the type of playback method to use.
#[derive(Copy, Clone, Default, Deserialize, Serialize, Debug)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlaybackType {
    /// Play from local file on disk
    File,
    /// Stream from remote source
    Stream,
    /// Use default playback method based on source
    #[default]
    Default,
}

/// Configuration for retry behavior during playback operations.
///
/// Controls how many times an operation will be retried on failure
/// and the delay between retry attempts.
#[derive(Copy, Clone)]
pub struct PlaybackRetryOptions {
    /// Maximum number of retry attempts before giving up
    pub max_attempts: u32,
    /// Duration to wait between retry attempts
    pub retry_delay: std::time::Duration,
}

/// Identifies the source of playback.
#[derive(Debug, Clone)]
pub enum PlayerSource {
    /// Local playback using the service port
    Local,
    /// Remote playback from a specified host
    Remote {
        /// Remote host URL
        host: String,
        /// Optional query parameters
        query: Option<BTreeMap<String, String>>,
        /// Optional HTTP headers
        headers: Option<BTreeMap<String, String>>,
    },
}

/// Manages playback operations for a player.
#[derive(Debug, Clone)]
pub struct PlaybackHandler {
    /// Unique identifier for this handler
    pub id: u64,
    /// Current playback session state
    pub playback: Arc<std::sync::RwLock<Option<Playback>>>,
    /// Audio output factory for creating audio streams
    pub output: Option<Arc<std::sync::Mutex<AudioOutputInfo>>>,
    /// The underlying player implementation
    pub player: Arc<Box<dyn Player + Sync>>,
    /// How playback repeats when a track or the whole queue finishes,
    /// shared with the running play loop
    pub repeat: Arc<std::sync::RwLock<RepeatMode>>,
}

#[cfg_attr(feature = "profiling", profiling::all_functions)]
impl PlaybackHandler {
    /// Creates a new playback handler with the given player.
    #[must_use]
    pub fn new(player: impl Player + Sync + 'static) -> Self {
        Self::new_boxed(Box::new(player))
    }

    /// Creates a new playback handler with a boxed player.
    #[must_use]
    pub fn new_boxed(player: Box<dyn Player + Sync>) -> Self {
        let playback = Arc::new(std::sync::RwLock::new(None));
        let output = None;

        Self {
            id: switchy_random::rng().next_u64(),
            playback,
            output,
            player: Arc::new(player),
            repeat: Arc::default(),
        }
    }

    /// Sets how playback repeats, taking effect when the current track
    /// finishes.
    ///
    /// # Panics
    ///
    /// * If the repeat mode lock is poisoned
    pub fn set_repeat(&self, repeat: RepeatMode) {
        *self.repeat.write().unwrap() = repeat;
    }

    /// Applies a session update's repeat mode, if it has one.
    #[must_use]
    pub fn with_repeat(self, repeat: Option<RepeatMode>) -> Self {
        if let Some(repeat) = repeat {
            self.set_repeat(repeat);
        }
        self
    }

    /// How playback repeats.
    ///
    /// # Panics
    ///
    /// * If the repeat mode lock is poisoned
    #[must_use]
    pub fn repeat(&self) -> RepeatMode {
        *self.repeat.read().unwrap()
    }

    /// Sets the playback state for this handler.
    #[must_use]
    pub fn with_playback(mut self, playback: Arc<std::sync::RwLock<Option<Playback>>>) -> Self {
        self.playback = playback;
        self
    }

    /// Sets the audio output factory for this handler.
    #[must_use]
    pub fn with_output(mut self, output: Option<Arc<std::sync::Mutex<AudioOutputInfo>>>) -> Self {
        self.output = output;
        self
    }
}

impl PlaybackHandler {
    /// Initializes the playback handler from an API session.
    ///
    /// This updates the playback state to match the provided API session configuration,
    /// including tracks, position, volume, and playback target settings.
    ///
    /// # Errors
    ///
    /// * If failed to update the playback from the session
    pub async fn init_from_api_session(
        &mut self,
        profile: String,
        session: ApiSession,
    ) -> Result<(), PlayerError> {
        let session_id = session.session_id;
        if let Err(err) = self
            .update_playback(
                false,
                None,
                None,
                Some(session.playing),
                session.position,
                session.seek,
                session.volume,
                Some(queue_tracks(session_id, session.playlist.items)?),
                None,
                Some(session.session_id),
                Some(profile),
                session.playback_target,
                true,
                None,
            )
            .await
        {
            return Err(PlayerError::InvalidSession {
                session_id,
                message: format!("Failed to update playback: {err:?}"),
            });
        }

        Ok(())
    }

    /// Initializes the playback handler from a database session.
    ///
    /// This updates the playback state to match the provided session from the database,
    /// applying any initialization updates specified in the `UpdateSession` parameter.
    ///
    /// # Errors
    ///
    /// * If failed to update the playback from the session
    pub async fn init_from_session(
        &mut self,
        profile: String,
        session: Session,
        init: &UpdateSession,
    ) -> Result<(), PlayerError> {
        moosicbox_logging::debug_or_trace!(
            (
                "init_from_session: Initializing player from session_id={}",
                session.id
            ),
            (
                "init_from_session: Initializing player from session_id={} init={init:?}",
                session.id
            )
        );
        let session_id = init.session_id;
        self.set_repeat(init.repeat.unwrap_or(session.repeat));
        if let Err(err) = self
            .update_playback(
                false,
                None,
                None,
                init.playing.or(Some(session.playing)),
                init.position.or(session.position),
                init.seek,
                init.volume.or(session.volume),
                Some(queue_tracks(session_id, session.playlist.items)?),
                None,
                Some(session.id),
                Some(profile),
                session.playback_target,
                true,
                None,
            )
            .await
        {
            return Err(PlayerError::InvalidSession {
                session_id,
                message: format!("Failed to update playback: {err:?}"),
            });
        }

        Ok(())
    }

    /// Plays all tracks from an album.
    ///
    /// Fetches all tracks from the specified album via the music API and begins playback,
    /// optionally starting at a specific track position with seek and volume settings.
    ///
    /// # Errors
    ///
    /// * If failed to fetch the album tracks
    /// * If failed to play the tracks
    #[allow(clippy::too_many_arguments)]
    pub async fn play_album(
        &mut self,
        api: &dyn MusicApi,
        session_id: u64,
        profile: String,
        album_id: &Id,
        position: Option<u16>,
        seek: Option<f64>,
        volume: Option<f64>,
        quality: PlaybackQuality,
        playback_target: Option<PlaybackTarget>,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        let tracks = {
            api.album_tracks(album_id, None, None, None, None)
                .await
                .map_err(|e| {
                    log::error!("Failed to fetch album tracks: {e:?}");
                    PlayerError::AlbumFetchFailed(album_id.to_owned())
                })?
                .with_rest_of_items_in_batches()
                .await
                .map_err(|e| {
                    log::error!("Failed to fetch album tracks: {e:?}");
                    PlayerError::AlbumFetchFailed(album_id.to_owned())
                })?
        };

        self.play_tracks(
            session_id,
            profile,
            tracks,
            position,
            seek,
            volume,
            quality,
            playback_target,
            retry_options,
        )
        .await
    }

    /// Plays a single track.
    ///
    /// Begins playback of the specified track with optional seek position and volume settings.
    ///
    /// # Errors
    ///
    /// * If failed to play the track
    #[allow(clippy::too_many_arguments)]
    pub async fn play_track(
        &mut self,
        session_id: u64,
        profile: String,
        track: Track,
        seek: Option<f64>,
        volume: Option<f64>,
        quality: PlaybackQuality,
        playback_target: Option<PlaybackTarget>,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        self.play_tracks(
            session_id,
            profile,
            vec![track],
            None,
            seek,
            volume,
            quality,
            playback_target,
            retry_options,
        )
        .await
    }

    /// Plays multiple tracks in sequence.
    ///
    /// Begins playback of the specified tracks with optional starting position,
    /// seek offset, and volume settings. If a playback is already active, it will
    /// be stopped before starting the new one.
    ///
    /// # Panics
    ///
    /// * If the `playback` `RwLock` is poisoned
    ///
    /// # Errors
    ///
    /// * If failed to play the tracks
    /// * If failed to stop an existing playback
    #[allow(clippy::too_many_arguments)]
    pub async fn play_tracks(
        &mut self,
        session_id: u64,
        profile: String,
        tracks: Vec<Track>,
        position: Option<u16>,
        seek: Option<f64>,
        volume: Option<f64>,
        quality: PlaybackQuality,
        playback_target: Option<PlaybackTarget>,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        let playback = { self.playback.read().unwrap().clone() };

        if let Some(playback) = playback {
            log::debug!("Stopping existing playback {}", playback.id);
            self.stop(retry_options).await?;
        }

        {
            let playback = Playback::new(
                tracks,
                position,
                AtomicF64::new(volume.unwrap_or(1.0)),
                quality,
                session_id,
                profile,
                playback_target,
            );

            self.playback.write().unwrap().replace(playback);
        }

        self.play_playback(seek, retry_options).await
    }

    /// Starts playback for the current playback session.
    ///
    /// This internal method initiates playback of all tracks in the session's playlist,
    /// automatically advancing through tracks until completion or cancellation.
    ///
    /// # Panics
    ///
    /// * If the `playback` `RwLock` is poisoned
    ///
    /// # Errors
    ///
    /// * If failed to play the existing playback
    pub async fn play_playback(
        &mut self,
        seek: Option<f64>,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        self.player.before_play_playback(seek).await?;

        let (playback, old) = {
            let mut binding = self.playback.write().unwrap();
            let playback = binding.as_mut().ok_or(PlayerError::NoPlayersPlaying)?;
            log::info!("play_playback: playback={playback:?}");

            if playback.tracks.is_empty() {
                log::debug!("No tracks to play for {playback:?}");
                return Ok(());
            }

            let old = playback.clone();

            playback.playing = true;
            let playback = playback.clone();
            drop(binding);

            (playback, old)
        };

        trigger_playback_event(&playback, &old);

        log::debug!(
            "Playing playback: position={} tracks={:?}",
            playback.position,
            playback.tracks.iter().map(|t| &t.id).collect::<Vec<_>>()
        );

        let mut player = self.clone();

        switchy_async::runtime::Handle::current().spawn_with_name(
            "player: Play playback",
            async move {
                let mut seek = seek;

                let mut playback = player
                    .playback
                    .read()
                    .unwrap()
                    .clone()
                    .ok_or(PlayerError::NoPlayersPlaying)?;

                #[allow(clippy::redundant_pub_crate)]
                while playback.playing && (playback.position as usize) < playback.tracks.len() {
                    let track_or_id = &playback.tracks[playback.position as usize];
                    log::debug!("play_playback: track={track_or_id:?} seek={seek:?}");

                    let seek = if seek.is_some() { seek.take() } else { None };

                    log::debug!("player cancelled={}", playback.abort.is_cancelled());
                    switchy_async::select! {
                        () = playback.abort.cancelled() => {
                            log::debug!("play_playback: Playback cancelled");
                            return Err(PlayerError::Cancelled);
                        }
                        resp = player.play(seek, retry_options) => {
                            if let Err(err) = resp {
                                log::error!("Playback error occurred: {err:?}");

                                {
                                    let old = playback.clone();
                                        playback.playing = false;
                                        player.playback.write().unwrap().replace(playback.clone());
                                    trigger_playback_event(&playback, &old);
                                }


                                return Err(err);
                            }
                        }
                    }

                    log::debug!(
                        "play_playback: playback finished track={track_or_id:?} cancelled={}",
                        playback.abort.is_cancelled()
                    );

                    if playback.abort.is_cancelled() {
                        break;
                    }

                    if let Some(current) = player.playback.read().unwrap().clone()
                        && current.id == playback.id
                    {
                        playback = current;
                    }

                    let Some(next) = next_position(&playback, player.repeat()) else {
                        log::debug!("Playback position at end of tracks. Breaking");
                        break;
                    };

                    let old = playback.clone();
                    playback.position = next;
                    playback.progress = 0.0;
                    player.playback.write().unwrap().replace(playback.clone());
                    trigger_playback_event(&playback, &old);
                }

                log::debug!(
                    "Finished playback on all tracks. playing={} position={} len={}",
                    playback.playing,
                    playback.position,
                    playback.tracks.len()
                );

                {
                    let old = playback.clone();
                    playback.playing = false;
                    player.playback.write().unwrap().replace(playback.clone());
                    trigger_playback_event(&playback, &old);
                }

                Ok::<_, PlayerError>(0)
            },
        );

        Ok(())
    }

    /// Triggers playback of the current track.
    ///
    /// Starts or resumes playback at the current position with optional seek offset.
    /// This is the internal method that handles actual playback triggering with retry logic.
    ///
    /// # Errors
    ///
    /// * If failed to play the existing playback
    pub async fn play(
        &mut self,
        seek: Option<f64>,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        log::debug!("play: seek={seek:?}");

        handle_retry(retry_options, {
            let this = self.clone();

            move || {
                let this = this.clone();
                async move { this.player.trigger_play(seek).await }
            }
        })
        .await?;

        Ok(())
    }

    /// Stops the current playback.
    ///
    /// Halts playback completely and releases playback resources.
    ///
    /// # Errors
    ///
    /// * If failed to stop the existing playback
    pub async fn stop(
        &mut self,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        log::debug!("stop: Stopping playback");

        handle_retry(retry_options, {
            let this = self.clone();

            move || {
                let this = this.clone();
                async move { this.player.trigger_stop().await }
            }
        })
        .await?;

        Ok(())
    }

    /// Seeks to a specific position in the current track.
    ///
    /// Changes the playback position to the specified time offset in seconds.
    ///
    /// # Errors
    ///
    /// * If failed to seek the current playback
    pub async fn seek(
        &mut self,
        seek: f64,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        log::debug!("seek: seek={seek:?}");

        handle_retry(retry_options, {
            let this = self.clone();

            move || {
                let this = this.clone();
                async move { this.player.trigger_seek(seek).await }
            }
        })
        .await?;

        Ok(())
    }

    /// Skips to the next track in the playlist.
    ///
    /// Advances playback to the next track in the current playlist with optional
    /// seek position. Returns an error if already at the end of the playlist.
    ///
    /// # Panics
    ///
    /// * If the `playback` `RwLock` is poisoned
    ///
    /// # Errors
    ///
    /// * If failed to change to the next track
    pub async fn next_track(
        &mut self,
        seek: Option<f64>,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        log::info!("Playing next track seek {seek:?}");
        let playback = {
            self.playback
                .read()
                .unwrap()
                .clone()
                .ok_or(PlayerError::NoPlayersPlaying)?
        };

        if playback.position + 1 >= u16::try_from(playback.tracks.len()).unwrap() {
            return Err(PlayerError::PositionOutOfBounds(playback.position + 1));
        }

        self.update_playback(
            true,
            Some(true),
            None,
            None,
            Some(playback.position + 1),
            seek,
            None,
            None,
            None,
            None,
            None,
            None,
            true,
            retry_options,
        )
        .await
    }

    /// Skips to the previous track in the playlist.
    ///
    /// Returns playback to the previous track in the current playlist with optional
    /// seek position. Returns an error if already at the beginning of the playlist.
    ///
    /// # Panics
    ///
    /// * If the `playback` `RwLock` is poisoned
    ///
    /// # Errors
    ///
    /// * If failed to change to the previous track
    pub async fn previous_track(
        &mut self,
        seek: Option<f64>,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        log::info!("Playing next track seek {seek:?}");
        let playback = {
            self.playback
                .read()
                .unwrap()
                .clone()
                .ok_or(PlayerError::NoPlayersPlaying)?
        };

        if playback.position == 0 {
            return Err(PlayerError::PositionOutOfBounds(0));
        }

        self.update_playback(
            true,
            Some(true),
            None,
            None,
            Some(playback.position - 1),
            seek,
            None,
            None,
            None,
            None,
            None,
            None,
            true,
            retry_options,
        )
        .await
    }

    /// Performs pre-update operations before playback state changes.
    ///
    /// This hook allows the player implementation to prepare for upcoming playback state updates.
    ///
    /// # Errors
    ///
    /// * If failed to handle logic in the `before_update_playback`
    #[allow(clippy::unused_async)]
    pub async fn before_update_playback(&mut self) -> Result<(), PlayerError> {
        self.player.before_update_playback().await?;

        Ok(())
    }

    /// Performs post-update operations after playback state changes.
    ///
    /// This hook allows the player implementation to synchronize state after playback updates.
    ///
    /// # Errors
    ///
    /// * If failed to handle logic in the `after_update_playback`
    #[allow(clippy::unused_async)]
    pub async fn after_update_playback(&mut self) -> Result<(), PlayerError> {
        self.player.after_update_playback().await?;

        Ok(())
    }

    /// Updates playback state with multiple configuration options.
    ///
    /// This is the primary method for modifying playback state, including playing,
    /// stopping, seeking, volume control, and playlist changes. It handles complex
    /// state transitions like pause/resume and play/stop logic.
    ///
    /// # Panics
    ///
    /// * If the `playback` `RwLock` is poisoned
    ///
    /// # Errors
    ///
    /// * If any of the playback actions failed
    /// * If failed to handle logic in the `before_update_playback`
    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::cognitive_complexity
    )]
    pub async fn update_playback(
        &mut self,
        modify_playback: bool,
        play: Option<bool>,
        stop: Option<bool>,
        playing: Option<bool>,
        position: Option<u16>,
        seek: Option<f64>,
        volume: Option<f64>,
        tracks: Option<Vec<Track>>,
        quality: Option<PlaybackQuality>,
        session_id: Option<u64>,
        profile: Option<String>,
        playback_target: Option<PlaybackTarget>,
        trigger_event: bool,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        log::debug!(
            "\
            update_playback:\n\t\
            modify_playback={modify_playback:?}\n\t\
            play={play:?}\n\t\
            stop={stop:?}\n\t\
            playing={playing:?}\n\t\
            position={position:?}\n\t\
            seek={seek:?}\n\t\
            volume={volume:?}\n\t\
            tracks={tracks:?}\n\t\
            quality={quality:?}\n\t\
            session_id={session_id:?}\n\t\
            profile={profile:?}\n\t\
            playback_target={playback_target:?}\n\t\
            trigger_event={trigger_event}\
            "
        );

        self.before_update_playback().await?;

        let original = self.playback.read().unwrap().clone();

        let (session_id, profile) = if let Some(original) = &original {
            log::trace!("update_playback: existing playback={original:?}");
            (
                session_id.unwrap_or(original.session_id),
                profile.unwrap_or_else(|| original.profile.clone()),
            )
        } else {
            (
                session_id.ok_or(PlayerError::MissingSessionId)?,
                profile.ok_or(PlayerError::MissingProfile)?,
            )
        };

        let original = original.unwrap_or_else(|| {
            Playback::new(
                tracks.clone().unwrap_or_default(),
                position,
                AtomicF64::new(volume.unwrap_or(1.0)),
                quality.unwrap_or_default(),
                session_id,
                profile.clone(),
                playback_target.clone(),
            )
        });

        let playing = playing.unwrap_or(original.playing);
        let same_track = same_active_track(position, tracks.as_deref(), &original);
        let wants_to_play = play.unwrap_or(false) || playing;
        let should_start = wants_to_play && (!original.playing || !same_track);
        let should_seek = tracks.is_none() && seek.is_some();
        let should_stop = stop.unwrap_or(false);
        let is_playing = (playing || should_start) && !should_stop;
        let should_resume = same_track && !original.playing && playing && seek.is_none();
        let should_pause = same_track && original.playing && !playing;
        // The current track only picks up a new quality when it's streamed again, so
        // restart it where it is
        let should_restart_for_quality = same_track
            && original.playing
            && playing
            && quality.is_some_and(|quality| quality != original.quality);

        let playback = Playback {
            id: original.id,
            session_id,
            profile,
            playback_target: playback_target.or_else(|| original.playback_target.clone()),
            tracks: tracks.clone().unwrap_or_else(|| original.tracks.clone()),
            playing: is_playing,
            quality: quality.unwrap_or(original.quality),
            position: position.unwrap_or(original.position),
            progress: if play.unwrap_or(false) {
                seek.unwrap_or(0.0)
            } else {
                seek.unwrap_or(original.progress)
            },
            volume: original.volume.clone(),
            abort: if original.abort.is_cancelled() {
                CancellationToken::new()
            } else {
                original.abort.clone()
            },
        };

        if let Some(volume) = volume {
            playback
                .volume
                .store(volume, std::sync::atomic::Ordering::SeqCst);
        }

        log::debug!("update_playback: updating active playback to {playback:?}");
        self.playback.write().unwrap().replace(playback.clone());

        // Call after_update_playback AFTER the volume has been updated
        // This ensures the player can sync the correct volume to shared atomics
        self.after_update_playback().await?;

        if !modify_playback {
            return Ok(());
        }

        log::debug!(
            "\
            update_playback:\n\t\
            should_start_playback={should_start}\n\t\
            should_stop={should_stop}\n\t\
            should_resume={should_resume}\n\t\
            should_pause={should_pause}\n\t\
            should_seek={should_seek}\n\t\
            should_restart_for_quality={should_restart_for_quality}\
            "
        );

        if trigger_event {
            trigger_playback_event(&playback, &original);
        }

        let progress = if let Some(seek) = seek {
            Some(seek)
        } else if playback.progress != 0.0 {
            Some(playback.progress)
        } else {
            None
        };

        if should_seek && let Some(seek) = seek {
            log::debug!("update_playback: Seeking track to seek={seek}");
            self.seek(seek, Some(DEFAULT_SEEK_RETRY_OPTIONS)).await?;
        }
        if should_stop {
            self.stop(retry_options).await?;
        } else if should_resume {
            if let Err(e) = self.resume(retry_options).await {
                log::error!("Failed to resume playback: {e:?}");
                self.play_playback(progress, retry_options).await?;
            }
        } else if should_start || should_restart_for_quality {
            self.play_playback(progress, retry_options).await?;
        } else if should_pause {
            self.pause(retry_options).await?;
        }

        Ok(())
    }

    /// Pauses the current playback.
    ///
    /// Temporarily halts playback while maintaining the current position.
    ///
    /// # Errors
    ///
    /// * If failed to pause the current `Playback`
    pub async fn pause(
        &mut self,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        log::debug!("pause: Pausing playback");

        handle_retry(retry_options, {
            let this = self.clone();

            move || {
                let this = this.clone();
                async move { this.player.trigger_pause().await }
            }
        })
        .await?;

        Ok(())
    }

    /// Resumes playback from a paused state.
    ///
    /// Continues playback from the position where it was paused.
    ///
    /// # Errors
    ///
    /// * If failed to resume the current `Playback`
    pub async fn resume(
        &mut self,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        log::debug!("resume: Resuming playback");

        handle_retry(retry_options, {
            let this = self.clone();

            move || {
                let this = this.clone();
                async move { this.player.trigger_resume().await }
            }
        })
        .await?;

        Ok(())
    }
}

/// Trait for implementing custom playback players.
#[async_trait]
pub trait Player: std::fmt::Debug + Send {
    /// Hook called before starting a playback session.
    ///
    /// This allows implementations to perform setup or cleanup before playback begins.
    ///
    /// # Errors
    ///
    /// * If setup operations fail
    async fn before_play_playback(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
        Ok(())
    }

    /// Initiates playback at the current position with optional seek.
    ///
    /// # Errors
    ///
    /// * If playback cannot be started
    /// * If the audio output fails
    async fn trigger_play(&self, seek: Option<f64>) -> Result<(), PlayerError>;

    /// Stops the current playback.
    ///
    /// # Errors
    ///
    /// * If stopping playback fails
    async fn trigger_stop(&self) -> Result<(), PlayerError>;

    /// Seeks to a specific position in the current track.
    ///
    /// # Errors
    ///
    /// * If seeking fails
    /// * If the seek position is invalid
    async fn trigger_seek(&self, seek: f64) -> Result<(), PlayerError>;

    /// Hook called before updating playback state.
    ///
    /// This allows implementations to prepare for state changes.
    ///
    /// # Errors
    ///
    /// * If preparation operations fail
    async fn before_update_playback(&self) -> Result<(), PlayerError> {
        Ok(())
    }

    /// Hook called after updating playback state.
    ///
    /// This allows implementations to synchronize state after changes.
    ///
    /// # Errors
    ///
    /// * If synchronization operations fail
    async fn after_update_playback(&self) -> Result<(), PlayerError> {
        Ok(())
    }

    /// Pauses the current playback.
    ///
    /// # Errors
    ///
    /// * If pausing fails
    async fn trigger_pause(&self) -> Result<(), PlayerError>;

    /// Resumes playback from a paused state.
    ///
    /// # Errors
    ///
    /// * If resuming fails
    async fn trigger_resume(&self) -> Result<(), PlayerError>;

    /// Retrieves the current playback status.
    ///
    /// # Errors
    ///
    /// * If failed to access the player status
    fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError>;

    /// Returns the live tip-to-tail audio signal path for this player.
    fn signal_path(&self, playback_target: &str) -> moosicbox_audio_pipeline::models::SignalPath {
        moosicbox_audio_pipeline::models::SignalPath {
            playback_target: playback_target.to_string(),
            ..moosicbox_audio_pipeline::models::SignalPath::default()
        }
    }

    /// The audio pipeline playing right now, if this player runs one, for
    /// monitoring it. Holding the handle keeps the pipeline alive, so hold
    /// it only as long as needed.
    fn pipeline(&self) -> Option<moosicbox_audio_pipeline::PipelineHandle> {
        None
    }

    /// Returns the player's source configuration.
    #[must_use]
    fn get_source(&self) -> &PlayerSource;
}

/// The position to play once the current track finishes, given how
/// playback repeats, or `None` when playback should stop.
fn next_position(playback: &Playback, repeat: RepeatMode) -> Option<u16> {
    let next = playback.position + 1;
    let at_end = usize::from(next) >= playback.tracks.len();

    match repeat {
        RepeatMode::One => Some(playback.position),
        _ if !at_end => Some(next),
        RepeatMode::All => Some(0),
        RepeatMode::Off => None,
    }
}

#[cfg_attr(feature = "profiling", profiling::function)]
/// Whether an update that sets `position` and/or `tracks` keeps the queue entry that's
/// playing now.
///
/// While the queue stays the same, an entry is its position, so a duplicate of the
/// current track elsewhere in the queue is a different entry. When the queue itself
/// changes, the playing entry may have moved (callers shift the position along with the
/// edit), so it's the same entry when the same track is at the position it ends up at.
fn same_active_track(position: Option<u16>, tracks: Option<&[Track]>, playback: &Playback) -> bool {
    let position = position.unwrap_or(playback.position);

    match tracks {
        Some(tracks) if !same_queue(tracks, &playback.tracks) => {
            tracks.get(usize::from(position)).map(|x| &x.id)
                == playback
                    .tracks
                    .get(usize::from(playback.position))
                    .map(|x| &x.id)
        }
        _ => position == playback.position,
    }
}

/// Whether two queues hold the same tracks in the same order.
fn same_queue(a: &[Track], b: &[Track]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.id == b.id)
}

/// Global service port configuration.
pub static SERVICE_PORT: LazyLock<RwLock<Option<u16>>> = LazyLock::new(|| RwLock::new(None));

/// Sets the service port for local playback.
///
/// # Panics
///
/// * If the `SERVICE_PORT` `RwLock` is poisoned
pub fn set_service_port(service_port: u16) {
    SERVICE_PORT.write().unwrap().replace(service_port);
}

/// Headers sent with local playback's requests to this process's own server,
/// such as the credentials a server that requires sign-in takes from itself.
static LOCAL_REQUEST_HEADERS: LazyLock<RwLock<BTreeMap<String, String>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Sets the headers local playback sends with its requests to this process's
/// own server (see [`set_service_port`]). They're never put in URLs handed to
/// other devices, such as `UPnP` renderers.
///
/// # Panics
///
/// * If the `LOCAL_REQUEST_HEADERS` `RwLock` is poisoned
pub fn set_local_request_headers(headers: BTreeMap<String, String>) {
    *LOCAL_REQUEST_HEADERS.write().unwrap() = headers;
}

/// Headers that replace the ones a [`PlayerSource::Remote`] was made with,
/// by host (without a trailing slash). Players keep their source for as long
/// as they live, while credentials such as short-lived access tokens change
/// under them.
static REMOTE_REQUEST_HEADERS: LazyLock<RwLock<BTreeMap<String, BTreeMap<String, String>>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Sets headers that every player streaming from `host` sends from now on,
/// in place of the same headers in its [`PlayerSource::Remote`]. `None`
/// stops overriding them.
///
/// # Panics
///
/// * If the `REMOTE_REQUEST_HEADERS` `RwLock` is poisoned
pub fn set_remote_request_headers(host: &str, headers: Option<BTreeMap<String, String>>) {
    let host = host.trim_end_matches('/').to_string();
    let mut overrides = REMOTE_REQUEST_HEADERS.write().unwrap();
    match headers {
        Some(headers) => {
            overrides.insert(host, headers);
        }
        None => {
            overrides.remove(&host);
        }
    }
}

/// `headers` with the overrides set for `host` by
/// [`set_remote_request_headers`] in place.
fn with_remote_request_headers(
    host: &str,
    headers: Option<&BTreeMap<String, String>>,
) -> Option<BTreeMap<String, String>> {
    let Some(overrides) = REMOTE_REQUEST_HEADERS
        .read()
        .unwrap()
        .get(host.trim_end_matches('/'))
        .cloned()
    else {
        return headers.cloned();
    };
    let mut headers = headers.cloned().unwrap_or_default();
    for (name, value) in overrides {
        headers.retain(|existing, _| !existing.eq_ignore_ascii_case(&name));
        headers.insert(name, value);
    }
    Some(headers)
}

/// Callback function type for playback state change events.
///
/// Functions of this type receive notifications when playback state changes,
/// including play, pause, seek, volume, and track position updates.
type PlaybackEventCallback = fn(&UpdateSession, &Playback);

static PLAYBACK_EVENT_LISTENERS: LazyLock<Arc<RwLock<Vec<PlaybackEventCallback>>>> =
    LazyLock::new(|| Arc::new(RwLock::new(Vec::new())));

/// Registers a callback to be invoked when playback state changes.
///
/// The callback receives updates about playback events like play, pause,
/// seek, and volume changes.
///
/// # Panics
///
/// * If the `PLAYBACK_EVENT_LISTENERS` `RwLock` is poisoned
pub fn on_playback_event(listener: PlaybackEventCallback) {
    PLAYBACK_EVENT_LISTENERS.write().unwrap().push(listener);
}

/// Triggers playback events for registered listeners when playback state changes.
#[cfg_attr(feature = "profiling", profiling::function)]
pub fn trigger_playback_event(current: &Playback, previous: &Playback) {
    let Some(playback_target) = current.playback_target.clone() else {
        return;
    };

    let mut has_change = false;

    let playing = if current.playing == previous.playing {
        None
    } else {
        has_change = true;
        Some(current.playing)
    };
    let position = if current.position == previous.position {
        None
    } else {
        has_change = true;
        Some(current.position)
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let seek = if current.progress as usize == previous.progress as usize {
        None
    } else {
        has_change = true;
        Some(current.progress)
    };
    let current_volume = current.volume.load(std::sync::atomic::Ordering::SeqCst);
    let volume = if (current_volume - previous.volume.load(std::sync::atomic::Ordering::SeqCst))
        .abs()
        < 0.001
    {
        None
    } else {
        has_change = true;
        Some(current_volume)
    };
    let quality = if current.quality == previous.quality {
        None
    } else {
        has_change = true;
        Some(current.quality)
    };
    let items = queue_items(&current.tracks);
    let prev_items = queue_items(&previous.tracks);
    let playlist = if items == prev_items {
        None
    } else {
        has_change = true;
        Some(UpdateSessionPlaylist {
            session_playlist_id: 0,
            items,
        })
    };

    if !has_change {
        return;
    }

    log::debug!(
        "\
        Triggering playback event:\n\t\
        playing={playing:?}\n\t\
        position={position:?}\n\t\
        seek={seek:?}\n\t\
        quality={quality:?}\n\t\
        volume={volume:?}\n\t\
        playback_target={playback_target:?}\n\t\
        playlist={playlist:?}\
        "
    );

    let update = UpdateSession {
        session_id: current.session_id,
        profile: current.profile.clone(),
        playback_target,
        play: None,
        stop: None,
        name: None,
        active: None,
        playing,
        position,
        seek,
        volume,
        playlist,
        quality,
        media_quality: None,
        repeat: None,
        shuffle: None,
        buffering: None,
    };

    send_playback_event(&update, current);
}

async fn handle_retry<
    T,
    E: std::fmt::Debug + Into<PlayerError>,
    F: Future<Output = Result<T, E>> + Send,
>(
    retry_options: Option<PlaybackRetryOptions>,
    func: impl Fn() -> F + Send,
) -> Result<T, PlayerError> {
    let mut retry_count = 0;

    loop {
        if retry_count > 0 {
            switchy_async::time::sleep(retry_options.unwrap().retry_delay).await;
        }

        match func().await {
            Ok(value) => {
                log::trace!("Finished action");
                return Ok(value);
            }
            Err(e) => {
                let e = e.into();
                if matches!(e, PlayerError::Cancelled) {
                    log::debug!("Action cancelled");
                    return Err(e);
                }
                log::error!("Action failed: {e:?}");
                if let Some(retry_options) = retry_options {
                    retry_count += 1;
                    if retry_count >= retry_options.max_attempts {
                        log::error!(
                            "Action retry failed after {retry_count} attempts. Not retrying"
                        );
                        return Err(e);
                    }
                    log::info!(
                        "Retrying action attempt {}/{}",
                        retry_count + 1,
                        retry_options.max_attempts
                    );
                    continue;
                }

                log::debug!("No retry options");
                break Err(e);
            }
        }
    }
}

/// Notifies all registered listeners of a playback event.
///
/// This function is called internally when playback state changes to broadcast
/// the update to all registered event listeners.
///
/// # Panics
///
/// * If the `PLAYBACK_EVENT_LISTENERS` `RwLock` is poisoned
#[cfg_attr(feature = "profiling", profiling::function)]
pub fn send_playback_event(update: &UpdateSession, playback: &Playback) {
    for listener in PLAYBACK_EVENT_LISTENERS.read().unwrap().iter() {
        listener(update, playback);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn a_queue_of_tracks_plays_and_round_trips() {
        let tracks = vec![create_test_track(1), create_test_track(2)];
        let items = queue_items(&tracks);
        assert!(items.iter().all(|item| item.as_track().is_some()));
        assert_eq!(
            items
                .iter()
                .map(|item| item.id().clone())
                .collect::<Vec<_>>(),
            vec![Id::Number(1), Id::Number(2)]
        );

        let played = queue_tracks(7, items.clone()).unwrap();
        assert_eq!(
            played
                .iter()
                .map(|track| track.id.clone())
                .collect::<Vec<_>>(),
            vec![Id::Number(1), Id::Number(2)]
        );
        assert_eq!(queue_items(&played), items);
        assert_eq!(queue_tracks(7, vec![]).unwrap(), vec![]);
    }

    #[test_log::test]
    fn a_queue_with_a_video_is_refused() {
        let mut items = queue_items(&[create_test_track(1)]);
        items.push(
            moosicbox_video_models::api::ApiVideo {
                video_id: Id::String("abc".into()),
                api_source: ApiSource::library(),
                ..Default::default()
            }
            .into(),
        );

        let error = queue_tracks(7, items).unwrap_err();
        assert!(
            matches!(
                &error,
                PlayerError::InvalidSession { session_id: 7, message } if message.contains("abc")
            ),
            "{error:?}"
        );
    }

    fn create_test_track(id: u64) -> Track {
        Track {
            id: id.into(),
            number: 1,
            title: format!("Track {id}"),
            duration: 180.0,
            album: "Test Album".to_string(),
            album_id: 1.into(),
            album_type: moosicbox_music_models::AlbumType::Lp,
            date_released: None,
            date_added: None,
            artist: "Test Artist".to_string(),
            artist_id: 1.into(),
            file: None,
            artwork: None,
            blur: false,
            explicit: false,
            bytes: 0,
            format: None,
            bit_depth: None,
            audio_bitrate: None,
            overall_bitrate: None,
            sample_rate: None,
            channels: None,
            track_source: moosicbox_music_models::TrackApiSource::Local,
            api_source: ApiSource::library(),
            sources: moosicbox_music_models::ApiSources::default(),
        }
    }

    fn playback_at(position: u16) -> Playback {
        let tracks = vec![
            create_test_track(1),
            create_test_track(2),
            create_test_track(3),
        ];
        Playback::new(
            tracks,
            Some(position),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        )
    }

    #[test_log::test]
    fn next_position_advances_until_the_end_without_repeat() {
        assert_eq!(next_position(&playback_at(0), RepeatMode::Off), Some(1));
        assert_eq!(next_position(&playback_at(2), RepeatMode::Off), None);
    }

    #[test_log::test]
    fn next_position_starts_over_when_repeating_all() {
        assert_eq!(next_position(&playback_at(1), RepeatMode::All), Some(2));
        assert_eq!(next_position(&playback_at(2), RepeatMode::All), Some(0));
    }

    #[test_log::test]
    fn next_position_stays_put_when_repeating_one() {
        assert_eq!(next_position(&playback_at(1), RepeatMode::One), Some(1));
        assert_eq!(next_position(&playback_at(2), RepeatMode::One), Some(2));
    }

    #[test_log::test]
    fn test_same_active_track_no_changes() {
        let tracks = vec![create_test_track(1), create_test_track(2)];
        let playback = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        // No position change, no tracks change
        assert!(same_active_track(None, None, &playback));
    }

    #[test_log::test]
    fn test_same_active_track_same_position_no_tracks() {
        let tracks = vec![create_test_track(1), create_test_track(2)];
        let playback = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        // Same position, no new tracks
        assert!(same_active_track(Some(0), None, &playback));
    }

    #[test_log::test]
    fn test_same_active_track_different_position_no_tracks() {
        let tracks = vec![create_test_track(1), create_test_track(2)];
        let playback = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        // Different position, no new tracks
        assert!(!same_active_track(Some(1), None, &playback));
    }

    #[test_log::test]
    fn test_same_active_track_same_track_at_position() {
        let tracks = vec![create_test_track(1), create_test_track(2)];
        let playback = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        // Same track at current position
        assert!(same_active_track(None, Some(&playback.tracks), &playback));
    }

    #[test_log::test]
    fn test_same_active_track_different_track_at_position() {
        let tracks = vec![create_test_track(1), create_test_track(2)];
        let playback = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        // Different track at current position
        let new_tracks = vec![create_test_track(3), create_test_track(2)];
        assert!(!same_active_track(None, Some(&new_tracks), &playback));
    }

    #[test_log::test]
    fn test_same_active_track_with_position_and_tracks() {
        let tracks = vec![
            create_test_track(1),
            create_test_track(2),
            create_test_track(3),
        ];
        let playback = Playback::new(
            tracks.clone(),
            Some(1),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        // Position 1, same track at position 1
        assert!(same_active_track(Some(1), Some(&tracks), &playback));

        // Position 2, different from playback position 1
        assert!(!same_active_track(Some(2), Some(&tracks), &playback));
    }

    #[test_log::test]
    fn same_active_track_tells_duplicates_apart_by_position() {
        // Track 1 is queued twice; the first one is playing.
        let tracks = vec![
            create_test_track(1),
            create_test_track(2),
            create_test_track(1),
        ];
        let playback = Playback::new(
            tracks.clone(),
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        // Choosing the other copy, with or without the (unchanged) queue, is a new entry
        assert!(!same_active_track(Some(2), None, &playback));
        assert!(!same_active_track(Some(2), Some(&tracks), &playback));
        assert!(same_active_track(Some(0), Some(&tracks), &playback));
    }

    #[test_log::test]
    fn same_active_track_follows_the_playing_entry_through_queue_edits() {
        let tracks = vec![
            create_test_track(1),
            create_test_track(2),
            create_test_track(3),
        ];
        let playback = Playback::new(
            tracks,
            Some(1),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        // The playing track moved to the front, with the position shifted along
        let moved = vec![
            create_test_track(2),
            create_test_track(1),
            create_test_track(3),
        ];
        assert!(same_active_track(Some(0), Some(&moved), &playback));

        // A different track ended up at the position
        assert!(!same_active_track(Some(1), Some(&moved), &playback));
    }

    #[test_log::test]
    fn test_playback_new_creates_valid_instance() {
        let tracks = vec![create_test_track(1)];
        let playback = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(0.8),
            PlaybackQuality::default(),
            123,
            "test-profile".to_string(),
            None,
        );

        assert_eq!(playback.session_id, 123);
        assert_eq!(playback.profile, "test-profile");
        assert_eq!(playback.tracks.len(), 1);
        assert!(!playback.playing);
        assert_eq!(playback.position, 0);
        assert!((playback.volume.load(std::sync::atomic::Ordering::SeqCst) - 0.8).abs() < 0.001);
        assert!((playback.progress - 0.0).abs() < 0.001);
    }

    #[test_log::test]
    fn test_playback_new_defaults_position_to_zero() {
        let tracks = vec![create_test_track(1)];
        let playback = Playback::new(
            tracks,
            None,
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        assert_eq!(playback.position, 0);
    }

    #[test_log::test]
    fn test_playback_to_api_playback_conversion() {
        let tracks = vec![create_test_track(1), create_test_track(2)];
        let mut playback = Playback::new(
            tracks,
            Some(1),
            AtomicF64::new(0.7),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );
        playback.playing = true;
        playback.progress = 45.5;

        let api_playback: ApiPlayback = playback.into();

        assert_eq!(api_playback.track_ids.len(), 2);
        assert_eq!(api_playback.track_ids[0], "1");
        assert_eq!(api_playback.track_ids[1], "2");
        assert!(api_playback.playing);
        assert_eq!(api_playback.position, 1);
        assert!((api_playback.seek - 45.5).abs() < 0.001);
    }

    #[test_log::test]
    fn test_playback_status_struct() {
        let status = PlaybackStatus { success: true };
        assert!(status.success);

        let status = PlaybackStatus { success: false };
        assert!(!status.success);
    }

    #[test_log::test]
    fn test_playback_type_default_is_default() {
        let playback_type = PlaybackType::default();
        assert!(matches!(playback_type, PlaybackType::Default));
    }

    #[test_log::test]
    fn test_playback_retry_options_constants() {
        assert_eq!(DEFAULT_SEEK_RETRY_OPTIONS.max_attempts, 10);
        assert_eq!(
            DEFAULT_SEEK_RETRY_OPTIONS.retry_delay,
            std::time::Duration::from_millis(100)
        );

        assert_eq!(DEFAULT_PLAYBACK_RETRY_OPTIONS.max_attempts, 10);
        assert_eq!(
            DEFAULT_PLAYBACK_RETRY_OPTIONS.retry_delay,
            std::time::Duration::from_millis(500)
        );
    }

    #[test_log::test]
    fn test_player_source_debug_format() {
        let source = PlayerSource::Local;
        let debug_str = format!("{source:?}");
        assert!(debug_str.contains("Local"));

        let source = PlayerSource::Remote {
            host: "http://localhost:8080".to_string(),
            query: None,
            headers: None,
        };
        let debug_str = format!("{source:?}");
        assert!(debug_str.contains("Remote"));
        assert!(debug_str.contains("localhost"));
    }

    #[test_log::test]
    fn test_set_service_port() {
        set_service_port(9876);
        assert_eq!(*SERVICE_PORT.read().unwrap(), Some(9876));
    }

    #[test_log::test]
    fn test_playback_handler_new_creates_valid_instance() {
        {
            #[derive(Debug)]
            struct MockPlayer;

            #[async_trait]
            impl Player for MockPlayer {
                async fn trigger_play(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_stop(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_seek(&self, _seek: f64) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_pause(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_resume(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
                    Ok(ApiPlaybackStatus {
                        active_playbacks: None,
                    })
                }
                fn get_source(&self) -> &PlayerSource {
                    &PlayerSource::Local
                }
            }

            let handler = PlaybackHandler::new(MockPlayer);
            assert!(handler.playback.read().unwrap().is_none());
            assert!(handler.output.is_none());
        }
    }

    #[test_log::test]
    fn test_player_error_display() {
        let error = PlayerError::NoPlayersPlaying;
        assert_eq!(error.to_string(), "No players playing");

        let error = PlayerError::TrackNotFound(42.into());
        assert!(error.to_string().contains("Track not found"));
        assert!(error.to_string().contains("42"));

        let error = PlayerError::PositionOutOfBounds(99);
        assert!(error.to_string().contains("Position out of bounds"));
        assert!(error.to_string().contains("99"));
    }

    #[test_log::test]
    fn test_trigger_playback_event_with_no_changes() {
        let tracks = vec![create_test_track(1)];
        let playback = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        );

        // Same playback state - should not trigger event
        trigger_playback_event(&playback, &playback);
        // No assertion needed - just verifying it doesn't panic
    }

    #[test_log::test]
    fn test_trigger_playback_event_with_playing_change() {
        let tracks = vec![create_test_track(1)];
        let mut playback1 = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        );
        playback1.playing = false;

        let mut playback2 = playback1.clone();
        playback2.playing = true;

        // Different playing state - should trigger event
        trigger_playback_event(&playback2, &playback1);
        // No assertion needed - just verifying it doesn't panic
    }

    #[test_log::test]
    fn test_trigger_playback_event_without_target_does_nothing() {
        let tracks = vec![create_test_track(1)];
        let playback = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None, // No playback target
        );

        let mut playback2 = playback.clone();
        playback2.playing = true;

        // Should return early without triggering
        trigger_playback_event(&playback2, &playback);
    }

    #[test_log::test]
    fn test_trigger_playback_event_with_position_change() {
        let tracks = vec![create_test_track(1), create_test_track(2)];
        let playback1 = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        );

        let mut playback2 = playback1.clone();
        playback2.position = 1;

        // Different position - should trigger event
        trigger_playback_event(&playback2, &playback1);
    }

    #[test_log::test]
    fn test_trigger_playback_event_with_volume_change() {
        let tracks = vec![create_test_track(1)];
        let playback1 = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        );

        let playback2 = playback1.clone();
        // Volume change larger than 0.001 threshold
        playback2
            .volume
            .store(0.5, std::sync::atomic::Ordering::SeqCst);

        // Different volume - should trigger event
        trigger_playback_event(&playback2, &playback1);
    }

    #[test_log::test]
    fn test_trigger_playback_event_volume_within_threshold_no_change() {
        let tracks = vec![create_test_track(1)];
        let playback1 = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        );

        let playback2 = playback1.clone();
        // Volume change smaller than 0.001 threshold - should not be detected as change
        playback2
            .volume
            .store(1.0005, std::sync::atomic::Ordering::SeqCst);

        // Volume within threshold - should NOT trigger event (returns early)
        trigger_playback_event(&playback2, &playback1);
    }

    #[test_log::test]
    fn test_trigger_playback_event_with_seek_change() {
        let tracks = vec![create_test_track(1)];
        let mut playback1 = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        );
        playback1.progress = 10.0;

        let mut playback2 = playback1.clone();
        // Progress change that results in different integer (seek is compared as usize)
        playback2.progress = 15.0;

        // Different seek/progress - should trigger event
        trigger_playback_event(&playback2, &playback1);
    }

    #[test_log::test]
    fn test_trigger_playback_event_seek_same_second_no_change() {
        let tracks = vec![create_test_track(1)];
        let mut playback1 = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        );
        playback1.progress = 10.3;

        let mut playback2 = playback1.clone();
        // Progress change within the same second (cast to usize)
        playback2.progress = 10.7;

        // Same second - should NOT trigger event (returns early due to has_change=false)
        trigger_playback_event(&playback2, &playback1);
    }

    #[cfg(feature = "format-flac")]
    #[test_log::test]
    fn test_trigger_playback_event_with_quality_change() {
        let tracks = vec![create_test_track(1)];
        let playback1 = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::new(moosicbox_music_models::AudioFormat::Source),
            1,
            "test".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        );

        let mut playback2 = playback1.clone();
        playback2.quality = PlaybackQuality::new(moosicbox_music_models::AudioFormat::Flac);

        // Different quality - should trigger event
        trigger_playback_event(&playback2, &playback1);
    }

    #[test_log::test]
    fn test_trigger_playback_event_with_tracks_change() {
        let tracks1 = vec![create_test_track(1)];
        let playback1 = Playback::new(
            tracks1,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        );

        let mut playback2 = playback1.clone();
        playback2.tracks = vec![create_test_track(1), create_test_track(2)];

        // Different tracks - should trigger event
        trigger_playback_event(&playback2, &playback1);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_handle_retry_success_on_first_try() {
        let call_count = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let call_count_clone = call_count.clone();

        let result: Result<i32, PlayerError> = handle_retry(
            Some(PlaybackRetryOptions {
                max_attempts: 3,
                retry_delay: std::time::Duration::from_millis(1),
            }),
            move || {
                let count = call_count_clone.clone();
                async move {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok::<i32, PlayerError>(42)
                }
            },
        )
        .await;

        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 42);
        assert_eq!(call_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn test_handle_retry_success_after_retries() {
        let call_count = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let call_count_clone = call_count.clone();

        let result: Result<i32, PlayerError> = handle_retry(
            Some(PlaybackRetryOptions {
                max_attempts: 5,
                retry_delay: std::time::Duration::from_millis(1),
            }),
            move || {
                let count = call_count_clone.clone();
                async move {
                    let current = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if current < 2 {
                        // Fail first two attempts
                        Err(PlayerError::RetryRequested)
                    } else {
                        // Succeed on third attempt
                        Ok::<i32, PlayerError>(42)
                    }
                }
            },
        )
        .await;

        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 42);
        // Should have been called 3 times (2 failures + 1 success)
        assert_eq!(call_count.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn test_handle_retry_exhausts_max_attempts() {
        let call_count = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let call_count_clone = call_count.clone();

        let result: Result<i32, PlayerError> = handle_retry(
            Some(PlaybackRetryOptions {
                max_attempts: 3,
                retry_delay: std::time::Duration::from_millis(1),
            }),
            move || {
                let count = call_count_clone.clone();
                async move {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    // Always fail
                    Err(PlayerError::RetryRequested)
                }
            },
        )
        .await;

        assert!(result.is_err());
        assert!(matches!(result, Err(PlayerError::RetryRequested)));
        // Should have been called max_attempts times
        assert_eq!(call_count.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_handle_retry_cancelled_returns_immediately() {
        let call_count = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let call_count_clone = call_count.clone();

        let result: Result<i32, PlayerError> = handle_retry(
            Some(PlaybackRetryOptions {
                max_attempts: 5,
                retry_delay: std::time::Duration::from_millis(1),
            }),
            move || {
                let count = call_count_clone.clone();
                async move {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    // Return Cancelled error - should not retry
                    Err(PlayerError::Cancelled)
                }
            },
        )
        .await;

        assert!(result.is_err());
        assert!(matches!(result, Err(PlayerError::Cancelled)));
        // Should have been called only once - cancellation doesn't retry
        assert_eq!(call_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_handle_retry_no_options_single_attempt() {
        let call_count = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let call_count_clone = call_count.clone();

        let result: Result<i32, PlayerError> = handle_retry(None, move || {
            let count = call_count_clone.clone();
            async move {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // Fail
                Err(PlayerError::RetryRequested)
            }
        })
        .await;

        assert!(result.is_err());
        // Without retry options, should only try once and fail
        assert_eq!(call_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test_log::test]
    fn test_same_active_track_with_empty_tracks() {
        let playback = Playback::new(
            vec![],
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        // Empty tracks list should handle gracefully
        assert!(same_active_track(None, None, &playback));
        assert!(same_active_track(None, Some(&[]), &playback));
    }

    #[test_log::test]
    fn test_same_active_track_position_out_of_bounds() {
        let tracks = vec![create_test_track(1)];
        let playback = Playback::new(
            tracks.clone(),
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        // When position (5) is out of bounds in provided tracks, tracks.get(5) returns None
        // But playback has position 0, so playback.tracks.get(0) returns Some(track)
        // Comparison is: None == Some(track) => false (tracks differ)
        assert!(!same_active_track(Some(5), Some(&tracks), &playback));
    }

    #[test_log::test]
    fn test_playback_abort_token_starts_uncancelled() {
        let tracks = vec![create_test_track(1)];
        let playback = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        assert!(!playback.abort.is_cancelled());
    }

    #[test_log::test]
    fn test_playback_abort_token_can_be_cancelled() {
        let tracks = vec![create_test_track(1)];
        let playback = Playback::new(
            tracks,
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );

        assert!(!playback.abort.is_cancelled());
        playback.abort.cancel();
        assert!(playback.abort.is_cancelled());
    }

    #[test_log::test]
    fn test_player_error_variants_display() {
        // Test additional error variants to ensure they display correctly
        let error = PlayerError::UnsupportedFormat(moosicbox_music_models::AudioFormat::Source);
        assert!(error.to_string().contains("Format not supported"));

        let error = PlayerError::Seek("seek failed".to_string());
        assert!(error.to_string().contains("Failed to seek"));
        assert!(error.to_string().contains("seek failed"));

        let error = PlayerError::InvalidSession {
            session_id: 123,
            message: "invalid".to_string(),
        };
        assert!(error.to_string().contains("123"));
        assert!(error.to_string().contains("invalid"));

        let error = PlayerError::MissingSessionId;
        assert!(error.to_string().contains("Missing session ID"));

        let error = PlayerError::MissingProfile;
        assert!(error.to_string().contains("Missing profile"));

        let error = PlayerError::InvalidState;
        assert!(error.to_string().contains("Invalid state"));

        let error = PlayerError::InvalidSource;
        assert!(error.to_string().contains("Invalid source"));

        let error = PlayerError::Cancelled;
        assert!(error.to_string().contains("cancelled"));

        let error = PlayerError::RetryRequested;
        assert!(error.to_string().contains("retry"));
    }

    #[test_log::test]
    fn test_playback_handler_with_playback_sets_playback() {
        {
            #[derive(Debug)]
            struct MockPlayer;

            #[async_trait]
            impl Player for MockPlayer {
                async fn trigger_play(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_stop(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_seek(&self, _seek: f64) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_pause(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_resume(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
                    Ok(ApiPlaybackStatus {
                        active_playbacks: None,
                    })
                }
                fn get_source(&self) -> &PlayerSource {
                    &PlayerSource::Local
                }
            }

            let shared_playback = Arc::new(std::sync::RwLock::new(Some(Playback::new(
                vec![create_test_track(1)],
                Some(0),
                AtomicF64::new(1.0),
                PlaybackQuality::default(),
                1,
                "test".to_string(),
                None,
            ))));

            let handler = PlaybackHandler::new(MockPlayer).with_playback(shared_playback.clone());

            // Verify the playback was set
            assert!(handler.playback.read().unwrap().is_some());

            // Verify it's the same Arc (shared reference)
            assert!(Arc::ptr_eq(&handler.playback, &shared_playback));
        }
    }

    #[test_log::test]
    fn test_playback_handler_with_output_sets_output() {
        {
            #[derive(Debug)]
            struct MockPlayer;

            #[async_trait]
            impl Player for MockPlayer {
                async fn trigger_play(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_stop(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_seek(&self, _seek: f64) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_pause(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_resume(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
                    Ok(ApiPlaybackStatus {
                        active_playbacks: None,
                    })
                }
                fn get_source(&self) -> &PlayerSource {
                    &PlayerSource::Local
                }
            }

            let handler = PlaybackHandler::new(MockPlayer);
            assert!(handler.output.is_none());

            let output: Option<Arc<std::sync::Mutex<AudioOutputInfo>>> = None;
            let handler = handler.with_output(output);
            assert!(handler.output.is_none());
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_track_url_with_remote_source() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id = 42.into();
            let api_source = ApiSource::library();
            let player_source = PlayerSource::Remote {
                host: "http://example.com:8080".to_string(),
                query: None,
                headers: None,
            };
            let format = PlaybackQuality::default();
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Low);

            let (url, headers) = get_track_url(
                &track_id,
                &api_source,
                &player_source,
                format,
                quality,
                false,
            )
            .await
            .expect("Failed to get track URL");

            // Should construct a URL with the remote host
            assert!(url.starts_with("http://example.com:8080/files/track"));
            assert!(url.contains("trackId=42"));
            assert!(url.contains("quality=LOW"));
            // Headers should be None when not provided
            assert!(headers.is_none());
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_track_url_with_remote_source_and_query_params() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id = 123.into();
            let api_source = ApiSource::library();

            let mut query = std::collections::BTreeMap::new();
            query.insert("customParam".to_string(), "customValue".to_string());

            let player_source = PlayerSource::Remote {
                host: "http://music.local:9000".to_string(),
                query: Some(query),
                headers: None,
            };
            let format = PlaybackQuality::default();
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Highest);

            let (url, _headers) = get_track_url(
                &track_id,
                &api_source,
                &player_source,
                format,
                quality,
                false,
            )
            .await
            .expect("Failed to get track URL");

            // Should include custom query params
            assert!(url.contains("customParam=customValue"));
            assert!(url.contains("trackId=123"));
            assert!(url.contains("quality=HIGHEST"));
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn remote_request_headers_replace_the_ones_a_player_was_made_with() {
        let host = "http://refreshed-token.server";
        let player_source = PlayerSource::Remote {
            host: format!("{host}/"),
            query: None,
            headers: Some(BTreeMap::from([
                ("moosicbox-profile".to_string(), "profile".to_string()),
                ("authorization".to_string(), "expired".to_string()),
            ])),
        };
        let headers = || async {
            get_track_url(
                &1.into(),
                &ApiSource::library(),
                &player_source,
                PlaybackQuality::default(),
                moosicbox_music_api::models::MediaQualityRequest::audio_only(
                    moosicbox_music_api::models::AudioQualityTier::Low,
                ),
                false,
            )
            .await
            .unwrap()
            .1
            .unwrap()
        };

        set_remote_request_headers(
            host,
            Some(BTreeMap::from([(
                "Authorization".to_string(),
                "fresh".to_string(),
            )])),
        );
        assert_eq!(
            headers().await,
            BTreeMap::from([
                ("Authorization".to_string(), "fresh".to_string()),
                ("moosicbox-profile".to_string(), "profile".to_string()),
            ])
        );

        set_remote_request_headers(&format!("{host}/"), None);
        assert_eq!(
            headers().await.get("authorization").map(String::as_str),
            Some("expired")
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_track_url_with_remote_source_and_headers() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id = 456.into();
            let api_source = ApiSource::library();

            let mut headers = std::collections::BTreeMap::new();
            headers.insert("moosicbox-profile".to_string(), "test-profile".to_string());

            let player_source = PlayerSource::Remote {
                host: "http://remote.server".to_string(),
                query: None,
                headers: Some(headers),
            };
            let format = PlaybackQuality::default();
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Low);

            let (url, returned_headers) = get_track_url(
                &track_id,
                &api_source,
                &player_source,
                format,
                quality,
                false,
            )
            .await
            .expect("Failed to get track URL");

            // Headers should be returned
            assert!(returned_headers.is_some());
            let headers = returned_headers.unwrap();
            assert_eq!(
                headers.get("moosicbox-profile"),
                Some(&"test-profile".to_string())
            );

            // Profile should be included in URL when header is present
            assert!(url.contains("moosicboxProfile=test-profile"));
        }
    }

    #[cfg(feature = "format-flac")]
    #[test_log::test(switchy_async::test)]
    async fn test_get_track_url_with_non_source_format() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id = 789.into();
            let api_source = ApiSource::library();
            let player_source = PlayerSource::Remote {
                host: "http://test.host".to_string(),
                query: None,
                headers: None,
            };
            let format = PlaybackQuality::new(moosicbox_music_models::AudioFormat::Flac);
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Low);

            let (url, _headers) = get_track_url(
                &track_id,
                &api_source,
                &player_source,
                format,
                quality,
                false,
            )
            .await
            .expect("Failed to get track URL");

            // Should include format when not Source
            assert!(url.contains("format=FLAC"));
            assert!(!url.contains("bitrate="));
            assert!(!url.contains("compressionLevel="));
        }
    }

    #[cfg(all(feature = "format-flac", feature = "format-mp3"))]
    #[test_log::test(switchy_async::test)]
    async fn test_get_track_url_carries_the_bitrate_and_compression_level() {
        let player_source = PlayerSource::Remote {
            host: "http://test.host".to_string(),
            query: None,
            headers: None,
        };
        let track_id = Id::Number(5);
        let api_source = ApiSource::library();
        let url = |quality| {
            get_track_url(
                &track_id,
                &api_source,
                &player_source,
                quality,
                moosicbox_music_api::models::MediaQualityRequest::audio_only(
                    moosicbox_music_api::models::AudioQualityTier::Low,
                ),
                false,
            )
        };

        let (mp3, _) = url(
            PlaybackQuality::new(moosicbox_music_models::AudioFormat::Mp3).with_bitrate(Some(192)),
        )
        .await
        .unwrap();
        assert!(mp3.contains("format=MP3"), "{mp3}");
        assert!(mp3.contains("bitrate=192"), "{mp3}");

        let (flac, _) = url(
            PlaybackQuality::new(moosicbox_music_models::AudioFormat::Flac)
                .with_compression_level(Some(8)),
        )
        .await
        .unwrap();
        assert!(flac.contains("format=FLAC"), "{flac}");
        assert!(flac.contains("compressionLevel=8"), "{flac}");
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_track_url_with_source_format_omits_format_param() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id = 111.into();
            let api_source = ApiSource::library();
            let player_source = PlayerSource::Remote {
                host: "http://test.host".to_string(),
                query: None,
                headers: None,
            };
            let format = PlaybackQuality::new(moosicbox_music_models::AudioFormat::Source);
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Low);

            let (url, _headers) = get_track_url(
                &track_id,
                &api_source,
                &player_source,
                format,
                quality,
                false,
            )
            .await
            .expect("Failed to get track URL");

            // Should NOT include format when it's Source
            assert!(!url.contains("format="));
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_track_url_library_source_omits_source_param() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id = 222.into();
            let api_source = ApiSource::library();
            let player_source = PlayerSource::Remote {
                host: "http://test.host".to_string(),
                query: None,
                headers: None,
            };
            let format = PlaybackQuality::default();
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Low);

            let (url, _headers) = get_track_url(
                &track_id,
                &api_source,
                &player_source,
                format,
                quality,
                false,
            )
            .await
            .expect("Failed to get track URL");

            // Should NOT include source when it's library
            assert!(!url.contains("source="));
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_track_url_with_local_source() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            // Set up SERVICE_PORT for local source
            set_service_port(8765);

            let track_id = 333.into();
            let api_source = ApiSource::library();
            let player_source = PlayerSource::Local;
            let format = PlaybackQuality::default();
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Lossless);

            let (url, headers) = get_track_url(
                &track_id,
                &api_source,
                &player_source,
                format,
                quality,
                false,
            )
            .await
            .expect("Failed to get track URL");

            // Should use local IP and configured port
            assert!(url.starts_with("http://127.0.0.1:8765/files/track"));
            assert!(url.contains("trackId=333"));
            assert!(url.contains("quality=LOSSLESS"));
            // Headers should be None for local source
            assert!(headers.is_none());
        }
    }

    #[test_log::test]
    fn test_on_playback_event_registers_listener() {
        {
            use std::sync::atomic::AtomicBool;

            // Define the listener function first (before any statements)
            fn test_listener(_update: &UpdateSession, _playback: &Playback) {
                {
                    static LISTENER_CALLED: AtomicBool = AtomicBool::new(false);
                    LISTENER_CALLED.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }

            on_playback_event(test_listener);

            // Create playback with a target (required for events to fire)
            let tracks = vec![create_test_track(1)];
            let mut playback1 = Playback::new(
                tracks,
                Some(0),
                AtomicF64::new(1.0),
                PlaybackQuality::default(),
                1,
                "test".to_string(),
                Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
            );
            playback1.playing = false;

            let mut playback2 = playback1.clone();
            playback2.playing = true;

            // Trigger event which should call our registered listener
            trigger_playback_event(&playback2, &playback1);
        }

        // The listener was registered and can be called - this test verifies registration works
    }

    #[test_log::test]
    fn test_send_playback_event_calls_all_registered_listeners() {
        {
            // Define the listener function first (before any statements)
            fn counter_listener(_update: &UpdateSession, _playback: &Playback) {
                // This function is registered as a listener
            }

            // Note: Since PLAYBACK_EVENT_LISTENERS is global and we can't easily clear it,
            // we just verify that registering and calling works. The call count will include
            // any previously registered listeners from other tests.
            let initial_count = PLAYBACK_EVENT_LISTENERS.read().unwrap().len();

            on_playback_event(counter_listener);

            // Verify registration increased the count
            assert_eq!(
                PLAYBACK_EVENT_LISTENERS.read().unwrap().len(),
                initial_count + 1
            );
        }
    }

    #[test_log::test]
    fn test_playback_handler_new_boxed() {
        {
            #[derive(Debug)]
            struct TestPlayer;

            #[async_trait]
            impl Player for TestPlayer {
                async fn trigger_play(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_stop(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_seek(&self, _seek: f64) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_pause(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_resume(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
                    Ok(ApiPlaybackStatus {
                        active_playbacks: None,
                    })
                }
                fn get_source(&self) -> &PlayerSource {
                    &PlayerSource::Local
                }
            }

            let boxed_player: Box<dyn Player + Sync> = Box::new(TestPlayer);
            let handler = PlaybackHandler::new_boxed(boxed_player);

            // Verify it was created correctly
            assert!(handler.playback.read().unwrap().is_none());
            assert!(handler.output.is_none());

            // Verify player_status works through the handler
            let status = handler
                .player
                .player_status()
                .expect("Failed to get status");
            assert!(status.active_playbacks.is_none());
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_play_playback_advances_position_and_resets_seek_on_track_end() {
        {
            use std::sync::Mutex;

            static EVENTS: LazyLock<Mutex<Vec<UpdateSession>>> =
                LazyLock::new(|| Mutex::new(Vec::new()));

            fn record_event(update: &UpdateSession, _playback: &Playback) {
                EVENTS.lock().unwrap().push(update.clone());
            }

            #[derive(Debug)]
            struct AdvancingPlayer {
                playback: Arc<RwLock<Option<Playback>>>,
            }

            #[async_trait]
            impl Player for AdvancingPlayer {
                async fn trigger_play(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
                    if let Some(playback) = self.playback.write().unwrap().as_mut() {
                        playback.progress = 120.0;
                    }
                    Ok(())
                }
                async fn trigger_stop(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_seek(&self, _seek: f64) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_pause(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_resume(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
                    Ok(ApiPlaybackStatus {
                        active_playbacks: None,
                    })
                }
                fn get_source(&self) -> &PlayerSource {
                    &PlayerSource::Local
                }
            }

            on_playback_event(record_event);

            let playback_slot = Arc::new(RwLock::new(None));
            let mut handler = PlaybackHandler::new(AdvancingPlayer {
                playback: Arc::clone(&playback_slot),
            })
            .with_playback(Arc::clone(&playback_slot));

            let session_id = 777_001;
            let tracks = vec![
                Track {
                    id: Id::Number(1),
                    ..Track::default()
                },
                Track {
                    id: Id::Number(2),
                    ..Track::default()
                },
            ];

            handler
                .play_tracks(
                    session_id,
                    "master".to_string(),
                    tracks,
                    Some(0),
                    None,
                    Some(1.0),
                    PlaybackQuality::default(),
                    Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
                    None,
                )
                .await
                .expect("play_tracks should succeed");

            for _ in 0..100 {
                let done = handler
                    .playback
                    .read()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|p| !p.playing && p.position == 1);
                if done {
                    break;
                }
                switchy_async::time::sleep(std::time::Duration::from_millis(5)).await;
            }

            let rollover = EVENTS
                .lock()
                .unwrap()
                .iter()
                .find(|event| event.session_id == session_id && event.position == Some(1))
                .cloned();
            let rollover = rollover.expect("expected rollover UpdateSession for position 1");
            assert_eq!(rollover.seek, Some(0.0));
        }
    }

    #[cfg(feature = "format-flac")]
    #[test_log::test(switchy_async::test)]
    async fn changing_quality_while_playing_restarts_the_track_where_it_is() {
        {
            #[derive(Debug)]
            struct RecordingPlayer {
                plays: Arc<std::sync::Mutex<Vec<Option<f64>>>>,
            }

            #[async_trait]
            impl Player for RecordingPlayer {
                async fn trigger_play(&self, seek: Option<f64>) -> Result<(), PlayerError> {
                    self.plays.lock().unwrap().push(seek);
                    std::future::pending().await
                }
                async fn trigger_stop(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_seek(&self, _seek: f64) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_pause(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                async fn trigger_resume(&self) -> Result<(), PlayerError> {
                    Ok(())
                }
                fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
                    Ok(ApiPlaybackStatus {
                        active_playbacks: None,
                    })
                }
                fn get_source(&self) -> &PlayerSource {
                    &PlayerSource::Local
                }
            }

            let plays = Arc::new(std::sync::Mutex::new(vec![]));
            let mut handler = PlaybackHandler::new(RecordingPlayer {
                plays: Arc::clone(&plays),
            });

            let mut playback = Playback::new(
                vec![create_test_track(1), create_test_track(2)],
                Some(0),
                AtomicF64::new(1.0),
                PlaybackQuality::default(),
                1,
                "test".to_string(),
                None,
            );
            playback.playing = true;
            playback.progress = 42.0;
            handler.playback.write().unwrap().replace(playback);

            let flac = PlaybackQuality::new(moosicbox_music_models::AudioFormat::Flac);
            let update = |handler: &mut PlaybackHandler, quality| {
                let mut handler = handler.clone();
                async move {
                    handler
                        .update_playback(
                            true, None, None, None, None, None, None, None, quality, None, None,
                            None, false, None,
                        )
                        .await
                }
            };

            // The same quality again leaves the track alone
            update(&mut handler, Some(PlaybackQuality::default()))
                .await
                .unwrap();
            // A new quality plays the track again from where it was
            update(&mut handler, Some(flac)).await.unwrap();

            for _ in 0..100 {
                if !plays.lock().unwrap().is_empty() {
                    break;
                }
                switchy_async::time::sleep(std::time::Duration::from_millis(5)).await;
            }

            assert_eq!(*plays.lock().unwrap(), vec![Some(42.0)]);
            let playback = handler.playback.read().unwrap().clone().unwrap();
            assert_eq!(playback.quality, flac);
            assert_eq!(playback.position, 0);
            assert!(playback.playing);
        }
    }
}
