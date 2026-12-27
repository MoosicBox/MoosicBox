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
//! * [`PlaybackHandler`] - Manages playback of media items (tracks and videos) and albums
//! * [`Player`] - Trait for implementing custom playback players
//! * [`Playback`] - Represents an active playback session
//! * [`PlayerError`] - Error types for player operations
//!
//! # Examples
//!
//! ```rust,no_run
//! # use moosicbox_player::{PlaybackHandler, Player};
//! # use moosicbox_music_models::{Track, PlaybackQuality};
//! # use moosicbox_media_models::MediaItem;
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
//! #     fn get_source(&self) -> moosicbox_player::PlayerSource { unimplemented!() }
//! # }
//! # let player = MyPlayer;
//! # let session_id = 1;
//! # let profile = "default".to_string();
//! # let track = Track::default();
//! # let quality = PlaybackQuality::default();
//! # let media_quality = moosicbox_music_api::models::MediaQualityRequest::default();
//! // Create a playback handler with a custom player implementation
//! let mut handler = PlaybackHandler::new(player);
//!
//! // Play a track (or any media item, such as a video)
//! handler.play_item(
//!     session_id,
//!     profile,
//!     MediaItem::Track(track),
//!     None,           // seek position
//!     Some(0.8),      // volume
//!     quality,
//!     media_quality,  // the quality to resolve its source at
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
use moosicbox_media_models::{ApiMediaItem, MediaItem, Playable as _};
use moosicbox_music_api::{
    MusicApi,
    models::{MediaQualityRequest, MediaRef},
};
use moosicbox_music_models::{AudioFormat, PlaybackQuality, id::Id};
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
    /// The device playing the audio refused, or stopped answering. The player has already
    /// waited for it, so this isn't retried.
    #[error("{0}")]
    Renderer(String),
    /// The current item can't be played, or not to its end. Its player has already done what
    /// it can, so this isn't retried: it is reported, and the next item plays.
    #[error("{0}")]
    Item(String),
    /// The server of the current item can't be reached. Its player has already asked it for
    /// a while, so this isn't retried: playback stops where it is, to be played on later.
    #[error("{0}")]
    Unreachable(String),
    /// The audio output is gone, or not there. This isn't retried: playback stops where it
    /// is, to be played on when the output is back. Also what listeners are told when
    /// playback goes on with other outputs.
    #[error("{0}")]
    Output(String),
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

/// Represents an active playback session.
#[derive(Debug, Clone)]
pub struct Playback {
    /// Unique identifier for this playback session
    pub id: u64,
    /// Session ID this playback belongs to
    pub session_id: u64,
    /// Profile name for this playback
    pub profile: String,
    /// The media items in the playback queue (tracks and videos)
    pub items: Vec<MediaItem>,
    /// Whether playback is currently active
    pub playing: bool,
    /// Current position in the queue
    pub position: u16,
    /// Audio quality settings for playback (what the server transcodes to)
    pub quality: PlaybackQuality,
    /// The quality to resolve each item's source at: the session's request. Players play
    /// audio only, so its audio tier is what they ask for (see [`Self::source_quality`])
    pub media_quality: MediaQualityRequest,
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
    /// Creates a new playback session, resolving sources at the default
    /// [`MediaQualityRequest`] (see [`Self::with_media_quality`]).
    #[must_use]
    pub fn new(
        items: Vec<MediaItem>,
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
            items,
            playing: false,
            position: position.unwrap_or_default(),
            quality,
            media_quality: MediaQualityRequest::default(),
            progress: 0.0,
            volume: Arc::new(volume),
            playback_target,
            abort: CancellationToken::new(),
        }
    }

    /// This playback resolving its sources at `media_quality`.
    #[must_use]
    pub const fn with_media_quality(mut self, media_quality: MediaQualityRequest) -> Self {
        self.media_quality = media_quality;
        self
    }

    /// The item at the current position, if there is one.
    #[must_use]
    pub fn current_item(&self) -> Option<&MediaItem> {
        self.items.get(usize::from(self.position))
    }

    /// What players ask the server to resolve sources at: the session's audio tier, and no
    /// video (players demux and play audio only).
    #[must_use]
    pub const fn source_quality(&self) -> MediaQualityRequest {
        MediaQualityRequest::audio_only(self.media_quality.audio)
    }
}

/// API representation of a playback session.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiPlayback {
    /// The items in the playback queue
    pub items: Vec<MediaRef>,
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
            items: value.items.iter().map(MediaItem::media_ref).collect(),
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

/// Constructs the URL for streaming a media item from the server (`/files/media`).
///
/// This function builds the complete URL for accessing an item's audio stream,
/// including query parameters for its kind, id, and source, the format to transcode to,
/// the quality to resolve its source at, and authentication. `profile` is the
/// `MoosicBox` profile the item is played in: it is sent as the `moosicbox-profile`
/// header (and the `moosicboxProfile` query parameter, for URLs handed to other devices)
/// unless the player source's headers already name one. A
/// [`PlayerSource::Local`] has no headers of its own, so playing on this process's own
/// server needs it.
///
/// # Panics
///
/// * If the `SERVICE_PORT` or `REMOTE_REQUEST_HEADERS` `RwLock` is poisoned
///
/// # Errors
///
/// * If an HTTP request fails
#[allow(clippy::unused_async)]
pub async fn get_media_url(
    media: &MediaRef,
    player_source: &PlayerSource,
    profile: Option<&str>,
    format: PlaybackQuality,
    quality: MediaQualityRequest,
    use_local_network_ip: bool,
) -> Result<(String, Option<BTreeMap<String, String>>), PlayerError> {
    Ok(media_route_url(
        "/files/media",
        media,
        player_source,
        profile,
        format,
        quality,
        use_local_network_ip,
    ))
}

/// Asks the server to resolve `media`'s stream at `quality` ahead of playing it.
///
/// `POST /files/media/prefetch` resolves it into the server's source cache, so the
/// request that plays it starts at once: a server resolving a `YouTube` video's stream
/// runs yt-dlp, which takes a few seconds. `profile` is the profile it plays in (see
/// [`get_media_url`]).
///
/// # Panics
///
/// * If the `SERVICE_PORT` or `REMOTE_REQUEST_HEADERS` `RwLock` is poisoned
///
/// # Errors
///
/// * If the request fails, or the server can't resolve the item
pub async fn prefetch_media(
    media: &MediaRef,
    player_source: &PlayerSource,
    profile: Option<&str>,
    quality: MediaQualityRequest,
) -> Result<(), PlayerError> {
    let (url, headers) = media_route_url(
        "/files/media/prefetch",
        media,
        player_source,
        profile,
        PlaybackQuality::new(AudioFormat::Source),
        quality,
        false,
    );
    let mut request = CLIENT.post(&url);
    for (name, value) in headers.unwrap_or_default() {
        request = request.header(&name, &value);
    }
    let response = request.send().await?;
    let status = response.status();
    if !status.is_success() {
        return Err(PlayerError::Playback(format!(
            "The server could not resolve {media} ahead of playing it: {}",
            u16::from(status)
        )));
    }
    Ok(())
}

/// Starts resolving the item playback moves to after the one at its position, unless it
/// plays from a local file (see [`prefetch_media`]). Failing is only logged: the item is
/// resolved again when it plays.
fn prefetch_next(playback: &Playback, repeat: RepeatMode, player_source: &PlayerSource) {
    let Some(next) = item_to_prefetch(playback, repeat) else {
        return;
    };
    let media = next.media_ref();
    let source = player_source.clone();
    let profile = playback.profile.clone();
    let quality = playback.source_quality();
    switchy_async::runtime::Handle::current().spawn_with_name(
        "player: prefetch the next item",
        async move {
            match prefetch_media(&media, &source, Some(&profile), quality).await {
                Ok(()) => log::debug!("prefetch_next: resolved {media} ahead"),
                Err(error) => log::debug!("prefetch_next: {media}: {error}"),
            }
        },
    );
}

/// `headers` with the `moosicbox-profile` header set to `profile`, unless they name a
/// profile already (a remote source's own headers win).
fn with_profile_header(
    headers: Option<BTreeMap<String, String>>,
    profile: Option<&str>,
) -> Option<BTreeMap<String, String>> {
    let Some(profile) = profile else {
        return headers;
    };
    let mut headers = headers.unwrap_or_default();
    headers
        .entry("moosicbox-profile".to_string())
        .or_insert_with(|| profile.to_string());
    Some(headers)
}

/// The item playback moves to after the one at its position, when it is another entry
/// that doesn't play from a local file: the one whose stream is worth resolving ahead.
fn item_to_prefetch(playback: &Playback, repeat: RepeatMode) -> Option<&MediaItem> {
    next_position(playback, repeat)
        .filter(|next| *next != playback.position)
        .and_then(|next| playback.items.get(usize::from(next)))
        .filter(|next| session::local_file(next).is_none())
}

/// The URL of the server's `route` for `media` (see [`get_media_url`]), and the headers
/// to request it with.
#[allow(clippy::too_many_lines)]
fn media_route_url(
    route: &str,
    media: &MediaRef,
    player_source: &PlayerSource,
    profile: Option<&str>,
    format: PlaybackQuality,
    quality: MediaQualityRequest,
    use_local_network_ip: bool,
) -> (String, Option<BTreeMap<String, String>>) {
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
    let headers = with_profile_header(headers, profile);

    let query_params = {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());

        if let Some(query) = query {
            for (key, value) in query {
                serializer.append_pair(key, value);
            }
        }

        serializer
            .append_pair("type", media.kind.as_ref())
            .append_pair("id", &media.id.to_string())
            .append_pair("quality", quality.audio.as_ref());
        if quality.video.wants_video() {
            serializer.append_pair("video", &quality.video.to_string());
        }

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
        let api_source = media.api_source();
        if !api_source.is_library() {
            serializer.append_pair("source", api_source.as_ref());
        }

        serializer.finish()
    };

    let query_string = format!("?{query_params}");

    (format!("{host}{route}{query_string}"), headers)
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
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// The ID of the playback that went on to its current item by itself, and the item it
    /// went on from: who edits the queue may not know yet
    went_on_from: Arc<std::sync::Mutex<Option<(u64, MediaRef)>>>,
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
            went_on_from: Arc::default(),
        }
    }

    /// Sets how playback repeats, taking effect when the current track
    /// finishes.
    ///
    /// # Panics
    ///
    /// * If the repeat mode lock is poisoned
    pub fn set_repeat(&self, repeat: RepeatMode) {
        let previous = std::mem::replace(&mut *self.repeat.write().unwrap(), repeat);
        if previous != repeat {
            self.player.after_repeat_change();
        }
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
    /// including its queue, position, volume, source quality, and playback target.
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
                Some(session.playlist.items.into_iter().map(Into::into).collect()),
                None,
                Some(session.media_quality),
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
    /// This updates the playback state to match the provided session from the database
    /// (its queue, position, progress, and volume), applying the position, seek, and
    /// volume of the `UpdateSession` it's made for. It is left not playing, whatever the
    /// session or the update say: a new handler plays nothing yet, and the update it's
    /// made for, applied next, starts it. Seeded as playing, that update would find
    /// nothing to start (a server's player made for a session restored after a restart,
    /// or for its first play). The session's progress is kept only while the update
    /// stays on the session's item.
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
                Some(false),
                init.position.or(session.position),
                init.seek.or_else(|| {
                    init.position
                        .is_none_or(|position| Some(position) == session.position)
                        .then_some(session.seek)
                        .flatten()
                }),
                init.volume.or(session.volume),
                Some(session.playlist.items.into_iter().map(Into::into).collect()),
                None,
                Some(init.media_quality.unwrap_or(session.media_quality)),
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
        media_quality: MediaQualityRequest,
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

        self.play_items(
            session_id,
            profile,
            tracks.into_iter().map(MediaItem::Track).collect(),
            position,
            seek,
            volume,
            quality,
            media_quality,
            playback_target,
            retry_options,
        )
        .await
    }

    /// Plays a single media item (a track or a video).
    ///
    /// Begins playback of the specified item with optional seek position and volume settings.
    ///
    /// # Errors
    ///
    /// * If failed to play the item
    #[allow(clippy::too_many_arguments)]
    pub async fn play_item(
        &mut self,
        session_id: u64,
        profile: String,
        item: MediaItem,
        seek: Option<f64>,
        volume: Option<f64>,
        quality: PlaybackQuality,
        media_quality: MediaQualityRequest,
        playback_target: Option<PlaybackTarget>,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        self.play_items(
            session_id,
            profile,
            vec![item],
            None,
            seek,
            volume,
            quality,
            media_quality,
            playback_target,
            retry_options,
        )
        .await
    }

    /// Plays multiple media items in sequence.
    ///
    /// Begins playback of the specified items with optional starting position,
    /// seek offset, and volume settings. If a playback is already active, it will
    /// be stopped before starting the new one.
    ///
    /// # Panics
    ///
    /// * If the `playback` `RwLock` is poisoned
    ///
    /// # Errors
    ///
    /// * If failed to play the items
    /// * If failed to stop an existing playback
    #[allow(clippy::too_many_arguments)]
    pub async fn play_items(
        &mut self,
        session_id: u64,
        profile: String,
        items: Vec<MediaItem>,
        position: Option<u16>,
        seek: Option<f64>,
        volume: Option<f64>,
        quality: PlaybackQuality,
        media_quality: MediaQualityRequest,
        playback_target: Option<PlaybackTarget>,
        retry_options: Option<PlaybackRetryOptions>,
    ) -> Result<(), PlayerError> {
        let playback = { self.playback.read().unwrap().clone() };

        // It stays as loud as it was
        let volume_before = playback
            .as_ref()
            .map(|playback| playback.volume.load(std::sync::atomic::Ordering::SeqCst));

        if let Some(playback) = playback {
            log::debug!("Stopping existing playback {}", playback.id);
            self.stop(retry_options).await?;
        }

        {
            let playback = Playback::new(
                items,
                position,
                AtomicF64::new(volume.or(volume_before).unwrap_or(1.0)),
                quality,
                session_id,
                profile,
                playback_target,
            )
            .with_media_quality(media_quality);

            self.playback.write().unwrap().replace(playback);
        }

        let volume_set = self.change_volume(volume).await;
        let played = self.play_playback(seek, retry_options).await;
        self.both(played, volume_set)
    }

    /// Has the player set the volume of the playback, if `volume` was asked for.
    async fn change_volume(&self, volume: Option<f64>) -> Result<(), PlayerError> {
        match volume {
            Some(volume) => self.player.trigger_volume(volume).await,
            None => Ok(()),
        }
    }

    /// The result of an update that did something and set the volume: neither keeps the
    /// other from being done. When both failed, the listeners are told of the volume.
    fn both(
        &self,
        done: Result<(), PlayerError>,
        volume_set: Result<(), PlayerError>,
    ) -> Result<(), PlayerError> {
        if done.is_ok() {
            return volume_set;
        }
        if let Err(error) = volume_set {
            self.report_error(&error);
        }
        done
    }

    /// Starts playback for the current playback session.
    ///
    /// This internal method initiates playback of all items in the session's queue,
    /// automatically advancing through them until completion or cancellation.
    ///
    /// # Panics
    ///
    /// * If the `playback` `RwLock` is poisoned
    ///
    /// # Errors
    ///
    /// * If failed to play the existing playback
    #[allow(clippy::too_many_lines)]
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

            if playback.items.is_empty() {
                log::debug!("No items to play for {playback:?}");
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
            "Playing playback: position={} items={:?}",
            playback.position,
            playback
                .items
                .iter()
                .map(|item| item.media_ref().to_string())
                .collect::<Vec<_>>()
        );

        let mut player = self.clone();

        switchy_async::runtime::Handle::current().spawn_with_name(
            "player: Play playback",
            async move {
                let mut seek = seek;
                // The items in a row that couldn't be played
                let mut failed = 0;

                let mut playback = player
                    .playback
                    .read()
                    .unwrap()
                    .clone()
                    .ok_or(PlayerError::NoPlayersPlaying)?;

                #[allow(clippy::redundant_pub_crate)]
                while playback.playing && (playback.position as usize) < playback.items.len() {
                    let item = playback.items[playback.position as usize].media_ref();
                    log::debug!("play_playback: item={item} seek={seek:?}");

                    let seek = if seek.is_some() { seek.take() } else { None };

                    // The next item's stream resolves while this one plays.
                    prefetch_next(&playback, player.repeat(), &player.player.get_source());

                    log::debug!("player cancelled={}", playback.abort.is_cancelled());
                    switchy_async::select! {
                        () = playback.abort.cancelled() => {
                            log::debug!("play_playback: Playback cancelled");
                            return Err(PlayerError::Cancelled);
                        }
                        resp = player.play(seek, retry_options) => match resp {
                            Ok(()) => failed = 0,
                            Err(err) => {
                                // Whoever cancelled it has set what plays now
                                if playback.abort.is_cancelled() {
                                    return Err(PlayerError::Cancelled);
                                }
                                if matches!(err, PlayerError::Cancelled) {
                                    log::debug!("play_playback: Playback was ended elsewhere");
                                } else {
                                    log::error!("Playback error occurred: {err:?}");
                                    player.report_error(&err);
                                }
                                match err {
                                    PlayerError::Item(_) => failed += 1,
                                    // The queue and the position stay
                                    PlayerError::Unreachable(_) | PlayerError::Output(_) => break,
                                    err => {
                                        player.end_playback(&playback);
                                        player.player.after_playback_failed();
                                        return Err(err);
                                    }
                                }
                                if failed >= playback.items.len() {
                                    log::error!("play_playback: None of the items can be played");
                                    break;
                                }
                            }
                        }
                    }

                    log::debug!(
                        "play_playback: playback finished item={item} cancelled={}",
                        playback.abort.is_cancelled()
                    );

                    let Some(advanced) = player.advance(&playback, failed > 0) else {
                        return Err(PlayerError::Cancelled);
                    };
                    playback = advanced;
                }

                log::debug!(
                    "Finished playback on all items. playing={} position={} len={}",
                    playback.playing,
                    playback.position,
                    playback.items.len()
                );

                if playback.playing {
                    // There was nothing at the position, or nothing can be played
                    player.end_playback(&playback);
                }
                player.player.after_playback_finished().await;

                Ok::<_, PlayerError>(0)
            },
        );

        Ok(())
    }

    /// The current item was played to its end, or `failed`: moves the playback to the next
    /// one, or stops it after the last, and returns it. One that failed isn't repeated.
    /// `None` if the play loop that plays `played` was cancelled, so the playback is
    /// another's to change.
    ///
    /// What is next is decided and stored in one step, so a queue edit is either seen here
    /// or finds the playback where it is now.
    fn advance(&self, played: &Playback, failed: bool) -> Option<Playback> {
        let repeat = match self.repeat() {
            RepeatMode::One if failed => RepeatMode::All,
            repeat => repeat,
        };
        let mut binding = self.playback.write().unwrap();
        let playback = binding
            .as_mut()
            .filter(|playback| playback.id == played.id && !played.abort.is_cancelled())?;
        let old = playback.clone();
        if let Some(next) = next_position(playback, repeat) {
            *self.went_on_from.lock().unwrap() = playback
                .current_item()
                .map(|item| (playback.id, item.media_ref()));
            playback.position = next;
            playback.progress = 0.0;
            self.player.after_advance(playback);
        } else {
            log::debug!("Playback position at end of the queue");
            playback.playing = false;
        }
        let playback = playback.clone();
        drop(binding);
        trigger_playback_event(&playback, &old);
        Some(playback)
    }

    /// Whether an edit of the queue to `items` was made when the item before the current one
    /// was still playing, as far as its author knew: they have it at `position`.
    fn is_behind(&self, position: u16, items: &[MediaItem], playback: &Playback) -> bool {
        playback.playing
            && !same_active_track(Some(position), Some(items), playback)
            && self
                .went_on_from
                .lock()
                .unwrap()
                .as_ref()
                .zip(items.get(usize::from(position)))
                .is_some_and(|((id, from), item)| *id == playback.id && *from == item.media_ref())
    }

    /// Marks the playback as not playing, unless the play loop that plays `played` was
    /// cancelled.
    fn end_playback(&self, played: &Playback) {
        let mut binding = self.playback.write().unwrap();
        let Some(playback) = binding.as_mut().filter(|playback| {
            playback.id == played.id && playback.playing && !played.abort.is_cancelled()
        }) else {
            return;
        };
        let old = playback.clone();
        playback.playing = false;
        let playback = playback.clone();
        drop(binding);
        trigger_playback_event(&playback, &old);
    }

    /// Has the player stream from `source` from now on, without a break in what it plays.
    /// Returns whether it did: if not, only a new player can stream from there.
    #[must_use]
    pub fn change_source(&self, source: &PlayerSource) -> bool {
        self.player.change_source(source)
    }

    /// Tells the listeners registered with [`on_playback_error`] that `error` happened to
    /// this handler's playback.
    ///
    /// # Panics
    ///
    /// * If the `playback` `RwLock` is poisoned
    pub fn report_error(&self, error: &PlayerError) {
        let playback = self.playback.read().unwrap().clone();
        if let Some(playback) = playback {
            send_playback_error(&playback, error);
        }
    }

    /// Triggers playback of the current track.
    ///
    /// Starts or resumes playback at the current position with optional seek offset.
    /// This is the internal method that handles actual playback triggering with retry logic.
    /// A retry goes on where playback got to.
    ///
    /// # Panics
    ///
    /// * If the `playback` `RwLock` is poisoned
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

        let progress = |handler: &Self| {
            let playback = handler.playback.read().unwrap();
            playback.as_ref().map(|playback| playback.progress)
        };
        let began_at = progress(self);

        handle_retry(retry_options, {
            let this = self.clone();

            move || {
                let this = this.clone();
                // It moves as soon as something is heard (or sought)
                let seek = progress(&this).filter(|at| Some(*at) != began_at).or(seek);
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

        if playback.position + 1 >= u16::try_from(playback.items.len()).unwrap() {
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
    /// stopping, seeking, volume control, queue changes, and the qualities it plays at. It
    /// handles complex state transitions like pause/resume and play/stop logic. A new
    /// `quality` or `media_quality` restarts the playing item where it is.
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
        items: Option<Vec<MediaItem>>,
        quality: Option<PlaybackQuality>,
        media_quality: Option<MediaQualityRequest>,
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
            items={items:?}\n\t\
            quality={quality:?}\n\t\
            media_quality={media_quality:?}\n\t\
            session_id={session_id:?}\n\t\
            profile={profile:?}\n\t\
            playback_target={playback_target:?}\n\t\
            trigger_event={trigger_event}\
            "
        );

        self.before_update_playback().await?;

        // Read and replaced in one step: the play loop moves to the next item meanwhile
        let (
            original,
            playback,
            should_start,
            should_seek,
            should_stop,
            should_resume,
            should_pause,
            should_restart_for_quality,
        ) = {
            let mut binding = self.playback.write().unwrap();
            let original = binding.clone();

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
                    items.clone().unwrap_or_default(),
                    position,
                    AtomicF64::new(volume.unwrap_or(1.0)),
                    quality.unwrap_or_default(),
                    session_id,
                    profile.clone(),
                    playback_target.clone(),
                )
                .with_media_quality(media_quality.unwrap_or_default())
            });

            // An edit of the queue (going to an entry says to play it, or from where) by
            // someone who has the item before the current one as playing still: that was
            // played, so what follows it in the new queue is played now
            let edited_at = position.filter(|position| {
                seek.is_none()
                    && !play.unwrap_or(false)
                    && items
                        .as_ref()
                        .is_some_and(|items| self.is_behind(*position, items, &original))
            });
            let following = edited_at.map(|position| {
                let len = items.as_ref().map_or(0, Vec::len);
                position_after(position, len, self.repeat())
            });
            let position = following.flatten().or(position);
            let playing = playing.unwrap_or(original.playing);
            let same_track = same_active_track(position, items.as_deref(), &original);
            let wants_to_play = play.unwrap_or(false) || playing;
            let should_start = wants_to_play && (!original.playing || !same_track);
            // Playing on needs an item at the position: a queue emptied while playing stops
            let emptied = original.playing
                && items
                    .as_ref()
                    .unwrap_or(&original.items)
                    .get(usize::from(position.unwrap_or(original.position)))
                    .is_none();
            let should_stop = stop.unwrap_or(false) || emptied || following == Some(None);
            let is_playing = (playing || should_start) && !should_stop;
            let should_resume = same_track && !original.playing && playing && seek.is_none();
            let should_pause = same_track && original.playing && !playing;
            // The current item only picks up a new quality when it's streamed again, so
            // restart it where it is
            let should_restart_for_quality = same_track
                && original.playing
                && playing
                && (quality.is_some_and(|quality| quality != original.quality)
                    || media_quality.is_some_and(|media_quality| {
                        MediaQualityRequest::audio_only(media_quality.audio)
                            != original.source_quality()
                    }));
            // An item that is started (or stopped) isn't sought in first: the seek would be in
            // the item playing until then, heard again from there
            let should_seek = items.is_none()
                && seek.is_some()
                && same_track
                && !should_stop
                && !should_start
                && !should_restart_for_quality;

            let playback = Playback {
                id: original.id,
                session_id,
                profile,
                playback_target: playback_target.or_else(|| original.playback_target.clone()),
                items: items.clone().unwrap_or_else(|| original.items.clone()),
                playing: is_playing,
                quality: quality.unwrap_or(original.quality),
                media_quality: media_quality.unwrap_or(original.media_quality),
                position: position.unwrap_or(original.position),
                progress: if play.unwrap_or(false) {
                    seek.unwrap_or(0.0)
                } else {
                    // Another item starts at its own start
                    seek.unwrap_or(if same_track { original.progress } else { 0.0 })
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
            binding.replace(playback.clone());
            if should_start {
                self.went_on_from.lock().unwrap().take();
            }
            drop(binding);
            if let Some(position) = edited_at {
                // Its author learns where playback is
                let mut edited = playback.clone();
                edited.position = position;
                edited.playing = original.playing;
                trigger_playback_event(&playback, &edited);
            } else if emptied && !trigger_event {
                // Nobody asked for the stop, so everybody learns of it
                let mut edited = playback.clone();
                edited.playing = true;
                trigger_playback_event(&playback, &edited);
            }
            (
                original,
                playback,
                should_start,
                should_seek,
                should_stop,
                should_resume,
                should_pause,
                should_restart_for_quality,
            )
        };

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

        let volume_set = self.change_volume(volume).await;
        let done = async {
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
        .await;
        self.both(done, volume_set)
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
    /// * If the current item can't be played ([`PlayerError::Item`]: the next one is)
    /// * If its server can't be reached, or the output is gone
    ///   ([`PlayerError::Unreachable`], [`PlayerError::Output`]: playback stops where it is)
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

    /// Sets the volume to `volume`, the one of the playback, because somebody asked for it.
    ///
    /// This isn't called for a volume nobody asked for, such as the one a session had when
    /// the player was made. A player that has a volume of its own changes it only here. One
    /// that applies the playback's volume to what it plays has nothing to do.
    ///
    /// # Errors
    ///
    /// * If setting the volume fails
    async fn trigger_volume(&self, _volume: f64) -> Result<(), PlayerError> {
        Ok(())
    }

    /// Hook called when what follows the current item changed without an update of the
    /// playback: how it repeats did.
    fn after_repeat_change(&self) {}

    /// Hook called when an item was played to its end and `playback` moved to the next.
    /// The playback is locked meanwhile, so the hook must not lock it.
    fn after_advance(&self, _playback: &Playback) {}

    /// Hook called when the last item was played to its end (or failed), or playback can't
    /// go on, and it stopped.
    async fn after_playback_finished(&self) {}

    /// Hook called when playback ended with an error, after any retries.
    fn after_playback_failed(&self) {}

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
    fn get_source(&self) -> PlayerSource;

    /// Has the player stream from `source` from now on, such as one with newer credentials,
    /// while it goes on with what it does. Returns whether it did: if not, only a new player
    /// can stream from there.
    #[must_use]
    fn change_source(&self, _source: &PlayerSource) -> bool {
        false
    }
}

/// The position to play once the current item finishes, given how
/// playback repeats, or `None` when playback should stop.
fn next_position(playback: &Playback, repeat: RepeatMode) -> Option<u16> {
    position_after(playback.position, playback.items.len(), repeat)
}

/// The position that follows `position` in a queue of `len` items, given how playback
/// repeats.
fn position_after(position: u16, len: usize, repeat: RepeatMode) -> Option<u16> {
    let next = position
        .checked_add(1)
        .filter(|next| usize::from(*next) < len);

    match repeat {
        _ if len == 0 => None,
        RepeatMode::One => Some(position),
        RepeatMode::All => Some(next.unwrap_or(0)),
        RepeatMode::Off => next,
    }
}

#[cfg_attr(feature = "profiling", profiling::function)]
/// Whether an update that sets `position` and/or `items` keeps the queue entry that's
/// playing now.
///
/// While the queue stays the same, an entry is its position, so a duplicate of the
/// current item elsewhere in the queue is a different entry. When the queue itself
/// changes, the playing entry may have moved (callers shift the position along with the
/// edit), so it's the same entry when the same item is at the position it ends up at.
fn same_active_track(
    position: Option<u16>,
    items: Option<&[MediaItem]>,
    playback: &Playback,
) -> bool {
    let position = position.unwrap_or(playback.position);

    match items {
        Some(items) if !same_queue(items, &playback.items) => {
            items.get(usize::from(position)).map(MediaItem::media_ref)
                == playback.current_item().map(MediaItem::media_ref)
        }
        _ => position == playback.position,
    }
}

/// Whether two queues hold the same items (by [`MediaRef`]) in the same order.
fn same_queue(a: &[MediaItem], b: &[MediaItem]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.media_ref() == b.media_ref())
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

/// Callback function type for playback failures.
type PlaybackErrorCallback = fn(&Playback, &PlayerError);

static PLAYBACK_ERROR_LISTENERS: RwLock<Vec<PlaybackErrorCallback>> = RwLock::new(Vec::new());

/// Registers a callback to be invoked when something the user asked of a playback fails
/// after the request was answered, such as a track that can't be played.
///
/// # Panics
///
/// * If the `PLAYBACK_ERROR_LISTENERS` `RwLock` is poisoned
pub fn on_playback_error(listener: PlaybackErrorCallback) {
    PLAYBACK_ERROR_LISTENERS.write().unwrap().push(listener);
}

/// Notifies all registered listeners that `error` happened to `playback`.
///
/// # Panics
///
/// * If the `PLAYBACK_ERROR_LISTENERS` `RwLock` is poisoned
pub fn send_playback_error(playback: &Playback, error: &PlayerError) {
    for listener in PLAYBACK_ERROR_LISTENERS.read().unwrap().iter() {
        listener(playback, error);
    }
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
    let media_quality = if current.media_quality == previous.media_quality {
        None
    } else {
        has_change = true;
        Some(current.media_quality)
    };
    let playlist = if current.items == previous.items {
        None
    } else {
        has_change = true;
        Some(UpdateSessionPlaylist {
            session_playlist_id: 0,
            items: current
                .items
                .iter()
                .cloned()
                .map(ApiMediaItem::from)
                .collect(),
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
        media_quality={media_quality:?}\n\t\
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
        media_quality,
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
                if matches!(
                    e,
                    PlayerError::Renderer(_)
                        | PlayerError::Item(_)
                        | PlayerError::Unreachable(_)
                        | PlayerError::Output(_)
                ) {
                    return Err(e);
                }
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
    use moosicbox_music_models::{ApiSource, Track};

    use super::*;

    fn create_test_track(id: u64) -> MediaItem {
        MediaItem::Track(Track {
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
        })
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
        assert!(same_active_track(None, Some(&playback.items), &playback));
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
        assert_eq!(playback.items.len(), 1);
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

        assert_eq!(
            api_playback.items,
            vec![
                MediaRef::track(1, ApiSource::library()),
                MediaRef::track(2, ApiSource::library())
            ]
        );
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
                fn get_source(&self) -> PlayerSource {
                    PlayerSource::Local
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
        playback2.items = vec![create_test_track(1), create_test_track(2)];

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
        // But playback has position 0, so playback.items.get(0) returns Some(track)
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
                fn get_source(&self) -> PlayerSource {
                    PlayerSource::Local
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
                fn get_source(&self) -> PlayerSource {
                    PlayerSource::Local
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
    async fn test_get_media_url_with_remote_source() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id: Id = 42.into();
            let api_source = ApiSource::library();
            let player_source = PlayerSource::Remote {
                host: "http://example.com:8080".to_string(),
                query: None,
                headers: None,
            };
            let format = PlaybackQuality::default();
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Low);

            let (url, headers) = get_media_url(
                &MediaRef::track(track_id.clone(), api_source.clone()),
                &player_source,
                None,
                format,
                quality,
                false,
            )
            .await
            .expect("Failed to get track URL");

            // Should construct a URL with the remote host
            assert!(url.starts_with("http://example.com:8080/files/media"));
            assert!(url.contains("type=TRACK&id=42"));
            assert!(url.contains("quality=LOW"));
            // Headers should be None when not provided
            assert!(headers.is_none());
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn test_get_media_url_with_remote_source_and_query_params() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id: Id = 123.into();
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

            let (url, _headers) = get_media_url(
                &MediaRef::track(track_id.clone(), api_source.clone()),
                &player_source,
                None,
                format,
                quality,
                false,
            )
            .await
            .expect("Failed to get track URL");

            // Should include custom query params
            assert!(url.contains("customParam=customValue"));
            assert!(url.contains("type=TRACK&id=123"));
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
            get_media_url(
                &MediaRef::track(1, ApiSource::library()),
                &player_source,
                None,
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
    async fn test_get_media_url_with_remote_source_and_headers() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id: Id = 456.into();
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

            let (url, returned_headers) = get_media_url(
                &MediaRef::track(track_id.clone(), api_source.clone()),
                &player_source,
                None,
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
    async fn test_get_media_url_with_non_source_format() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id: Id = 789.into();
            let api_source = ApiSource::library();
            let player_source = PlayerSource::Remote {
                host: "http://test.host".to_string(),
                query: None,
                headers: None,
            };
            let format = PlaybackQuality::new(moosicbox_music_models::AudioFormat::Flac);
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Low);

            let (url, _headers) = get_media_url(
                &MediaRef::track(track_id.clone(), api_source.clone()),
                &player_source,
                None,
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
    async fn test_get_media_url_carries_the_bitrate_and_compression_level() {
        let player_source = PlayerSource::Remote {
            host: "http://test.host".to_string(),
            query: None,
            headers: None,
        };
        let media = MediaRef::track(Id::Number(5), ApiSource::library());
        let url = |quality| {
            get_media_url(
                &media,
                &player_source,
                None,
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
    async fn test_get_media_url_with_source_format_omits_format_param() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id: Id = 111.into();
            let api_source = ApiSource::library();
            let player_source = PlayerSource::Remote {
                host: "http://test.host".to_string(),
                query: None,
                headers: None,
            };
            let format = PlaybackQuality::new(moosicbox_music_models::AudioFormat::Source);
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Low);

            let (url, _headers) = get_media_url(
                &MediaRef::track(track_id.clone(), api_source.clone()),
                &player_source,
                None,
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
    async fn test_get_media_url_library_source_omits_source_param() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            let track_id: Id = 222.into();
            let api_source = ApiSource::library();
            let player_source = PlayerSource::Remote {
                host: "http://test.host".to_string(),
                query: None,
                headers: None,
            };
            let format = PlaybackQuality::default();
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Low);

            let (url, _headers) = get_media_url(
                &MediaRef::track(track_id.clone(), api_source.clone()),
                &player_source,
                None,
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
    async fn test_get_media_url_with_local_source() {
        {
            use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};

            // Set up SERVICE_PORT for local source
            set_service_port(8765);

            let track_id: Id = 333.into();
            let api_source = ApiSource::library();
            let player_source = PlayerSource::Local;
            let format = PlaybackQuality::default();
            let quality = MediaQualityRequest::audio_only(AudioQualityTier::Lossless);

            let (url, headers) = get_media_url(
                &MediaRef::track(track_id.clone(), api_source.clone()),
                &player_source,
                None,
                format,
                quality,
                false,
            )
            .await
            .expect("Failed to get track URL");

            // Should use local IP and configured port
            assert!(url.starts_with("http://127.0.0.1:8765/files/media"));
            assert!(url.contains("type=TRACK&id=333"));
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
                fn get_source(&self) -> PlayerSource {
                    PlayerSource::Local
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
                fn get_source(&self) -> PlayerSource {
                    PlayerSource::Local
                }
            }

            on_playback_event(record_event);

            let playback_slot = Arc::new(RwLock::new(None));
            let mut handler = PlaybackHandler::new(AdvancingPlayer {
                playback: Arc::clone(&playback_slot),
            })
            .with_playback(Arc::clone(&playback_slot));

            let session_id = 777_001;
            let items = vec![
                MediaItem::Track(Track {
                    id: Id::Number(1),
                    ..Track::default()
                }),
                MediaItem::Video(moosicbox_video_models::Video {
                    id: Id::String("abc".to_string()),
                    ..moosicbox_video_models::Video::default()
                }),
            ];

            handler
                .play_items(
                    session_id,
                    "master".to_string(),
                    items,
                    Some(0),
                    None,
                    Some(1.0),
                    PlaybackQuality::default(),
                    MediaQualityRequest::default(),
                    Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
                    None,
                )
                .await
                .expect("play_items should succeed");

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

    /// Plays what `play` does with the playback, over and over.
    #[derive(Debug)]
    struct ScriptedPlayer {
        playback: Arc<RwLock<Option<Playback>>>,
        plays: Arc<std::sync::atomic::AtomicUsize>,
        play: fn(&mut Playback) -> Result<(), PlayerError>,
    }

    #[async_trait]
    impl Player for ScriptedPlayer {
        async fn trigger_play(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
            self.plays.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (self.play)(self.playback.write().unwrap().as_mut().unwrap())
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
        fn get_source(&self) -> PlayerSource {
            PlayerSource::Local
        }
    }

    /// Plays two tracks with `play` and waits a while. Returns the playback and how often it
    /// played.
    async fn play_scripted(
        session_id: u64,
        play: fn(&mut Playback) -> Result<(), PlayerError>,
    ) -> (Playback, usize) {
        let playback = Arc::new(RwLock::new(None));
        let plays = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut handler = PlaybackHandler::new(ScriptedPlayer {
            playback: playback.clone(),
            plays: plays.clone(),
            play,
        })
        .with_playback(playback.clone());
        handler
            .play_items(
                session_id,
                "master".to_string(),
                vec![create_test_track(1), create_test_track(2)],
                Some(0),
                None,
                Some(1.0),
                PlaybackQuality::default(),
                MediaQualityRequest::default(),
                None,
                Some(PlaybackRetryOptions {
                    max_attempts: 3,
                    retry_delay: std::time::Duration::from_millis(1),
                }),
            )
            .await
            .unwrap();
        switchy_async::time::sleep(std::time::Duration::from_millis(100)).await;
        let playback = playback.read().unwrap().clone().unwrap();
        (playback, plays.load(std::sync::atomic::Ordering::SeqCst))
    }

    static RENDERER_ERRORS: std::sync::Mutex<Vec<(u64, String)>> =
        std::sync::Mutex::new(Vec::new());

    #[test_log::test(switchy_async::test)]
    async fn a_renderers_error_is_reported_and_not_retried() {
        on_playback_error(|playback, error| {
            RENDERER_ERRORS
                .lock()
                .unwrap()
                .push((playback.session_id, error.to_string()));
        });

        let (playback, plays) = play_scripted(777_003, |_| {
            Err(PlayerError::Renderer("The device is gone".to_string()))
        })
        .await;
        assert_eq!(plays, 1);
        assert!(!playback.playing);
        assert_eq!(playback.position, 0);

        // Ended by somebody else: nothing went wrong, and the queue stays where it is
        let (playback, plays) = play_scripted(777_004, |_| Err(PlayerError::Cancelled)).await;
        assert_eq!(plays, 1);
        assert!(!playback.playing);
        assert_eq!(playback.position, 0);

        // Nor does an error matter of what makes way, as for a skip: the playback is
        // another one by the time this play returns
        let (playback, plays) = play_scripted(777_002, |playback| {
            playback.abort.cancel();
            playback.abort = CancellationToken::new();
            playback.position = 1;
            playback.progress = 7.0;
            Err(PlayerError::Renderer("The device is busy".to_string()))
        })
        .await;
        assert_eq!(plays, 1);
        assert!(playback.playing);
        assert_eq!(playback.position, 1);
        assert!((playback.progress - 7.0).abs() < f64::EPSILON);

        let errors = RENDERER_ERRORS.lock().unwrap().clone();
        assert!(errors.contains(&(777_003, "The device is gone".to_string())));
        assert!(
            !errors
                .iter()
                .any(|(session_id, _)| [777_002, 777_004].contains(session_id))
        );
    }

    /// A player whose own volume can't be set. It records what it's told.
    #[derive(Debug)]
    struct FixedVolumePlayer {
        told: Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    impl FixedVolumePlayer {
        fn tell(&self, what: &'static str) {
            self.told.lock().unwrap().push(what);
        }
    }

    #[async_trait]
    impl Player for FixedVolumePlayer {
        async fn trigger_play(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
            std::future::pending().await
        }
        async fn trigger_stop(&self) -> Result<(), PlayerError> {
            self.tell("stop");
            Ok(())
        }
        async fn trigger_seek(&self, _seek: f64) -> Result<(), PlayerError> {
            Ok(())
        }
        async fn trigger_pause(&self) -> Result<(), PlayerError> {
            self.tell("pause");
            Ok(())
        }
        async fn trigger_resume(&self) -> Result<(), PlayerError> {
            Ok(())
        }
        async fn trigger_volume(&self, _volume: f64) -> Result<(), PlayerError> {
            self.tell("volume");
            Err(PlayerError::Renderer("no volume".to_string()))
        }
        fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
            Ok(ApiPlaybackStatus {
                active_playbacks: None,
            })
        }
        fn get_source(&self) -> PlayerSource {
            PlayerSource::Local
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn only_a_volume_that_is_asked_for_is_set_and_it_keeps_nothing_from_being_done() {
        let told = Arc::new(std::sync::Mutex::new(vec![]));
        let mut handler = PlaybackHandler::new(FixedVolumePlayer { told: told.clone() });
        let mut update = async |modify_playback, stop, playing, volume| {
            let updated = handler
                .update_playback(
                    modify_playback,
                    None,
                    stop,
                    playing,
                    None,
                    None,
                    volume,
                    (!modify_playback).then(|| vec![create_test_track(1)]),
                    None,
                    None,
                    Some(1),
                    Some("test".to_string()),
                    None,
                    false,
                    None,
                )
                .await;
            (updated.is_ok(), std::mem::take(&mut *told.lock().unwrap()))
        };

        // What a session brings along
        let set_up = update(false, None, Some(true), Some(0.2)).await;
        assert_eq!(set_up, (true, vec![]));
        assert_eq!(
            update(true, None, Some(false), None).await,
            (true, vec!["pause"])
        );
        // What somebody asked for
        assert_eq!(
            update(true, None, None, Some(0.2)).await,
            (false, vec!["volume"])
        );
        assert_eq!(
            update(true, Some(true), None, Some(0.3)).await,
            (false, vec!["volume", "stop"])
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn other_items_play_as_loud_as_the_ones_before() {
        let mut handler = PlaybackHandler::new(FixedVolumePlayer {
            told: Arc::default(),
        });
        let mut volume_after = async |volume| {
            let played = handler
                .play_items(
                    1,
                    "test".to_string(),
                    vec![create_test_track(1)],
                    None,
                    None,
                    volume,
                    PlaybackQuality::default(),
                    MediaQualityRequest::default(),
                    None,
                    None,
                )
                .await;
            assert_eq!(played.is_ok(), volume.is_none());
            let playback = handler.playback.read().unwrap().clone().unwrap();
            assert!(playback.playing);
            playback.volume.load(std::sync::atomic::Ordering::SeqCst)
        };
        assert!((volume_after(None).await - 1.0).abs() < f64::EPSILON);
        assert!((volume_after(Some(0.3)).await - 0.3).abs() < f64::EPSILON);
        assert!((volume_after(None).await - 0.3).abs() < f64::EPSILON);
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
                fn get_source(&self) -> PlayerSource {
                    PlayerSource::Local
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
                            None, None, false, None,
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

    /// A player that records where each play starts.
    #[derive(Debug)]
    struct PlaysRecorder {
        plays: Arc<std::sync::Mutex<Vec<Option<f64>>>>,
    }

    #[async_trait]
    impl Player for PlaysRecorder {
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
            // Nothing was playing to resume
            Err(PlayerError::NoPlayersPlaying)
        }
        fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
            Ok(ApiPlaybackStatus {
                active_playbacks: None,
            })
        }
        fn get_source(&self) -> PlayerSource {
            PlayerSource::Local
        }
    }

    /// A server's player made for `session` and `update` (as the server makes one for a
    /// session it has no player for yet), with `update` applied after.
    async fn server_player_for(
        session: moosicbox_session::models::Session,
        update: &UpdateSession,
    ) -> (PlaybackHandler, Arc<std::sync::Mutex<Vec<Option<f64>>>>) {
        let plays = Arc::new(std::sync::Mutex::new(vec![]));
        let mut handler = PlaybackHandler::new(PlaysRecorder {
            plays: Arc::clone(&plays),
        });
        handler
            .init_from_session("master".to_string(), session, update)
            .await
            .unwrap();
        handler
            .update_playback(
                true,
                update.play,
                update.stop,
                update.playing,
                update.position,
                update.seek,
                update.volume,
                None,
                None,
                update.media_quality,
                Some(update.session_id),
                Some(update.profile.clone()),
                Some(update.playback_target.clone()),
                false,
                None,
            )
            .await
            .unwrap();
        for _ in 0..100 {
            if !plays.lock().unwrap().is_empty() {
                break;
            }
            switchy_async::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        (handler, plays)
    }

    fn stored_session(playing: bool) -> moosicbox_session::models::Session {
        moosicbox_session::models::Session {
            id: 6,
            playing,
            position: Some(1),
            seek: Some(42.0),
            playlist: moosicbox_session::models::SessionPlaylist {
                id: 9,
                items: vec![create_test_track(1), test_video("abc")]
                    .into_iter()
                    .map(ApiMediaItem::from)
                    .collect(),
            },
            ..moosicbox_session::models::Session::default()
        }
    }

    fn session_update() -> UpdateSession {
        UpdateSession {
            session_id: 6,
            profile: "master".to_string(),
            playback_target: PlaybackTarget::AudioZone { audio_zone_id: 1 },
            ..UpdateSession::default()
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn a_server_player_made_for_playing_a_restored_session_plays_it_where_it_was() {
        // The session was playing when the server stopped, and the stored session says
        // so: playing it again resumes the video where it was
        let update = UpdateSession {
            playing: Some(true),
            ..session_update()
        };
        let (handler, plays) = server_player_for(stored_session(true), &update).await;

        assert_eq!(*plays.lock().unwrap(), vec![Some(42.0)]);
        let playback = handler.playback.read().unwrap().clone().unwrap();
        assert!(playback.playing);
        assert_eq!(playback.current_item(), Some(&test_video("abc")));
    }

    #[test_log::test(switchy_async::test)]
    async fn a_server_player_made_for_a_play_starts_playing() {
        // Its first play (the client's update already stored as playing)
        let update = UpdateSession {
            play: Some(true),
            playing: Some(true),
            position: Some(0),
            seek: Some(5.0),
            ..session_update()
        };
        let (handler, plays) = server_player_for(stored_session(true), &update).await;

        assert_eq!(*plays.lock().unwrap(), vec![Some(5.0)]);
        let playback = handler.playback.read().unwrap().clone().unwrap();
        assert!(playback.playing);
        assert_eq!(playback.current_item(), Some(&create_test_track(1)));
    }

    #[test_log::test(switchy_async::test)]
    async fn a_server_player_made_for_another_update_plays_nothing() {
        // A volume change starts nothing, and a skip to another item doesn't carry the
        // stored item's progress
        let update = UpdateSession {
            volume: Some(0.5),
            position: Some(0),
            ..session_update()
        };
        let (handler, plays) = server_player_for(stored_session(true), &update).await;

        assert!(plays.lock().unwrap().is_empty());
        let playback = handler.playback.read().unwrap().clone().unwrap();
        assert!(!playback.playing);
        assert_eq!(playback.position, 0);
        assert!(
            playback.progress.abs() < f64::EPSILON,
            "{}",
            playback.progress
        );
    }

    fn tube() -> ApiSource {
        ApiSource::register("PlayerTube", "Player Tube")
    }

    fn test_video(id: &str) -> MediaItem {
        MediaItem::Video(moosicbox_video_models::Video {
            id: Id::String(id.to_string()),
            title: format!("Video {id}"),
            source: moosicbox_video_models::VideoSource::Api(tube()),
            api_source: tube(),
            ..moosicbox_video_models::Video::default()
        })
    }

    static MEDIA_QUALITY_EVENTS: LazyLock<std::sync::Mutex<Vec<UpdateSession>>> =
        LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

    fn record_media_quality_event(update: &UpdateSession, _playback: &Playback) {
        if update.session_id == 778_001 {
            MEDIA_QUALITY_EVENTS.lock().unwrap().push(update.clone());
        }
    }

    static QUEUE_EVENTS: LazyLock<std::sync::Mutex<Vec<UpdateSession>>> =
        LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

    fn record_queue_event(update: &UpdateSession, _playback: &Playback) {
        if update.session_id == 778_002 {
            QUEUE_EVENTS.lock().unwrap().push(update.clone());
        }
    }

    #[derive(Debug)]
    struct IdlePlayer;

    #[async_trait]
    impl Player for IdlePlayer {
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
        fn get_source(&self) -> PlayerSource {
            PlayerSource::Local
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn a_session_queue_of_tracks_and_videos_plays_as_its_items() {
        let items = vec![
            create_test_track(1),
            test_video("abc"),
            create_test_track(2),
        ];
        let media_quality = MediaQualityRequest::audio_only(
            moosicbox_music_api::models::AudioQualityTier::Lossless,
        )
        .with_video(moosicbox_music_api::models::VideoPreference::Best);
        let session = ApiSession {
            session_id: 5,
            position: Some(1),
            playlist: moosicbox_session::models::ApiSessionPlaylist {
                session_playlist_id: 9,
                items: items.iter().cloned().map(ApiMediaItem::from).collect(),
            },
            media_quality,
            ..ApiSession::default()
        };
        let mut handler = PlaybackHandler::new(IdlePlayer);

        handler
            .init_from_api_session("master".to_string(), session)
            .await
            .unwrap();

        let playback = handler.playback.read().unwrap().clone().unwrap();
        assert_eq!(playback.items, items);
        assert_eq!(playback.current_item(), Some(&test_video("abc")));
        assert_eq!(playback.media_quality, media_quality);
        // Players play audio only: the session's tier, without video
        assert_eq!(
            playback.source_quality(),
            MediaQualityRequest::audio_only(
                moosicbox_music_api::models::AudioQualityTier::Lossless
            )
        );
        assert_eq!(
            ApiPlayback::from(playback).items,
            vec![
                MediaRef::track(1, ApiSource::library()),
                MediaRef::video("abc", tube()),
                MediaRef::track(2, ApiSource::library()),
            ]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn a_new_media_quality_is_kept_and_reported() {
        on_playback_event(record_media_quality_event);

        let mut handler = PlaybackHandler::new(IdlePlayer);
        handler.playback.write().unwrap().replace(Playback::new(
            vec![test_video("abc")],
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            778_001,
            "master".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        ));
        let low =
            MediaQualityRequest::audio_only(moosicbox_music_api::models::AudioQualityTier::Low);

        handler
            .update_playback(
                true,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(low),
                None,
                None,
                None,
                true,
                None,
            )
            .await
            .unwrap();

        let playback = handler.playback.read().unwrap().clone().unwrap();
        assert_eq!(playback.media_quality, low);
        let events = MEDIA_QUALITY_EVENTS.lock().unwrap().clone();
        assert_eq!(
            events
                .iter()
                .filter_map(|event| event.media_quality)
                .collect::<Vec<_>>(),
            vec![low]
        );
        assert!(events.iter().all(|event| event.playlist.is_none()));
    }

    #[test_log::test]
    fn a_changed_queue_is_reported_as_its_items() {
        on_playback_event(record_queue_event);

        let before = Playback::new(
            vec![create_test_track(1)],
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            778_002,
            "master".to_string(),
            Some(PlaybackTarget::AudioZone { audio_zone_id: 1 }),
        );
        let mut after = before.clone();
        after.items.push(test_video("abc"));

        trigger_playback_event(&after, &before);
        // Nothing changed: nothing reported
        trigger_playback_event(&after, &after.clone());

        let events = QUEUE_EVENTS.lock().unwrap().clone();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].playlist.as_ref().unwrap().items,
            after
                .items
                .iter()
                .cloned()
                .map(ApiMediaItem::from)
                .collect::<Vec<_>>()
        );
        assert_eq!(events[0].media_quality, None);
    }

    #[test_log::test]
    fn a_video_and_a_track_with_its_id_are_different_entries() {
        let playback = Playback::new(
            vec![test_video("1"), create_test_track(1)],
            Some(0),
            AtomicF64::new(1.0),
            PlaybackQuality::default(),
            1,
            "test".to_string(),
            None,
        );
        // The queue edited so the track is where the video was
        let edited = vec![create_test_track(1), test_video("1")];
        assert!(!same_active_track(None, Some(&edited), &playback));
        // The video moved along with the position
        assert!(same_active_track(Some(1), Some(&edited), &playback));
    }

    #[test_log::test(switchy_async::test)]
    async fn a_video_is_streamed_from_the_servers_media_route() {
        let player_source = PlayerSource::Remote {
            host: "http://example.com:8080".to_string(),
            query: None,
            headers: None,
        };

        let (url, _) = get_media_url(
            &MediaRef::video("abc", tube()),
            &player_source,
            None,
            PlaybackQuality::default(),
            MediaQualityRequest::audio_only(moosicbox_music_api::models::AudioQualityTier::Low),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            url,
            "http://example.com:8080/files/media?type=VIDEO&id=abc&quality=LOW&source=PlayerTube"
        );

        // A request for video names it
        let (url, _) = get_media_url(
            &MediaRef::video("abc", tube()),
            &player_source,
            None,
            PlaybackQuality::default(),
            MediaQualityRequest::audio_only(moosicbox_music_api::models::AudioQualityTier::Low)
                .with_video(moosicbox_music_api::models::VideoPreference::MaxHeight(720)),
            false,
        )
        .await
        .unwrap();
        assert!(url.contains("&video=MAX_HEIGHT%3A720"), "{url}");
    }

    #[test_log::test(switchy_async::test)]
    async fn the_profile_played_in_is_sent_with_the_servers_media_requests() {
        // This process's own server: its player source has no headers of its own
        set_service_port(9876);
        let (url, headers) = get_media_url(
            &MediaRef::video("abc", tube()),
            &PlayerSource::Local,
            Some("master"),
            PlaybackQuality::default(),
            MediaQualityRequest::audio_only(moosicbox_music_api::models::AudioQualityTier::Low),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            headers
                .as_ref()
                .and_then(|headers| headers.get("moosicbox-profile"))
                .map(String::as_str),
            Some("master")
        );
        // In the URL too, for devices handed it (UPnP renderers send no headers)
        assert!(url.contains("&moosicboxProfile=master"), "{url}");

        // A remote source naming its own profile keeps it
        let player_source = PlayerSource::Remote {
            host: "http://profiles.example:8080".to_string(),
            query: None,
            headers: Some(BTreeMap::from([(
                "moosicbox-profile".to_string(),
                "theirs".to_string(),
            )])),
        };
        let (url, headers) = get_media_url(
            &MediaRef::video("abc", tube()),
            &player_source,
            Some("master"),
            PlaybackQuality::default(),
            MediaQualityRequest::audio_only(moosicbox_music_api::models::AudioQualityTier::Low),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            headers
                .unwrap()
                .get("moosicbox-profile")
                .map(String::as_str),
            Some("theirs")
        );
        assert!(url.contains("&moosicboxProfile=theirs"), "{url}");

        // Without a profile, nothing is added
        let (url, headers) = get_media_url(
            &MediaRef::video("abc", tube()),
            &PlayerSource::Remote {
                host: "http://profiles.example:8080".to_string(),
                query: None,
                headers: None,
            },
            None,
            PlaybackQuality::default(),
            MediaQualityRequest::audio_only(moosicbox_music_api::models::AudioQualityTier::Low),
            false,
        )
        .await
        .unwrap();
        assert!(
            headers.is_none_or(|headers| !headers.contains_key("moosicbox-profile")),
            "{url}"
        );
        assert!(!url.contains("moosicboxProfile"), "{url}");
    }

    #[test_log::test]
    fn the_next_item_is_resolved_ahead_unless_it_plays_from_a_file() {
        let local_track = |id: u64| match create_test_track(id) {
            MediaItem::Track(track) => MediaItem::Track(Track {
                file: Some(format!("/music/{id}.flac")),
                track_source: moosicbox_music_models::TrackApiSource::Local,
                ..track
            }),
            MediaItem::Video(_) => unreachable!(),
        };
        let queue = |position: u16| {
            Playback::new(
                vec![local_track(1), test_video("abc"), create_test_track(2)],
                Some(position),
                AtomicF64::new(1.0),
                PlaybackQuality::default(),
                1,
                "test".to_string(),
                None,
            )
        };
        let next = |position: u16, repeat: RepeatMode| {
            item_to_prefetch(&queue(position), repeat).map(MediaItem::media_ref)
        };

        // A video and a track without a local file are resolved by the server.
        assert_eq!(
            next(0, RepeatMode::Off),
            Some(test_video("abc").media_ref())
        );
        assert_eq!(
            next(1, RepeatMode::Off),
            Some(create_test_track(2).media_ref())
        );
        // Nothing follows the end; repeating one plays the same entry again.
        assert_eq!(next(2, RepeatMode::Off), None);
        assert_eq!(next(1, RepeatMode::One), None);
        // Repeating all wraps to a local file, which needs no resolving.
        assert_eq!(next(2, RepeatMode::All), None);
    }
}
