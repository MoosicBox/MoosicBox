//! `UPnP` player implementation for controlling media playback on UPnP/DLNA devices.
//!
//! This module provides a [`Player`] implementation that controls
//! playback on UPnP/DLNA devices. Requires the `player` feature to be enabled.
//!
//! While a track plays, the player asks the renderer once a second what it does, and follows
//! it: the queue goes on when a track played to its end, and ends when somebody stops the
//! renderer or has it play something else.
//!
//! The renderer keeps its own volume: it's read when a track begins and while it plays, and is
//! the volume of the playback. Only a volume that somebody asked for is sent to it.
//!
//! [`Player`]: moosicbox_player::Player

#![allow(clippy::module_name_repetitions)]

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use futures::future::{BoxFuture, join};
use moosicbox_async_service::CancellationToken;
use moosicbox_audio_output::{AudioOutputInfo, ChannelLayout, SampleFormat, StreamSpec};
use moosicbox_auth_models::{MEDIA_URLS_PATH, MediaUrls};
use moosicbox_media_models::{ArtworkRef, MediaItem, MediaRef, Playable as _};
use moosicbox_music_api::{SourceToMusicApi, models::StreamFormat};
use moosicbox_music_models::{AudioFormat, PlaybackQuality};
use moosicbox_player::{
    ApiPlaybackStatus, DEFAULT_PLAYBACK_RETRY_OPTIONS, Playback, PlaybackHandler,
    PlaybackRetryOptions, Player, PlayerError, PlayerSource, get_media_url, send_playback_error,
    send_playback_event, trigger_playback_event,
};
use moosicbox_session::models::UpdateSession;
use rupnp::{Device, Service};
use switchy_async::{
    sync::{Mutex as AsyncMutex, RwLock as AsyncRwLock},
    time::{Instant, sleep, timeout},
};
use switchy_upnp::{DidlItem, TransportState};

use crate::{
    follow::{End, Follower, Phase, is_same_uri},
    renderer::{DeviceError, Handover, Renderer, Timing, lock},
};

/// Default retry options for seeking operations on `UPnP` devices.
///
/// These options define how many times to retry seek operations and the delay between attempts
/// when a seek operation fails on a `UPnP` device.
pub const DEFAULT_SEEK_RETRY_OPTIONS: PlaybackRetryOptions = PlaybackRetryOptions {
    max_attempts: 10,
    retry_delay: Duration::from_millis(100),
};

/// A track the renderer was told to play.
#[derive(Debug)]
struct Stream {
    id: u64,
    playback_id: u64,
    media: MediaRef,
    /// Cancelled once something else is to play.
    abort: CancellationToken,
    started: Instant,
    follower: Follower,
    /// Where to go to once it plays, in seconds: renderers can't seek before.
    pending_seek: Option<f64>,
    /// Whether the listeners were told that it plays.
    told_playing: Option<bool>,
    told_start: bool,
    /// Since when the renderer doesn't answer.
    lost_since: Option<Instant>,
    looked_at: Instant,
    paused_since: Option<Instant>,
    /// Whether the renderer tells its volume. One that doesn't isn't asked again.
    tells_volume: bool,
    /// Whether the listeners were told how loud it is since it began to play, or went on.
    told_volume: bool,
}

impl Stream {
    fn is_live(&self) -> bool {
        !self.abort.is_cancelled()
    }

    /// Whether the next look at it can wait: it's paused for long, and was looked at just now.
    fn is_resting(&self, timing: &Timing) -> bool {
        self.follower.phase() == Phase::Paused
            && self
                .paused_since
                .is_some_and(|since| since.elapsed() >= timing.rest)
            && self.looked_at.elapsed() < timing.resting_poll
    }
}

/// Finds the renderer with a UDN on the network, wherever it is now.
type Find = Arc<dyn Fn(String) -> BoxFuture<'static, Option<Device>> + Send + Sync>;

/// A volume somebody asked for that the renderer wasn't told yet, for as long as this lives.
struct VolumeRequest(Arc<Mutex<usize>>);

impl Drop for VolumeRequest {
    fn drop(&mut self) {
        *lock(&self.0) -= 1;
    }
}

/// What came of asking the renderer how loud it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Heard {
    /// The playback is as loud as the renderer.
    Volume,
    /// It can be asked again.
    NothingYet,
    /// It doesn't tell.
    Nothing,
}

/// `UPnP` player implementation that controls playback on `UPnP`/DLNA devices.
#[derive(Clone)]
pub struct UpnpPlayer {
    /// Music API provider for retrieving track information and URLs.
    pub source_to_music_api: Arc<Box<dyn SourceToMusicApi + Send + Sync>>,
    /// Unique identifier for this player instance.
    pub id: u64,
    source: Arc<RwLock<PlayerSource>>,
    transport_uri: Arc<AsyncRwLock<Option<String>>>,
    /// Current playback state and information.
    pub playback: Arc<RwLock<Option<Playback>>>,
    /// Handler for managing playback operations.
    pub playback_handler: Arc<RwLock<Option<PlaybackHandler>>>,
    renderer: Renderer,
    find: Find,
    /// What the renderer was told to play. Locked while the renderer is told or asked
    /// something, so that never two of them mix.
    stream: Arc<AsyncMutex<Option<Stream>>>,
    /// How many [`VolumeRequest`]s there are. Locked while the volume of the playback changes,
    /// so that what the renderer is at never takes the place of what somebody asked for.
    volume_requests: Arc<Mutex<usize>>,
    /// Whether there are new listeners who don't know how loud the renderer is.
    is_volume_wanted: Arc<AtomicBool>,
    buffering: Arc<AtomicBool>,
}

impl std::fmt::Debug for UpnpPlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpnpPlayer")
            .field("id", &self.id)
            .field("source", &self.source)
            .field("transport_uri", &self.transport_uri)
            .field("playback", &self.playback)
            .field("renderer", &self.renderer)
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

/// Reads `lock`, also when somebody panicked while they held it.
fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// Writes to `lock`, also when somebody panicked while they held it.
fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait]
impl Player for UpnpPlayer {
    async fn before_play_playback(&self, seek: Option<f64>) -> Result<(), PlayerError> {
        log::trace!("before_play_playback: seek={seek:?}");
        self.playback()?;
        // Whatever plays, or is about to, makes way
        self.renew_abort();
        Ok(())
    }

    /// Plays the current track, and returns `Ok` once it played to its end.
    async fn trigger_play(&self, seek: Option<f64>) -> Result<(), PlayerError> {
        log::debug!("trigger_play: seek={seek:?}");
        let playback = self.playback()?;
        let abort = playback.abort.clone();

        let played = async {
            let track = self.handover(&playback).await?;
            // On its own, so that a request to the renderer is never cut off halfway
            let id = switchy_async::runtime::Handle::current()
                .spawn_with_name("upnp: Start track", {
                    let player = self.clone();
                    async move { player.start(&track, &playback, seek).await }
                })
                .await??;
            self.follow(id).await
        };

        let result = switchy_async::select! {
            () = abort.cancelled() => Err(PlayerError::Cancelled),
            result = played => result,
        };
        log::debug!("trigger_play: ended with {result:?}");
        if !abort.is_cancelled() {
            self.set_buffering(false);
        }
        result
    }

    async fn trigger_stop(&self) -> Result<(), PlayerError> {
        log::info!("Stopping playback");
        self.playback()?;

        let mut stream = self.stream.lock().await;
        // What somebody else plays there isn't ours to stop
        if stream.is_some() || self.is_playing_own_stream().await {
            if let Err(error) = self.renderer.stop().await {
                if let Some(stream) = stream.as_mut() {
                    // It still plays: tell so
                    stream.told_playing = None;
                }
                return Err(error.into());
            }
            *stream = None;
        }
        self.renew_abort();
        drop(stream);

        self.set_buffering(false);
        self.set_playing(false);
        Ok(())
    }

    async fn trigger_seek(&self, seek: f64) -> Result<(), PlayerError> {
        log::info!("trigger_seek: seek={seek}");
        if !seek.is_finite() || seek < 0.0 {
            return Err(PlayerError::Seek(format!("Invalid position: {seek}")));
        }

        let mut stream = self.stream.lock().await;
        let playback = self.playback()?;
        let media = playback.current_item().map(MediaItem::media_ref);
        if let Some(stream) = stream
            .as_mut()
            .filter(|stream| stream.is_live() && Some(&stream.media) == media.as_ref())
        {
            match stream.follower.phase() {
                Phase::Starting | Phase::Buffering => stream.pending_seek = Some(seek),
                // It's started anew there next
                Phase::Paused if playback.playing => {}
                phase => match self.renderer.seek(seek).await {
                    Ok(()) => {
                        stream.pending_seek = None;
                        stream.follower.seeked(seek, stream.started.elapsed());
                    }
                    // Some only seek while they play
                    Err(DeviceError::Refused(_)) if phase == Phase::Paused => {
                        stream.pending_seek = Some(seek);
                        stream.follower.seeked(seek, stream.started.elapsed());
                    }
                    Err(error) => return Err(error.into()),
                },
            }
        }
        drop(stream);

        self.change_playback(|playback| playback.progress = seek);
        Ok(())
    }

    async fn trigger_pause(&self) -> Result<(), PlayerError> {
        log::info!("trigger_pause: pausing playback");
        self.playback()?;

        let mut stream = self.stream.lock().await;
        if let Some(stream) = stream.as_mut().filter(|stream| stream.is_live()) {
            let starting = stream.follower.phase() == Phase::Starting;
            if let Err(error) = self.renderer.pause(starting).await {
                // It still plays: tell so
                stream.told_playing = None;
                return Err(error.into());
            }
            stream.follower.paused();
            stream.told_playing = Some(false);
        } else {
            // The next track doesn't begin, and the one before it ends
            if stream.is_some() {
                self.renderer.stop().await?;
                *stream = None;
            } else if self.is_playing_own_stream().await {
                // It plays on from before a restart
                self.renderer.pause(false).await?;
                if let Ok(position) = self.renderer.observe().await.map(|seen| seen.position) {
                    self.change_playback(|playback| {
                        playback.progress = position.unwrap_or(playback.progress);
                    });
                }
            }
            self.renew_abort();
        }
        drop(stream);

        self.set_buffering(false);
        self.set_playing(false);
        Ok(())
    }

    async fn trigger_resume(&self) -> Result<(), PlayerError> {
        log::info!("trigger_resume: resuming playback");
        let playback = self.playback()?;

        let mut stream = self.stream.lock().await;
        // Another track may have been chosen while it was paused
        if let Some(stream) = stream.as_mut().filter(|stream| self.is_current(stream))
            && !self
                .renderer
                .state()
                .await?
                .is_some_and(TransportState::is_stopped)
        {
            self.renderer.resume().await?;
            stream.follower.resumed();
            stream.told_playing = Some(true);
            stream.told_volume = false;
            self.set_playing(true);
            return Ok(());
        }
        drop(stream);

        // It was stopped meanwhile, or has another track: play from where the playback is
        let handler = read(&self.playback_handler).clone();
        let Some(mut handler) = handler else {
            return Err(PlayerError::Renderer(
                self.renderer.complaint("has nothing to resume"),
            ));
        };
        handler
            .play_playback(
                Some(playback.progress),
                Some(DEFAULT_PLAYBACK_RETRY_OPTIONS),
            )
            .await
    }

    async fn trigger_volume(&self, volume: f64) -> Result<(), PlayerError> {
        let request = self.request_volume(volume)?;
        let stream = self.stream.lock().await;
        // Of several requests that waited, each sends the newest volume
        let volume = self.playback()?.volume.load(Ordering::SeqCst);
        drop(request);

        let mut set = self.renderer.set_volume(volume).await;
        if stream.is_none()
            && matches!(
                set,
                Err(DeviceError::Unreachable(_) | DeviceError::NoAnswer(_))
            )
            && self.find_again().await
        {
            set = self.renderer.set_volume(volume).await;
        }
        if matches!(set, Err(DeviceError::Refused(_))) {
            // It's as loud as it was: tell so
            self.follow_volume(false).await;
        }
        drop(stream);
        Ok(set?)
    }

    fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
        Ok(ApiPlaybackStatus {
            active_playbacks: read(&self.playback).clone().map(Into::into),
        })
    }

    fn get_source(&self) -> PlayerSource {
        read(&self.source).clone()
    }

    fn change_source(&self, source: &PlayerSource) -> bool {
        write(&self.source).clone_from(source);
        true
    }
}

impl UpnpPlayer {
    /// Creates a new `UPnP` player instance for controlling a `UPnP` device, whose
    /// `AVTransport` service is `service`.
    #[must_use]
    pub fn new(
        source_to_music_api: Arc<Box<dyn SourceToMusicApi + Send + Sync>>,
        device: Device,
        service: Service,
        source: PlayerSource,
    ) -> Self {
        Self {
            id: switchy_random::rng().next_u64(),
            source_to_music_api,
            source: Arc::new(RwLock::new(source)),
            transport_uri: Arc::new(AsyncRwLock::new(None)),
            playback: Arc::new(RwLock::new(None)),
            playback_handler: Arc::new(RwLock::new(None)),
            renderer: Renderer::new(device, service),
            find: Arc::new(|udn| {
                Box::pin(async move {
                    if let Err(error) = switchy_upnp::rescan_devices().await {
                        log::warn!("Couldn't look for {udn} again: {error}");
                    }
                    switchy_upnp::get_device(&udn).ok()
                })
            }),
            stream: Arc::new(AsyncMutex::new(None)),
            volume_requests: Arc::default(),
            is_volume_wanted: Arc::default(),
            buffering: Arc::default(),
        }
    }

    /// The `UPnP` device being controlled.
    #[must_use]
    pub fn device(&self) -> Device {
        self.renderer.device()
    }

    /// Has the player reach the renderer where `device` is, which is the same renderer, for
    /// one that got another address. Does nothing if it's still at the same.
    pub fn move_to(&self, device: Device) {
        self.renderer.move_to(device);
    }

    /// Reads the volume the renderer is at, from 0.0 to 1.0. Returns `None` if it has none,
    /// or doesn't tell it.
    pub async fn volume(&self) -> Option<f64> {
        let volume = self.renderer.volume().await.ok()??;
        Some(volume.level())
    }

    /// Has the listeners told how loud the renderer is once it's looked at next, even if it's as
    /// loud as before: some of them may be new. Does nothing while it doesn't play.
    pub fn tell_volume(&self) {
        self.is_volume_wanted.store(true, Ordering::SeqCst);
    }

    /// Looks whether the renderer still plays the current track from before this server or
    /// app was started again, and marks the playback as playing if so: else there'd be
    /// nothing to pause.
    pub async fn recognize_stream(&self) {
        let stream = self.stream.lock().await;
        if stream.is_some() || self.playback().map_or(true, |playback| playback.playing) {
            return;
        }
        if self.is_playing_own_stream().await
            && matches!(
                self.renderer.state().await,
                Ok(Some(
                    TransportState::Playing | TransportState::Transitioning
                ))
            )
        {
            log::debug!("recognize_stream: id={} plays on", self.id);
            if let Some(playback) = write(&self.playback).as_mut() {
                playback.playing = true;
            }
        }
        drop(stream);
    }

    /// Whether the renderer is still playing the stream this player last handed it.
    ///
    /// Asks the renderer for the URI it's set to play and compares it to the one this player
    /// gave it. A player that gave it none yet, such as after a restart, recognizes the
    /// current track of its playback by where the player's server has it. A renderer that
    /// moved on to something else (another app or another server), or one that can't be
    /// reached is not ours.
    pub async fn is_playing_own_stream(&self) -> bool {
        let handed = self.transport_uri.read().await.clone();
        let own_uri = if let Some(uri) = &handed {
            uri.clone()
        } else {
            let Some(uri) = self.current_track_uri().await else {
                log::debug!("is_playing_own_stream: id={} never played here", self.id);
                return false;
            };
            uri
        };

        match self.renderer.current_uri().await {
            Ok(Some(current_uri)) => {
                let own = if handed.is_some() {
                    is_same_uri(&own_uri, &current_uri)
                } else {
                    is_same_track(&own_uri, &current_uri)
                };
                log::debug!("is_playing_own_stream: id={} own={own}", self.id);
                own
            }
            Ok(None) => {
                log::debug!("is_playing_own_stream: id={} has nothing loaded", self.id);
                false
            }
            Err(e) => {
                log::warn!(
                    "is_playing_own_stream: id={} could not read the current URI: {e}",
                    self.id
                );
                false
            }
        }
    }

    /// The URI the renderer is handed for the current track, but for its quality.
    async fn current_track_uri(&self) -> Option<String> {
        let playback = self.playback().ok()?;
        let item = playback.current_item()?;
        get_media_url(
            &item.media_ref(),
            &self.get_source(),
            Some(&playback.profile),
            playback.quality,
            playback.source_quality(),
            true,
        )
        .await
        .ok()
        .map(|(uri, _)| uri)
    }

    /// Stops playback through `handler` if the renderer is still playing this player's
    /// stream, and leaves it alone otherwise.
    ///
    /// Returns whether it was stopped.
    ///
    /// # Errors
    ///
    /// * If the renderer is playing this player's stream and stopping it failed
    pub async fn stop_if_own_stream(
        &self,
        handler: &mut PlaybackHandler,
    ) -> Result<bool, PlayerError> {
        if !self.is_playing_own_stream().await {
            log::debug!(
                "stop_if_own_stream: leaving id={} alone, it isn't playing our stream",
                self.id
            );
            return Ok(false);
        }

        handler
            .update_playback(
                true,
                None,
                Some(true),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                true,
                None,
            )
            .await?;

        Ok(true)
    }

    fn playback(&self) -> Result<Playback, PlayerError> {
        read(&self.playback)
            .clone()
            .ok_or(PlayerError::NoPlayersPlaying)
    }

    /// Changes the playback, and tells the listeners.
    fn change_playback(&self, change: impl FnOnce(&mut Playback)) {
        let (playback, old) = {
            let mut binding = write(&self.playback);
            let Some(playback) = binding.as_mut() else {
                return;
            };
            let old = playback.clone();
            change(playback);
            let playback = playback.clone();
            drop(binding);
            (playback, old)
        };
        trigger_playback_event(&playback, &old);
    }

    fn set_playing(&self, playing: bool) {
        self.change_playback(|playback| playback.playing = playing);
    }

    /// Ends whatever plays. What plays next has a new token.
    fn renew_abort(&self) {
        if let Some(playback) = write(&self.playback).as_mut() {
            playback.abort.cancel();
            playback.abort = CancellationToken::new();
        }
    }

    fn set_buffering(&self, buffering: bool) {
        if self.buffering.swap(buffering, Ordering::SeqCst) == buffering {
            return;
        }
        if let Ok(playback) = self.playback() {
            tell(&playback, |update| update.buffering = Some(buffering));
        }
    }

    /// Has the playback be at `volume`, which somebody asked for, until the renderer was told.
    fn request_volume(&self, volume: f64) -> Result<VolumeRequest, PlayerError> {
        let playback = self.playback()?;
        let mut requests = lock(&self.volume_requests);
        *requests += 1;
        // The renderer may have been looked at since the playback was given the volume
        let before = playback.volume.load(Ordering::SeqCst);
        if (before - volume).abs() > f64::EPSILON {
            playback.volume.store(volume, Ordering::SeqCst);
            tell(&playback, |update| update.volume = Some(volume));
        }
        drop(requests);
        Ok(VolumeRequest(self.volume_requests.clone()))
    }

    /// Has the playback be as loud as the renderer is, and tells the listeners if that's
    /// another volume than before, or in any case if `always`.
    async fn follow_volume(&self, always: bool) -> Heard {
        let volume = match self.renderer.volume().await {
            Ok(Some(volume)) => volume,
            Ok(None) if !self.renderer.has_volume() => return Heard::Nothing,
            Ok(None) | Err(DeviceError::Unreachable(_)) => return Heard::NothingYet,
            Err(_) => return Heard::Nothing,
        };
        let requests = lock(&self.volume_requests);
        let Some(playback) = self.playback().ok().filter(|_| *requests == 0) else {
            return Heard::NothingYet;
        };
        let known = playback.volume.load(Ordering::SeqCst);
        let is_there = volume.is_at(known);
        let level = if is_there { known } else { volume.level() };
        if !is_there {
            log::debug!("follow_volume: the renderer is at {level}");
            playback.volume.store(level, Ordering::SeqCst);
        }
        if always || !is_there {
            tell(&playback, |update| update.volume = Some(level));
        }
        drop(requests);
        Heard::Volume
    }

    /// Looks for the renderer on the network, after it didn't answer. Returns whether it's
    /// at another address now.
    async fn find_again(&self) -> bool {
        let find = (self.find)(self.device().udn().to_string());
        let Ok(Some(device)) = timeout(self.renderer.timing.start, find).await else {
            return false;
        };
        self.renderer.move_to(device)
    }

    /// What the renderer has to know to load the current track.
    async fn handover(&self, playback: &Playback) -> Result<Handover, PlayerError> {
        let item = playback
            .current_item()
            .ok_or(PlayerError::PositionOutOfBounds(playback.position))?;
        let media = item.media_ref();
        let source_format = item.stream_format();
        let quality = renderer_quality(item, source_format.as_ref(), playback.quality);
        let source = self.get_source();
        let url = |use_local_network_ip| {
            get_media_url(
                &media,
                &source,
                Some(&playback.profile),
                quality,
                playback.source_quality(),
                use_local_network_ip,
            )
        };

        let (transport_uri, _) = url(true).await?;
        log::debug!("handover: transport_uri={transport_uri}");
        // Describe the bytes the renderer will actually get (spec/audio-pipeline D15).
        let (mime_type, features) = served_format(source_format.as_ref(), quality);
        // The size, only when the server states it exactly (a passthrough, or a transcode
        // with a fixed byte layout or a completed shared run).
        let (local_transport_uri, headers) = url(false).await?;
        let mut didl = didl_item(item, &transport_uri);
        let urls = std::iter::once(&transport_uri)
            .chain(&didl.album_art_uri)
            .cloned()
            .collect();
        let limit = self.renderer.timing.start;
        let (size, signed) = join(
            timeout(limit, exact_size(&local_transport_uri, headers.clone())),
            timeout(
                limit,
                signed_urls(&source, &local_transport_uri, headers, urls),
            ),
        )
        .await;
        let size = size.ok().flatten();
        let mut signed = signed.ok().flatten().unwrap_or_default().into_iter();
        let transport_uri = signed.next().unwrap_or(transport_uri);
        if let Some(uri) = signed.next() {
            didl.album_art_uri = Some(uri);
        }

        Ok(Handover {
            transport_uri,
            mime_type,
            features,
            didl,
            size,
        })
    }

    /// Has the renderer play `track`, the current one of `playback`. Returns the stream's id.
    async fn start(
        &self,
        track: &Handover,
        playback: &Playback,
        seek: Option<f64>,
    ) -> Result<u64, PlayerError> {
        let mut stream = self.stream.lock().await;
        if playback.abort.is_cancelled() {
            return Err(PlayerError::Cancelled);
        }
        let item = playback
            .current_item()
            .ok_or(PlayerError::PositionOutOfBounds(playback.position))?;

        self.set_buffering(true);
        self.renderer.forget_instances();
        let mut state = self.renderer.state().await;
        if matches!(
            state,
            Err(DeviceError::Unreachable(_) | DeviceError::NoAnswer(_))
        ) && self.find_again().await
        {
            state = self.renderer.state().await;
        }
        let state = state.map_err(DeviceError::starting)?;
        if !state.is_some_and(TransportState::is_stopped)
            && let Err(error) = self.renderer.stop().await
        {
            // Many load a new track all the same
            log::warn!("start: {error}");
        }
        *stream = None;

        *self.transport_uri.write().await = Some(track.transport_uri.clone());
        self.renderer
            .load(track)
            .await
            .map_err(DeviceError::starting)?;

        self.renderer.play_once().await;
        let tells_volume = self.follow_volume(false).await != Heard::Nothing;

        if playback.abort.is_cancelled() {
            return Err(PlayerError::Cancelled);
        }
        let id = switchy_random::rng().next_u64();
        let duration = Some(item.duration()).filter(|duration| *duration > 0.0);
        *stream = Some(Stream {
            id,
            playback_id: playback.id,
            media: item.media_ref(),
            abort: playback.abort.clone(),
            started: Instant::now(),
            follower: Follower::new(track.transport_uri.clone(), duration, self.renderer.timing),
            pending_seek: seek.filter(|seek| *seek > 0.0),
            told_playing: None,
            told_start: false,
            lost_since: None,
            looked_at: Instant::now(),
            paused_since: None,
            tells_volume,
            told_volume: false,
        });
        match self.renderer.play().await {
            Ok(()) => {}
            // It may only be slow, which is seen when it's followed
            Err(DeviceError::NoAnswer(error)) => log::warn!("start: {error}"),
            Err(error) => {
                // It may play it all the same: the stream stays, but only to be stopped
                if let Some(stream) = stream.as_mut() {
                    stream.abort = CancellationToken::new();
                    stream.abort.cancel();
                }
                return Err(error.starting());
            }
        }
        if let Some(stream) = stream.as_mut() {
            // Not the time the answer took
            stream.started = Instant::now();
        }
        drop(stream);
        Ok(id)
    }

    /// Follows the renderer through the stream `id`, and tells the listeners how it goes.
    /// Returns `Ok` once it played to its end.
    async fn follow(&self, id: u64) -> Result<(), PlayerError> {
        loop {
            sleep(self.renderer.timing.poll).await;

            let mut binding = self.stream.lock().await;
            let Some(stream) = binding
                .as_mut()
                .filter(|stream| stream.id == id && stream.is_live())
            else {
                return Err(PlayerError::Cancelled);
            };
            if stream.is_resting(&self.renderer.timing) {
                continue;
            }
            if let Some(end) = self.look(stream).await {
                if matches!(end, Ok(End::Failed))
                    && let Err(error) = self.renderer.stop().await
                {
                    // Nobody would follow it if it began after all
                    log::warn!("follow: {error}");
                }
                let result = match end {
                    Ok(End::Finished) if self.is_current(stream) => Ok(()),
                    // Finished while something else was asked for, which comes next
                    Ok(End::Finished | End::StoppedElsewhere | End::Replaced) => {
                        Err(PlayerError::Cancelled)
                    }
                    Ok(End::Failed) => Err(PlayerError::Renderer(
                        self.renderer.complaint("couldn't play the track"),
                    )),
                    Err(error) => Err(error),
                };
                *binding = None;
                return result;
            }
            drop(binding);
        }
    }

    /// Looks once at what the renderer does with `stream`. Returns how it ended, if it did.
    async fn look(&self, stream: &mut Stream) -> Option<Result<End, PlayerError>> {
        stream.looked_at = Instant::now();
        let observation = match self.renderer.observe().await {
            Ok(observation) => observation,
            Err(error) => {
                let since = *stream.lost_since.get_or_insert_with(Instant::now);
                return (since.elapsed() >= self.renderer.timing.lost).then(|| {
                    log::error!("look: {error}");
                    Err(PlayerError::Renderer(
                        self.renderer.complaint("stopped answering"),
                    ))
                });
            }
        };
        stream.lost_since = None;
        // Not its address, which may play without a sign-in
        log::trace!(
            "look: state={:?} position={:?}",
            observation.state,
            observation.position
        );

        if let Some(end) = stream
            .follower
            .observe(stream.started.elapsed(), &observation)
        {
            log::debug!("look: the track ended: {end:?}");
            return Some(Ok(end));
        }

        let phase = stream.follower.phase();
        self.set_buffering(matches!(phase, Phase::Starting | Phase::Buffering));
        if phase == Phase::Playing
            && let Some(seek) = stream.pending_seek.take()
        {
            match self.renderer.seek(seek).await {
                Ok(()) => stream.follower.seeked(seek, stream.started.elapsed()),
                // It plays all the same
                Err(error) => {
                    if let Ok(playback) = self.playback() {
                        send_playback_error(&playback, &error.into());
                    }
                }
            }
        }
        if matches!(phase, Phase::Playing | Phase::Paused) {
            self.tell_progress(stream, phase == Phase::Playing);
        }
        if phase == Phase::Paused {
            stream.paused_since.get_or_insert_with(Instant::now);
            stream.told_volume = false;
        } else {
            stream.paused_since = None;
        }
        if stream.tells_volume {
            // Who hears that it plays also hears how loud, as nobody follows it in between
            if phase == Phase::Playing && self.is_volume_wanted.swap(false, Ordering::SeqCst) {
                stream.told_volume = false;
            }
            let is_news = phase == Phase::Playing && !stream.told_volume;
            let heard = self.follow_volume(is_news).await;
            stream.tells_volume = heard != Heard::Nothing;
            stream.told_volume |= is_news && heard == Heard::Volume;
        }
        None
    }

    /// Whether `stream` is still what the playback is at.
    fn is_current(&self, stream: &Stream) -> bool {
        read(&self.playback)
            .as_ref()
            .is_some_and(|playback| is_playback_at(playback, stream))
    }

    /// Tells the listeners where in `stream` the renderer is, and whether it plays.
    fn tell_progress(&self, stream: &mut Stream, playing: bool) {
        let progress = stream.follower.position();
        let (playback, old) = {
            let mut binding = write(&self.playback);
            let Some(playback) = binding
                .as_mut()
                .filter(|playback| is_playback_at(playback, stream))
            else {
                return;
            };
            let old = playback.clone();
            if stream.told_playing != Some(playing) {
                playback.playing = playing;
            }
            // Where it's paused, it may have been moved to
            if stream.pending_seek.is_none() {
                playback.progress = progress;
            }
            let playback = playback.clone();
            drop(binding);
            (playback, old)
        };
        stream.told_playing = Some(playing);
        if playing && !std::mem::replace(&mut stream.told_start, true) {
            tell(&playback, |update| {
                update.playing = Some(true);
                update.seek = Some(progress);
            });
        }
        trigger_playback_event(&playback, &old);
    }
}

/// Whether the URI a renderer reports is of the same track as `own` on the same server, in
/// whatever quality. Renderers report it either as given or still XML-escaped.
fn is_same_track(own: &str, reported: &str) -> bool {
    /// The address, the kind of media, its id, its source, and the profile
    fn track(uri: &str) -> Option<(&str, [Option<&str>; 4])> {
        let (address, query) = uri.split_once('?')?;
        let value = |key: &str| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
        };
        Some((
            address,
            ["type", "id", "source", "moosicboxProfile"].map(value),
        ))
    }
    let reported = reported.trim().replace("&amp;", "&");
    track(own).is_some_and(|own| track(&reported) == Some(own))
}

/// Whether `playback` is at the track of `stream`, and nothing else is to play.
fn is_playback_at(playback: &Playback, stream: &Stream) -> bool {
    playback.id == stream.playback_id
        && stream.is_live()
        && playback
            .current_item()
            .is_some_and(|item| item.media_ref() == stream.media)
}

/// Tells the listeners an update of `playback`.
fn tell(playback: &Playback, change: impl FnOnce(&mut UpdateSession)) {
    let Some(playback_target) = playback.playback_target.clone() else {
        return;
    };
    let mut update = UpdateSession {
        session_id: playback.session_id,
        profile: playback.profile.clone(),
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
    change(&mut update);
    send_playback_event(&update, playback);
}

impl From<UpnpPlayer> for AudioOutputInfo {
    // A renderer pulls the track over HTTP: there is no local device to open.
    fn from(player: UpnpPlayer) -> Self {
        Self {
            id: format!("upnp:{}", player.device().udn()),
            name: player.device().friendly_name().to_string(),
            spec: StreamSpec::new(384_000, ChannelLayout::Stereo, SampleFormat::F32),
        }
    }
}

/// Represents a `UPnP` `AVTransport` service for audio output.
#[derive(Clone)]
pub struct UpnpAvTransportService {
    /// The `UPnP` device providing the `AVTransport` service.
    pub device: Device,
    /// The `AVTransport` service instance.
    pub service: Service,
}

impl From<UpnpAvTransportService> for AudioOutputInfo {
    // A renderer pulls the track over HTTP: there is no local device to open.
    fn from(player: UpnpAvTransportService) -> Self {
        Self {
            id: format!("upnp:{}", player.device.udn()),
            name: player.device.friendly_name().to_string(),
            spec: StreamSpec::new(384_000, ChannelLayout::Stereo, SampleFormat::F32),
        }
    }
}

/// The quality a renderer is served `item` (its catalog's `source` format) at: `quality`,
/// except that an item that may hold video (a video, whose source picks its container on
/// resolution, unless its catalog says it's audio only; or anything whose catalog lists a
/// video stream) is transcoded to FLAC rather than passed through, so the renderer is
/// never handed a video container. A track whose format the catalog doesn't know (as
/// Tidal's and Qobuz's) is audio, and keeps `quality`.
fn renderer_quality(
    item: &MediaItem,
    source: Option<&StreamFormat>,
    quality: PlaybackQuality,
) -> PlaybackQuality {
    let may_hold_video = match item {
        MediaItem::Video(_) => source.is_none_or(StreamFormat::has_video),
        MediaItem::Track(_) => source.is_some_and(StreamFormat::has_video),
    };
    if quality.format != AudioFormat::Source || !may_hold_video {
        return quality;
    }
    "FLAC"
        .parse::<AudioFormat>()
        .map_or(quality, |flac| PlaybackQuality {
            format: flac,
            ..quality
        })
}

/// The `DIDL-Lite` metadata a renderer shows for `item`, from what it plays as: its title,
/// its subtitle (a track's artist, a video's channel) as creator and artist, its album and
/// number when it's a track, its length, and its artwork (a thumbnail as it is, an album
/// cover from the server that serves `transport_uri`).
fn didl_item(item: &MediaItem, transport_uri: &str) -> DidlItem {
    let (album, original_track_number) = match item {
        MediaItem::Track(track) => (Some(track.album.clone()), Some(track.number)),
        MediaItem::Video(_) => (None, None),
    };
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let duration = item.duration().ceil() as u32;
    DidlItem {
        title: Some(item.title().to_string()),
        creator: item.subtitle().map(ToString::to_string),
        artist: item.subtitle().map(ToString::to_string),
        album: album.filter(|album| !album.is_empty()),
        original_track_number,
        duration: Some(duration),
        album_art_uri: item
            .artwork()
            .and_then(|artwork| artwork_uri(&artwork, transport_uri)),
    }
}

/// Where a renderer fetches `artwork`: from the server serving `transport_uri`, with the
/// same profile (`/files/albums/{id}/{size}`, `/files/videos/{id}/{size}`, ...), so a
/// renderer never fetches an image from where a source keeps it.
fn artwork_uri(artwork: &ArtworkRef, transport_uri: &str) -> Option<String> {
    let (base, query) = transport_uri.split_once("/files/")?;
    let query = query.split_once('?').map_or("", |(_, query)| query);
    let profile = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("moosicboxProfile="));
    let mut uri = format!("{base}{}", artwork.server_path(600, 600));
    if let Some(profile) = profile {
        uri.push_str("&moosicboxProfile=");
        uri.push_str(profile);
    }
    Some(uri)
}

/// The MIME type and DLNA features (`protocolInfo`'s fourth field) of what the server serves
/// for an item whose source is `source` played at `quality`: the source itself, or its
/// transcode (a source already in the format is re-encoded when a bitrate is asked for).
fn served_format(source: Option<&StreamFormat>, quality: PlaybackQuality) -> (String, String) {
    const FLAGS: &str = "01700000000000000000000000000000";
    let passthrough = quality.format == AudioFormat::Source
        || source.is_some_and(|source| source.passes_through(&quality));
    let content_type = source.and_then(StreamFormat::content_type);
    let source = source
        .and_then(StreamFormat::as_audio_format)
        .map(|format| format.as_ref().to_string());
    let quality = quality.format.as_ref();
    let (mime_type, profile) = if passthrough {
        match source.as_deref() {
            Some("MP3") => ("audio/mpeg", Some("MP3")),
            Some("AAC") => ("audio/mp4", None),
            Some("OPUS") => ("audio/ogg", None),
            // Its own container's type (audio/webm, audio/mp4, ...)
            _ => (content_type.unwrap_or("audio/flac"), None),
        }
    } else {
        match quality {
            "MP3" => ("audio/mpeg", Some("MP3")),
            "AAC" => ("audio/aac", None),
            "OPUS" => ("audio/ogg; codecs=opus", None),
            _ => ("audio/flac", None),
        }
    };
    // Every response seeks by time; byte seek too when it is byte addressable: the file
    // itself, or MP3 transcoded from a lossless source (a fixed byte layout).
    let lossless = matches!(source.as_deref(), Some("FLAC") | None);
    let byte_seek = passthrough || (quality == "MP3" && lossless);
    let features = format!(
        "{}DLNA.ORG_OP=1{};DLNA.ORG_CI={};DLNA.ORG_FLAGS={FLAGS}",
        profile.map_or_else(String::new, |profile| format!("DLNA.ORG_PN={profile};")),
        u8::from(byte_seek),
        u8::from(!passthrough),
    );
    (mime_type.to_string(), features)
}

/// `urls` as the renderer can fetch them from a server that requires sign-in, which the
/// renderer can't do itself. The server is the one at `local_uri`, which takes `headers`.
///
/// `None` if it doesn't sign them: it's older, or this app isn't signed in to it because it
/// needn't be. Addresses through the tunnel have a signature already.
async fn signed_urls(
    source: &PlayerSource,
    local_uri: &str,
    headers: Option<BTreeMap<String, String>>,
    urls: Vec<String>,
) -> Option<Vec<String>> {
    if matches!(source, PlayerSource::Remote { query: Some(_), .. }) {
        return None;
    }
    let (server, _) = local_uri.split_once("/files/")?;
    let count = urls.len();
    let mut request = switchy_http::Client::new()
        .post(&format!("{server}{MEDIA_URLS_PATH}"))
        .json(&MediaUrls { urls });
    for (key, value) in headers.unwrap_or_default() {
        request = request.header(&key, &value);
    }
    let response = match request.send().await {
        Ok(response) if response.status().is_success() => response.json::<MediaUrls>().await,
        Ok(response) => {
            log::debug!("The server doesn't sign addresses: {}", response.status());
            return None;
        }
        Err(error) => Err(error),
    };
    match response {
        Ok(signed) if signed.urls.len() == count => Some(signed.urls),
        Ok(_) => None,
        Err(error) => {
            log::warn!("Couldn't have the renderer's addresses signed: {error}");
            None
        }
    }
}

/// The track's size when the server states it exactly (a `Content-Length`), else `None`.
async fn exact_size(url: &str, headers: Option<BTreeMap<String, String>>) -> Option<u64> {
    let mut request = switchy_http::Client::new().head(url);
    for (key, value) in headers.unwrap_or_default() {
        request = request.header(&key, &value);
    }
    match request.send().await {
        Ok(mut response) => response
            .headers()
            .get("content-length")
            .and_then(|length| length.parse::<u64>().ok()),
        Err(error) => {
            log::debug!("Could not read the size of {url}: {error}");
            None
        }
    }
}

#[cfg(test)]
mod served_format_tests {
    use moosicbox_media_models::ArtworkRef;
    use moosicbox_music_api::models::{AudioCodec, ContainerFormat, VideoCodec, VideoStreamInfo};
    use moosicbox_music_models::{ApiSource, Track};
    use moosicbox_video_models::{ChannelRef, Thumbnail, Video};

    use super::*;

    fn stream(format: AudioFormat) -> Option<StreamFormat> {
        StreamFormat::from_audio_format(format)
    }

    #[test]
    fn didl_describes_what_is_served() {
        let format = |name: &str| name.parse::<AudioFormat>().ok();
        let flac = format("FLAC").and_then(stream);
        let source = PlaybackQuality::new(AudioFormat::Source);
        // A FLAC file passed through: its own type, time and byte seek, not converted.
        let (mime, features) = served_format(flac.as_ref(), source);
        assert_eq!(mime, "audio/flac");
        assert!(
            features.starts_with("DLNA.ORG_OP=11;DLNA.ORG_CI=0;"),
            "{features}"
        );
        if let Some(mp3) = format("MP3") {
            // FLAC to MP3: a fixed byte layout, so byte seek too; converted.
            let (mime, features) = served_format(flac.as_ref(), mp3.into());
            assert_eq!(mime, "audio/mpeg");
            assert!(
                features.starts_with("DLNA.ORG_PN=MP3;DLNA.ORG_OP=11;DLNA.ORG_CI=1;"),
                "{features}"
            );
        }
        if let Some(aac) = format("AAC") {
            // An AAC transcode is ADTS, time seek only.
            let (mime, features) = served_format(flac.as_ref(), aac.into());
            assert_eq!(mime, "audio/aac");
            assert!(
                features.starts_with("DLNA.ORG_OP=10;DLNA.ORG_CI=1;"),
                "{features}"
            );
            // An AAC file at a chosen bitrate is re-encoded, not passed through.
            let quality = PlaybackQuality::new(aac).with_bitrate(Some(128));
            let (mime, features) = served_format(stream(aac).as_ref(), quality);
            assert_eq!(mime, "audio/aac");
            assert!(
                features.starts_with("DLNA.ORG_OP=10;DLNA.ORG_CI=1;"),
                "{features}"
            );
            // Without one it is the file itself.
            let (mime, _) = served_format(stream(aac).as_ref(), quality.format.into());
            assert_eq!(mime, "audio/mp4");
        }
        // Opus in WebM passed through is its own container's type
        let webm = StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus);
        let (mime, _) = served_format(Some(&webm), source);
        assert_eq!(mime, "audio/webm");
    }

    #[test]
    fn a_renderer_is_never_handed_a_video_container() {
        let source = PlaybackQuality::new(AudioFormat::Source);
        let flac = "FLAC".parse::<AudioFormat>().ok();
        let transcoded = flac.unwrap_or(AudioFormat::Source);
        let video_item = MediaItem::Video(Video::default());
        let track_item = MediaItem::Track(Track::default());
        // A video's source is picked on resolution: transcoded
        assert_eq!(
            renderer_quality(&video_item, None, source).format,
            transcoded
        );
        // A source holding video: transcoded
        let video = StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
            .with_video(VideoStreamInfo::new(VideoCodec::H264));
        assert_eq!(
            renderer_quality(&video_item, Some(&video), source).format,
            transcoded
        );
        assert_eq!(
            renderer_quality(&track_item, Some(&video), source).format,
            transcoded
        );
        // An audio source passes through, a video's included
        let audio = StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac);
        assert_eq!(
            renderer_quality(&track_item, Some(&audio), source).format,
            AudioFormat::Source
        );
        assert_eq!(
            renderer_quality(&video_item, Some(&audio), source).format,
            AudioFormat::Source
        );
        // A track whose format its catalog doesn't know (Tidal's, Qobuz's) is audio: it
        // passes through as before
        assert_eq!(
            renderer_quality(&track_item, None, source).format,
            AudioFormat::Source
        );
        // A format asked for is kept
        if let Ok(mp3) = "MP3".parse::<AudioFormat>() {
            assert_eq!(renderer_quality(&video_item, None, mp3.into()).format, mp3);
        }
    }

    const URI: &str = "http://192.168.1.2:8001/files/media?type=TRACK&id=1&quality=HIGHEST&moosicboxProfile=master";

    #[test]
    fn a_videos_didl_has_its_channel_and_thumbnail() {
        let tube = ApiSource::register("UpnpTube", "Upnp Tube");
        let video = MediaItem::Video(Video {
            id: "v1".into(),
            title: "A video".to_string(),
            duration: 61.2,
            channel: Some(ChannelRef::new("chan", "The Channel")),
            thumbnails: vec![Thumbnail {
                url: "https://img.example/a.jpg".to_string(),
                width: Some(480),
                height: Some(360),
            }],
            api_source: tube,
            ..Video::default()
        });

        assert_eq!(
            didl_item(&video, URI),
            DidlItem {
                title: Some("A video".to_string()),
                creator: Some("The Channel".to_string()),
                artist: Some("The Channel".to_string()),
                album: None,
                original_track_number: None,
                duration: Some(62),
                // From the server, never from where the source keeps it
                album_art_uri: Some(
                    "http://192.168.1.2:8001/files/videos/v1/600x600?source=UpnpTube&moosicboxProfile=master"
                        .to_string()
                ),
            }
        );
    }

    #[test]
    fn a_tracks_didl_has_its_artist_album_and_cover() {
        let track = MediaItem::Track(Track {
            title: "A track".to_string(),
            artist: "An Artist".to_string(),
            album: "An Album".to_string(),
            album_id: 7.into(),
            number: 3,
            duration: 180.0,
            artwork: Some("cover.jpg".to_string()),
            api_source: ApiSource::library(),
            ..Track::default()
        });

        assert_eq!(
            didl_item(&track, URI),
            DidlItem {
                title: Some("A track".to_string()),
                creator: Some("An Artist".to_string()),
                artist: Some("An Artist".to_string()),
                album: Some("An Album".to_string()),
                original_track_number: Some(3),
                duration: Some(180),
                album_art_uri: Some(
                    "http://192.168.1.2:8001/files/albums/7/600x600?source=Library&moosicboxProfile=master"
                        .to_string()
                ),
            }
        );
        // A track without a cover has no artwork
        let MediaItem::Track(track) = track else {
            unreachable!()
        };
        let bare = MediaItem::Track(Track {
            artwork: None,
            ..track
        });
        assert_eq!(didl_item(&bare, URI).album_art_uri, None);
    }

    #[test]
    fn an_album_cover_from_a_source_names_it() {
        let tidal = ApiSource::register("UpnpTidal", "Upnp Tidal");
        assert_eq!(
            artwork_uri(
                &ArtworkRef::AlbumCover {
                    album_id: "abc".into(),
                    api_source: tidal,
                },
                "http://host/files/media?type=TRACK&id=abc&source=UpnpTidal",
            ),
            Some("http://host/files/albums/abc/600x600?source=UpnpTidal".to_string())
        );
        // Not a server URI: no cover
        assert_eq!(
            artwork_uri(
                &ArtworkRef::AlbumCover {
                    album_id: 1.into(),
                    api_source: ApiSource::library(),
                },
                "http://elsewhere/stream",
            ),
            None
        );
    }
}

#[cfg(test)]
mod tests;
