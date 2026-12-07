//! `UPnP` player implementation for controlling media playback on UPnP/DLNA devices.
//!
//! This module provides a [`Player`] implementation that controls
//! playback on UPnP/DLNA devices. Requires the `player` feature to be enabled.
//!
//! [`Player`]: moosicbox_player::Player

#![allow(clippy::module_name_repetitions)]

use std::{
    collections::BTreeMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicUsize},
    },
    time::Duration,
};

use async_trait::async_trait;
use flume::{Receiver, Sender, unbounded};
use moosicbox_async_service::CancellationToken;
use moosicbox_audio_output::{AudioOutputInfo, ChannelLayout, SampleFormat, StreamSpec};
use moosicbox_media_models::{ArtworkRef, MediaItem, Playable as _};
use moosicbox_music_api::{SourceToMusicApi, models::StreamFormat};
use moosicbox_music_models::{AudioFormat, PlaybackQuality};
use moosicbox_session::models::UpdateSession;
use rupnp::{Device, Service};
use switchy_async::sync::RwLock as AsyncRwLock;

use moosicbox_player::{
    ApiPlaybackStatus, Playback, PlaybackHandler, PlaybackRetryOptions, Player, PlayerError,
    PlayerSource, get_media_url, send_playback_event, trigger_playback_event,
};

use switchy_upnp::{
    DidlItem, get_current_uri, get_transport_info, pause, play, seek as upnp_seek,
    set_av_transport_uri, stop,
};

use crate::listener::Handle;

/// Default retry options for seeking operations on `UPnP` devices.
///
/// These options define how many times to retry seek operations and the delay between attempts
/// when a seek operation fails on a `UPnP` device.
pub const DEFAULT_SEEK_RETRY_OPTIONS: PlaybackRetryOptions = PlaybackRetryOptions {
    max_attempts: 10,
    retry_delay: std::time::Duration::from_millis(100),
};

/// `UPnP` player implementation that controls playback on `UPnP`/DLNA devices.
#[derive(Clone)]
pub struct UpnpPlayer {
    /// Music API provider for retrieving track information and URLs.
    pub source_to_music_api: Arc<Box<dyn SourceToMusicApi + Send + Sync>>,
    /// Unique identifier for this player instance.
    pub id: u64,
    source: PlayerSource,
    transport_uri: Arc<AsyncRwLock<Option<String>>>,
    /// Current playback state and information.
    pub playback: Arc<RwLock<Option<Playback>>>,
    /// Handler for managing playback operations.
    pub playback_handler: Arc<RwLock<Option<PlaybackHandler>>>,
    /// Receiver for playback completion notifications.
    pub receiver: Arc<AsyncRwLock<Option<Receiver<()>>>>,
    handle: Handle,
    /// The `UPnP` device being controlled.
    pub device: Device,
    service: Service,
    instance_id: u32,
    position_info_subscription_id: Arc<AsyncRwLock<usize>>,
    expected_state: Arc<RwLock<Option<String>>>,
}

impl std::fmt::Debug for UpnpPlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpnpPlayer")
            .field("id", &self.id)
            .field("source", &self.source)
            .field("transport_uri", &self.transport_uri)
            .field("playback", &self.playback)
            .field("receiver", &self.receiver)
            .field("device", &self.device)
            .field("service", &self.service)
            .field("instance_id", &self.instance_id)
            .field(
                "position_info_subscription_id",
                &self.position_info_subscription_id,
            )
            .field("expected_state", &self.expected_state)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl Player for UpnpPlayer {
    async fn before_play_playback(&self, seek: Option<f64>) -> Result<(), PlayerError> {
        let playing = {
            self.playback
                .read()
                .unwrap()
                .as_ref()
                .ok_or(PlayerError::NoPlayersPlaying)?
                .playing
        };
        log::trace!("before_play_playback: playing={playing:?} seek={seek:?}");
        if playing {
            log::trace!("before_play_playback: Aborting existing playback");
            let mut binding = self.playback.write().unwrap();
            let playback = binding.as_mut().unwrap();
            playback.abort.cancel();
            playback.abort = CancellationToken::new();
            drop(binding);
        }

        Ok(())
    }

    async fn trigger_play(&self, seek: Option<f64>) -> Result<(), PlayerError> {
        log::debug!("trigger_play: seek={seek:?}");
        let transport_uri = self.update_av_transport().await?;

        let Some(playback) = self.playback.read().unwrap().clone() else {
            return Err(PlayerError::NoPlayersPlaying);
        };

        if let Some(seek) = seek
            && seek > 0.0
        {
            log::debug!("trigger_play: Seeking track to seek={seek}");
            self.trigger_seek(seek).await?;
        }

        play(&self.service, self.device.url(), self.instance_id, 1.0)
            .await
            .map_err(|e| {
                log::error!("play failed: {e:?}");
                PlayerError::NoPlayersPlaying
            })?;

        self.expected_state
            .write()
            .unwrap()
            .replace("PLAYING".to_string());

        let (finished_tx, finished_rx) = unbounded();
        let sent_playback_start_event = Arc::new(AtomicBool::new(false));

        let sub_id = self
            .subscribe(
                finished_tx,
                transport_uri,
                Arc::new(RwLock::new(seek)),
                sent_playback_start_event,
            )
            .await?;

        switchy_async::select! {
            () = playback.abort.cancelled() => {
                log::debug!("playback cancelled");
                self.unsubscribe(sub_id);
            }
            retry = finished_rx.recv_async() => {
                self.unsubscribe(sub_id);
                match retry {
                    Ok(false) => {
                        log::debug!("Playback finished and retry wasn't requested");
                    }
                    Ok(true) => {
                        log::debug!("Retrying playback");
                        return Err(PlayerError::RetryRequested);
                    }
                    Err(_e) => {
                        log::debug!("Playback end requested");
                    }
                }
            }
        };

        Ok(())
    }

    async fn trigger_stop(&self) -> Result<(), PlayerError> {
        log::info!("Stopping playback");
        let Some(playback) = self.playback.read().unwrap().clone() else {
            return Err(PlayerError::NoPlayersPlaying);
        };

        if let Err(e) = self.wait_for_expected_transport_state().await {
            log::warn!("Playback not in a stoppable state: {e:?}");
        }
        stop(&self.service, self.device.url(), self.instance_id)
            .await
            .map_err(|e| {
                log::error!("stop failed: {e:?}");
                PlayerError::NoPlayersPlaying
            })?;

        self.expected_state
            .write()
            .unwrap()
            .replace("STOPPED".to_string());

        log::debug!("Aborting playback {playback:?} for stop");
        playback.abort.cancel();

        log::trace!("Waiting for playback completion response");
        let receiver = self.receiver.write().await.take();
        if let Some(receiver) = receiver {
            switchy_async::select! {
                resp = receiver.recv_async() => {
                    match resp {
                        Ok(()) => {
                            log::trace!("Playback successfully stopped");
                        }
                        Err(e) => {
                            log::info!("Sender associated with playback disconnected: {e:?}");
                        }
                    }
                }
                () = switchy_async::time::sleep(std::time::Duration::from_secs(5)) => {
                    log::error!("Playback timed out waiting for abort completion");
                }
            }
        } else {
            log::debug!("No receiver to wait for completion response with");
        }

        self.playback.write().unwrap().as_mut().unwrap().abort = CancellationToken::new();

        Ok(())
    }

    async fn trigger_seek(&self, seek: f64) -> Result<(), PlayerError> {
        log::info!("trigger_seek: seek={seek}");

        if self.expected_state.read().unwrap().is_none() {
            log::debug!("trigger_seek: State not set. Initializing AV Transport URI");
            self.update_av_transport().await?;
            self.init_transport_state().await?;
        }
        if self.expected_state.read().unwrap().as_deref() == Some("STOPPED") {
            log::debug!("trigger_seek: In STOPPED state. not seeking");
            return Ok(());
        }

        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        upnp_seek(
            &self.service,
            self.device.url(),
            self.instance_id,
            "ABS_TIME",
            seek as u32,
        )
        .await
        .map_err(|e| PlayerError::Seek(format!("{e:?}")))?;

        Ok(())
    }

    async fn trigger_pause(&self) -> Result<(), PlayerError> {
        log::info!("trigger_pause: pausing playback");
        let Some(playback) = self.playback.read().unwrap().clone() else {
            return Err(PlayerError::NoPlayersPlaying);
        };

        let id = playback.id;
        log::debug!("trigger_pause: playback id={id}");

        if let Err(e) = self.wait_for_transport_state("PLAYING").await {
            log::error!("Playback not in a pauseable state: {e:?}");
            return Ok(());
        }
        pause(&self.service, self.device.url(), self.instance_id)
            .await
            .map_err(|e| {
                log::error!("pause failed: {e:?}");
                PlayerError::NoPlayersPlaying
            })?;

        self.expected_state
            .write()
            .unwrap()
            .replace("PAUSED_PLAYBACK".to_string());

        moosicbox_assert::die_or_propagate!(
            self.wait_for_expected_transport_state().await,
            "Failed to wait_for_transport_state",
        );
        log::debug!("trigger_pause: playback paused id={id}");

        Ok(())
    }

    async fn trigger_resume(&self) -> Result<(), PlayerError> {
        log::info!("Resuming playback id");
        let Some(playback) = self.playback.read().unwrap().clone() else {
            return Err(PlayerError::NoPlayersPlaying);
        };

        let id = playback.id;

        self.wait_for_expected_transport_state().await?;
        play(&self.service, self.device.url(), self.instance_id, 1.0)
            .await
            .map_err(|e| {
                log::error!("resume failed: {e:?}");
                PlayerError::NoPlayersPlaying
            })?;

        self.expected_state
            .write()
            .unwrap()
            .replace("PLAYING".to_string());

        self.wait_for_expected_transport_state().await?;
        log::debug!("trigger_resume: playback resumed id={id}");

        Ok(())
    }

    fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
        Ok(ApiPlaybackStatus {
            active_playbacks: self
                .playback
                .clone()
                .read()
                .unwrap()
                .clone()
                .map(Into::into),
        })
    }

    fn get_source(&self) -> &PlayerSource {
        &self.source
    }
}

impl UpnpPlayer {
    /// Creates a new `UPnP` player instance for controlling a `UPnP` device.
    #[must_use]
    pub fn new(
        source_to_music_api: Arc<Box<dyn SourceToMusicApi + Send + Sync>>,
        device: Device,
        service: Service,
        source: PlayerSource,
        handle: Handle,
    ) -> Self {
        Self {
            id: switchy_random::rng().next_u64(),
            source_to_music_api,
            source,
            transport_uri: Arc::new(AsyncRwLock::new(None)),
            playback: Arc::new(RwLock::new(None)),
            playback_handler: Arc::new(RwLock::new(None)),
            receiver: Arc::new(AsyncRwLock::new(None)),
            handle,
            device,
            service,
            instance_id: 1,
            expected_state: Arc::new(RwLock::new(None)),
            position_info_subscription_id: Arc::new(AsyncRwLock::new(0)),
        }
    }

    /// Whether the renderer is still playing the stream this player last handed it.
    ///
    /// Asks the renderer for the URI it's set to play and compares it to the one this player
    /// gave it. A renderer this player never played on, one that moved on to something else
    /// (another app or another server), or one that can't be reached is not ours.
    pub async fn is_playing_own_stream(&self) -> bool {
        let Some(own_uri) = self.transport_uri.read().await.clone() else {
            log::debug!("is_playing_own_stream: id={} never played here", self.id);
            return false;
        };

        match get_current_uri(&self.service, self.device.url(), self.instance_id).await {
            Ok(Some(current_uri)) => {
                let own = is_same_uri(&own_uri, &current_uri);
                log::debug!(
                    "is_playing_own_stream: id={} own={own} (ours={own_uri} current={current_uri})",
                    self.id,
                );
                own
            }
            Ok(None) => {
                log::debug!("is_playing_own_stream: id={} has nothing loaded", self.id);
                false
            }
            Err(e) => {
                log::warn!(
                    "is_playing_own_stream: id={} could not read the current URI: {e:?}",
                    self.id
                );
                false
            }
        }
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

    async fn update_av_transport(&self) -> Result<String, PlayerError> {
        log::debug!("update_av_transport");
        let Some(playback) = self.playback.read().unwrap().clone() else {
            return Err(PlayerError::NoPlayersPlaying);
        };

        let item = playback
            .current_item()
            .ok_or(PlayerError::PositionOutOfBounds(playback.position))?;
        let media = item.media_ref();
        log::info!(
            "update_av_transport: Updating UPnP AV Transport URI: {media} {:?}",
            playback.abort,
        );
        let source_format = item.stream_format();
        let quality = renderer_quality(item, source_format.as_ref(), playback.quality);

        let (transport_uri, _) = get_media_url(
            &media,
            &self.source,
            Some(&playback.profile),
            quality,
            playback.source_quality(),
            true,
        )
        .await?;

        self.transport_uri
            .write()
            .await
            .replace(transport_uri.clone());

        log::debug!("update_av_transport: Set transport_uri={transport_uri}");
        // Describe the bytes the renderer will actually get (spec/audio-pipeline D15).
        let (mime_type, features) = served_format(source_format.as_ref(), quality);

        let (local_transport_uri, headers) = get_media_url(
            &media,
            &self.source,
            Some(&playback.profile),
            quality,
            playback.source_quality(),
            false,
        )
        .await?;

        // The size, only when the server states it exactly (a passthrough, or a transcode
        // with a fixed byte layout or a completed shared run).
        let size = exact_size(&local_transport_uri, headers).await;
        let didl = didl_item(item, &transport_uri);

        set_av_transport_uri(
            &self.service,
            self.device.url(),
            self.instance_id,
            &transport_uri,
            &mime_type,
            Some(features.as_str()),
            &didl,
            size,
        )
        .await
        .map_err(|e| {
            log::error!("set_av_transport_uri failed: {e:?}");
            PlayerError::InvalidState
        })?;

        Ok(transport_uri)
    }

    async fn init_transport_state(&self) -> Result<(), PlayerError> {
        let transport_info = get_transport_info(&self.service, self.device.url(), self.instance_id)
            .await
            .map_err(|e| {
                log::error!("get_transport_info failed: {e:?}");
                PlayerError::InvalidState
            })?;

        log::trace!("update_av_transport: transport_info={transport_info:?}");

        self.expected_state
            .write()
            .unwrap()
            .replace(transport_info.current_transport_state);

        Ok(())
    }

    async fn wait_for_expected_transport_state(&self) -> Result<(), PlayerError> {
        let expected_state = self.expected_state.read().unwrap().clone().ok_or_else(|| {
            log::error!("State not set");
            PlayerError::InvalidState
        })?;

        self.wait_for_transport_state(&expected_state).await?;

        Ok(())
    }

    async fn wait_for_transport_state(&self, desired_state: &str) -> Result<(), PlayerError> {
        let mut state = String::new();
        let mut attempt = 0;

        while state.as_str() != desired_state {
            let info = get_transport_info(&self.service, self.device.url(), self.instance_id)
                .await
                .expect("failed to get transport info");

            log::debug!("Waiting for state={desired_state} (current info={info:?})");

            info.current_transport_state.clone_into(&mut state);

            if attempt >= 10 {
                log::error!("Failed to wait for transport_state to be {desired_state}");
                return Err(PlayerError::NoPlayersPlaying);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            attempt += 1;
        }
        log::debug!("wait_for_transport_state: state={state}");
        Ok(())
    }

    async fn subscribe(
        &self,
        finished_tx: Sender<bool>,
        _track_url: String,
        current_seek: Arc<RwLock<Option<f64>>>,
        sent_playback_start_event: Arc<AtomicBool>,
    ) -> Result<usize, PlayerError> {
        log::debug!("subscribe: Subscribing events");

        let this_sub = Arc::new(AtomicUsize::new(0));

        let position_sub = self
            .handle
            .subscribe_position_info(
                Duration::from_secs(1),
                self.instance_id,
                self.device.udn().to_owned(),
                self.service.service_id().to_owned(),
                Box::new({
                    let active_playback = self.playback.clone();
                    let transport_uri = self.transport_uri.read().await.clone();
                    let handle = self.handle.clone();
                    let this_sub = this_sub.clone();
                    move |position_info| {
                        let active_playback = active_playback.clone();
                        let current_seek = current_seek.clone();
                        let finished_tx = finished_tx.clone();
                        let sent_playback_start_event = sent_playback_start_event.clone();
                        let transport_uri = transport_uri.clone();
                        let handle = handle.clone();
                        let this_sub = this_sub.clone();

                        Box::pin(async move {
                            moosicbox_logging::debug_or_trace!(
                                ("position_info={position_info:?}"),
                                ("position_info={position_info:?} active_playback={:?}", active_playback.read().unwrap())
                            );
                            if position_info.track == 0
                                || transport_uri.as_ref().map(|x| xml::escape::escape_str_attribute(x).to_string()).is_some_and(|x| x != position_info.track_uri)
                            {
                                let sub_id = this_sub.load(std::sync::atomic::Ordering::SeqCst);
                                log::debug!(
                                    "playback finished. unsubscribing position_sub={sub_id}. track={} track_uri=(expected={:?} actual={:?})",
                                    position_info.track,
                                    transport_uri,
                                    Some(position_info.track_uri),
                                );
                                if let Err(e) = finished_tx.send_async(false).await {
                                    log::trace!("send error: {e:?}");
                                }
                                Self::unsubscribe_events(
                                    &handle,
                                    sub_id
                                );
                                return;
                            }

                            if position_info.track_duration == 0 {
                                log::debug!("Waiting for track duration...");
                                return;
                            }

                            let position = position_info.abs_time;

                            let mut binding = active_playback.write().unwrap();
                            if let Some(playback) = binding.as_mut() {
                                if !sent_playback_start_event
                                    .load(std::sync::atomic::Ordering::SeqCst)
                                    && let Some(playback_target) = playback.playback_target.clone() {
                                        sent_playback_start_event
                                            .store(true, std::sync::atomic::Ordering::SeqCst);

                                        let update = UpdateSession {
                                            session_id: playback.session_id,
                                            profile: playback.profile.clone(),
                                            playback_target,
                                            play: None,
                                            stop: None,
                                            name: None,
                                            active: None,
                                            playing: Some(true),
                                            position: None,
                                            seek: Some(f64::from(position)),
                                            volume: None,
                                            playlist: None,
                                            quality: None,
                                            media_quality: None,
                                            repeat: None,
                                            shuffle: None,
                                            buffering: None,
                                        };
                                        send_playback_event(&update, playback);
                                    }

                                let old = playback.clone();
                                playback.progress = f64::from(position);
                                current_seek.write().unwrap().replace(playback.progress);
                                trigger_playback_event(playback, &old);
                            }
                        })
                    }
                }),
            )
            .await
            .map_err(|e| {
                log::error!("subscribe_position_info failed: {e:?}");
                PlayerError::NoPlayersPlaying
            })?;

        this_sub.store(position_sub, std::sync::atomic::Ordering::SeqCst);
        *self.position_info_subscription_id.write().await = position_sub;

        log::debug!("subscribe: Subscribed position_sub={position_sub}");

        Ok(position_sub)
    }

    fn unsubscribe_events(handle: &Handle, position_info_subscription_id: usize) {
        if let Err(e) = handle.unsubscribe(position_info_subscription_id) {
            log::error!("unsubscribe_position_info error: {e:?}");
        } else {
            log::debug!("unsubscribed position info");
        }

        log::debug!("unsubscribe_events: unsubscribed");
    }

    fn unsubscribe(&self, position_info_subscription_id: usize) {
        Self::unsubscribe_events(&self.handle, position_info_subscription_id);
    }
}

impl From<UpnpPlayer> for AudioOutputInfo {
    // A renderer pulls the track over HTTP: there is no local device to open.
    fn from(player: UpnpPlayer) -> Self {
        Self {
            id: format!("upnp:{}", player.device.udn()),
            name: player.device.friendly_name().to_string(),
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

/// Whether the URI a renderer reports is the one it was handed. Renderers report it either
/// as given or still XML-escaped.
fn is_same_uri(handed: &str, reported: &str) -> bool {
    let reported = reported.trim();
    reported == handed || reported == xml::escape::escape_str_attribute(handed)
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

/// Where a renderer fetches `artwork`: a thumbnail's own URL, or an album's cover from the
/// server serving `transport_uri` (`/files/albums/{id}/{size}`, with the same profile).
fn artwork_uri(artwork: &ArtworkRef, transport_uri: &str) -> Option<String> {
    match artwork {
        ArtworkRef::Image(thumbnail) => Some(thumbnail.url.clone()),
        ArtworkRef::AlbumCover {
            album_id,
            api_source,
        } => {
            let (base, query) = transport_uri.split_once("/files/")?;
            let query = query.split_once('?').map_or("", |(_, query)| query);
            let profile = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("moosicboxProfile="));
            let mut uri = format!("{base}/files/albums/{album_id}/600x600");
            let mut params = vec![];
            if !api_source.is_library() {
                params.push(format!("source={api_source}"));
            }
            if let Some(profile) = profile {
                params.push(format!("moosicboxProfile={profile}"));
            }
            if !params.is_empty() {
                uri.push('?');
                uri.push_str(&params.join("&"));
            }
            Some(uri)
        }
    }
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
            title: "A video".to_string(),
            duration: 61.2,
            channel: Some(ChannelRef {
                id: "chan".into(),
                name: "The Channel".to_string(),
            }),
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
                album_art_uri: Some("https://img.example/a.jpg".to_string()),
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
                    "http://192.168.1.2:8001/files/albums/7/600x600?moosicboxProfile=master"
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
mod ownership_tests {
    use std::sync::Mutex;

    use moosicbox_music_api::MusicApi;
    use moosicbox_music_models::ApiSource;
    use tokio::{
        io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
        net::TcpListener,
    };

    use super::*;

    const SERVICE_TYPE: &str = "urn:schemas-upnp-org:service:AVTransport:1";
    const OUR_URI: &str = "http://192.168.1.2:8001/files/media?type=TRACK&id=1";
    const OTHER_URI: &str = "http://other-server/stream.mp3";

    struct NoMusicApis;

    impl SourceToMusicApi for NoMusicApis {
        fn get(&self, _source: &ApiSource) -> Option<Arc<Box<dyn MusicApi>>> {
            None
        }
    }

    /// The URIs a mock renderer reports: `CurrentURI` from `GetMediaInfo` and `TrackURI` from
    /// `GetPositionInfo`.
    #[derive(Clone, Copy)]
    struct Reported<'a> {
        media: Option<&'a str>,
        track: Option<&'a str>,
    }

    impl<'a> Reported<'a> {
        /// The renderer reports `uri` (or nothing) from both actions.
        const fn both(uri: Option<&'a str>) -> Self {
            Self {
                media: uri,
                track: uri,
            }
        }
    }

    /// A renderer on a local port that reports the given URIs as what it's playing and
    /// records the actions it's sent.
    struct MockRenderer {
        url: rupnp::http::Uri,
        actions: Arc<Mutex<Vec<String>>>,
    }

    impl MockRenderer {
        async fn start(reported: Reported<'_>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let actions = Arc::new(Mutex::new(vec![]));
            let escape = |uri: Option<&str>| {
                uri.map(|uri| xml::escape::escape_str_pcdata(uri).to_string())
                    .unwrap_or_default()
            };
            let uris = Arc::new((escape(reported.media), escape(reported.track)));

            tokio::spawn({
                let actions = actions.clone();
                async move {
                    while let Ok((stream, _)) = listener.accept().await {
                        let actions = actions.clone();
                        let uris = uris.clone();
                        tokio::spawn(async move {
                            respond(stream, &actions, &uris.0, &uris.1).await;
                        });
                    }
                }
            });

            Self {
                url: format!("http://127.0.0.1:{port}/description.xml")
                    .parse()
                    .unwrap(),
                actions,
            }
        }

        fn actions(&self) -> Vec<String> {
            self.actions.lock().unwrap().clone()
        }

        async fn player(&self) -> UpnpPlayer {
            let device = Device::from_url(self.url.clone()).await.unwrap();
            let service = device
                .services_iter()
                .find(|service| service.service_id() == "urn:upnp-org:serviceId:AVTransport")
                .unwrap()
                .clone();
            let handle =
                crate::listener::Service::new(crate::listener::UpnpContext::new()).handle();

            UpnpPlayer::new(
                Arc::new(Box::new(NoMusicApis)),
                device,
                service,
                PlayerSource::Local,
                handle,
            )
        }
    }

    async fn respond(
        stream: tokio::net::TcpStream,
        actions: &Mutex<Vec<String>>,
        media_uri: &str,
        track_uri: &str,
    ) {
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        reader.read_line(&mut request_line).await.unwrap();

        let mut content_length = 0;
        let mut action = None;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            match name.to_ascii_lowercase().as_str() {
                "content-length" => content_length = value.trim().parse().unwrap(),
                "soapaction" => {
                    action = value
                        .trim()
                        .trim_matches('"')
                        .split_once('#')
                        .map(|(_, action)| action.to_string());
                }
                _ => {}
            }
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body).await.unwrap();

        let body = action.map_or_else(description, |action| {
            let response = action_response(&action, media_uri, track_uri);
            actions.lock().unwrap().push(action);
            response
        });

        let response = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/xml; charset=\"utf-8\"\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        reader
            .into_inner()
            .write_all(response.as_bytes())
            .await
            .unwrap();
    }

    fn description() -> String {
        format!(
            r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <device>
    <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
    <friendlyName>Mock Renderer</friendlyName>
    <manufacturer>MoosicBox</manufacturer>
    <modelName>Mock</modelName>
    <UDN>uuid:mock-renderer</UDN>
    <serviceList>
      <service>
        <serviceType>{SERVICE_TYPE}</serviceType>
        <serviceId>urn:upnp-org:serviceId:AVTransport</serviceId>
        <SCPDURL>/AVTransport/scpd.xml</SCPDURL>
        <controlURL>/AVTransport/control</controlURL>
        <eventSubURL>/AVTransport/event</eventSubURL>
      </service>
    </serviceList>
  </device>
</root>"#
        )
    }

    fn action_response(action: &str, media_uri: &str, track_uri: &str) -> String {
        let values = match action {
            "GetMediaInfo" => format!(
                "<NrTracks>1</NrTracks><MediaDuration>00:03:00</MediaDuration>\
                 <CurrentURI>{media_uri}</CurrentURI>\
                 <CurrentURIMetaData>NOT_IMPLEMENTED</CurrentURIMetaData>\
                 <PlayMedium>NETWORK</PlayMedium>"
            ),
            "GetPositionInfo" => format!(
                "<Track>1</Track><TrackDuration>00:03:00</TrackDuration>\
                 <TrackURI>{track_uri}</TrackURI><RelTime>00:00:10</RelTime>\
                 <AbsTime>00:00:10</AbsTime><RelCount>0</RelCount><AbsCount>0</AbsCount>"
            ),
            "GetTransportInfo" => "<CurrentTransportState>PLAYING</CurrentTransportState>\
                 <CurrentTransportStatus>OK</CurrentTransportStatus>\
                 <CurrentSpeed>1</CurrentSpeed>"
                .to_string(),
            _ => String::new(),
        };
        format!(
            r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
  <s:Body><u:{action}Response xmlns:u="{SERVICE_TYPE}">{values}</u:{action}Response></s:Body>
</s:Envelope>"#
        )
    }

    /// A handler for `player` with a playback session, as after playing through it.
    async fn handler_with_playback(player: &UpnpPlayer) -> PlaybackHandler {
        let mut handler =
            PlaybackHandler::new(player.clone()).with_playback(player.playback.clone());
        handler
            .update_playback(
                false,
                None,
                None,
                Some(true),
                None,
                None,
                None,
                Some(vec![]),
                None,
                None,
                Some(1),
                Some("test".to_string()),
                None,
                false,
                None,
            )
            .await
            .unwrap();
        handler
    }

    /// A player on `renderer` that last handed it `handed` (if anything).
    async fn player_that_handed(
        renderer: &MockRenderer,
        handed: Option<&str>,
    ) -> (UpnpPlayer, PlaybackHandler) {
        let player = renderer.player().await;
        *player.transport_uri.write().await = handed.map(ToOwned::to_owned);
        let handler = handler_with_playback(&player).await;
        (player, handler)
    }

    #[test]
    fn is_same_uri_accepts_the_uri_as_given_or_escaped() {
        let escaped = xml::escape::escape_str_attribute(OUR_URI).to_string();
        assert_ne!(escaped, OUR_URI);
        assert!(is_same_uri(OUR_URI, OUR_URI));
        assert!(is_same_uri(OUR_URI, &escaped));
        assert!(is_same_uri(OUR_URI, &format!(" {OUR_URI}\n")));
        assert!(!is_same_uri(OUR_URI, OTHER_URI));
    }

    #[tokio::test]
    async fn stops_a_renderer_still_playing_our_stream() {
        let renderer = MockRenderer::start(Reported::both(Some(OUR_URI))).await;
        let (player, mut handler) = player_that_handed(&renderer, Some(OUR_URI)).await;

        assert!(player.stop_if_own_stream(&mut handler).await.unwrap());
        let actions = renderer.actions();
        assert_eq!(actions.first().map(String::as_str), Some("GetMediaInfo"));
        assert!(actions.iter().any(|action| action == "Stop"), "{actions:?}");
    }

    #[tokio::test]
    async fn leaves_a_renderer_that_moved_on_alone() {
        let renderer = MockRenderer::start(Reported::both(Some(OTHER_URI))).await;
        let (player, mut handler) = player_that_handed(&renderer, Some(OUR_URI)).await;

        assert!(!player.stop_if_own_stream(&mut handler).await.unwrap());
        assert_eq!(renderer.actions(), ["GetMediaInfo"]);
    }

    #[tokio::test]
    async fn leaves_a_renderer_with_nothing_loaded_alone() {
        let renderer = MockRenderer::start(Reported::both(None)).await;
        let (player, mut handler) = player_that_handed(&renderer, Some(OUR_URI)).await;

        assert!(!player.stop_if_own_stream(&mut handler).await.unwrap());
        assert_eq!(renderer.actions(), ["GetMediaInfo", "GetPositionInfo"]);
    }

    #[tokio::test]
    async fn leaves_a_renderer_it_never_played_on_alone() {
        let renderer = MockRenderer::start(Reported::both(Some(OTHER_URI))).await;
        let (player, mut handler) = player_that_handed(&renderer, None).await;

        assert!(!player.stop_if_own_stream(&mut handler).await.unwrap());
        assert!(renderer.actions().is_empty(), "{:?}", renderer.actions());
    }

    #[tokio::test]
    async fn falls_back_to_the_track_uri_when_the_media_uri_is_empty() {
        let renderer = MockRenderer::start(Reported {
            media: None,
            track: Some(OUR_URI),
        })
        .await;
        let (player, mut handler) = player_that_handed(&renderer, Some(OUR_URI)).await;

        assert!(player.stop_if_own_stream(&mut handler).await.unwrap());
        let actions = renderer.actions();
        assert_eq!(
            actions.get(..2),
            Some(["GetMediaInfo".to_string(), "GetPositionInfo".to_string()].as_slice())
        );
        assert!(actions.iter().any(|action| action == "Stop"), "{actions:?}");
    }
}
