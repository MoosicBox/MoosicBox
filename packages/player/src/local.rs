//! Local audio player on a playback session (spec/audio-pipeline Phase 9).
//!
//! [`LocalPlayer`] implements [`Player`] as a thin adapter over one [`PlaybackSession`]:
//! play, seek, pause, resume, stop, and volume are session calls, heard at once and
//! without tearing anything down (K16). The playlist is queued in the session from the
//! current track on, so the next track starts gaplessly the moment the current one ends
//! (K17): when the [`PlaybackHandler`] moves to the next position, that track is already
//! playing and `trigger_play` only waits for it to end. Progress comes from the device's
//! clock, in the source's time (K14).

#![allow(clippy::module_name_repetitions)]

use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use moosicbox_audio_output::AudioOutputInfo;
use moosicbox_audio_pipeline::models::{PipelineEvent, TrackTag};
use moosicbox_media_models::{MediaItem, Playable as _};
use moosicbox_music_api::models::{MediaQualityRequest, MediaRef};
use moosicbox_music_models::PlaybackQuality;
use moosicbox_session::models::UpdateSession;
use switchy_async::{sync::watch, util::CancellationToken};

use crate::{
    ApiPlaybackStatus, Playback, PlaybackHandler, PlaybackType, Player, PlayerError, PlayerSource,
    send_playback_event,
    session::{PlaybackSession, SinkFactory, TrackContext, playback_rate, sequenced},
};

/// The tag of playlist position `position` in queue `generation`.
const fn tag(generation: u64, position: u16) -> TrackTag {
    TrackTag((generation << 16) | position as u64)
}

const fn position_of(tag: TrackTag) -> u16 {
    (tag.0 & 0xFFFF) as u16
}

/// What the session is playing, as the event listener last saw it.
#[derive(Debug, Clone, Default)]
struct Status {
    current: Option<TrackTag>,
    ended: BTreeSet<u64>,
    failed: Option<String>,
}

/// The playlist the session's queue was built from.
#[derive(Debug, Clone)]
struct Queued {
    generation: u64,
    playback_id: u64,
    first: u16,
    items: Vec<MediaRef>,
    quality: PlaybackQuality,
    media_quality: MediaQualityRequest,
}

struct Shared {
    session: Mutex<Option<Arc<PlaybackSession>>>,
    crossfade: Mutex<Duration>,
    generation: AtomicU64,
    queued: Mutex<Option<Queued>>,
    status: watch::Sender<Status>,
    /// Whether the player last reported waiting for audio.
    buffering: AtomicBool,
    http_telemetry: Arc<Mutex<moosicbox_stream_utils::http_range_source::HttpSourceTelemetry>>,
}

/// Local audio player implementation on a [`PlaybackSession`].
#[derive(Clone)]
pub struct LocalPlayer {
    /// Unique identifier for this player instance
    pub id: u64,
    playback_type: PlaybackType,
    decode_options: crate::DecodeOptions,
    source: PlayerSource,
    /// The audio output this player plays to (the primary, with several)
    pub output: Option<Arc<Mutex<AudioOutputInfo>>>,
    /// Every audio output of the zone, the primary first
    outputs: Vec<AudioOutputInfo>,
    sinks: Vec<SinkFactory>,
    /// Current playback session state
    pub playback: Arc<RwLock<Option<Playback>>>,
    /// Playback handler for this player
    pub playback_handler: Arc<RwLock<Option<PlaybackHandler>>>,
    /// What this player's pipelines are listed as among the live pipelines
    pipeline_label: Option<String>,
    shared: Arc<Shared>,
}

/// What a player playing session `session_id` lists its pipelines as among
/// the live pipelines (see [`LocalPlayer::with_pipeline_label`]), so a client
/// can find the pipeline playing a session to monitor it.
#[must_use]
pub fn session_pipeline_label(session_id: u64) -> String {
    format!("playback: session {session_id}")
}

impl std::fmt::Debug for LocalPlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPlayer")
            .field("id", &self.id)
            .field("playback_type", &self.playback_type)
            .field("source", &self.source)
            .field("output", &self.output)
            .field("playback", &self.playback)
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn playback_error(error: impl std::fmt::Display) -> PlayerError {
    PlayerError::Playback(error.to_string())
}

#[async_trait]
impl Player for LocalPlayer {
    async fn after_update_playback(&self) -> Result<(), PlayerError> {
        if let Some(session) = self.current_session() {
            session.set_volume(self.volume());
        }
        Ok(())
    }

    async fn before_play_playback(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
        // End the handler's previous wait (the audio is replaced by the next play, not
        // stopped first).
        self.renew_abort();
        Ok(())
    }

    async fn trigger_play(&self, seek: Option<f64>) -> Result<(), PlayerError> {
        let playback = self
            .playback
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or(PlayerError::NoPlayersPlaying)?;
        let position = playback.position;
        let session = self
            .current_session()
            .filter(|session| !session.is_failed());
        let seek = seek.and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());

        let queued = lock(&self.shared.queued).clone();
        // Queued at another quality, the items are streamed again at the new one
        let in_queue = queued.as_ref().is_some_and(|queued| {
            (queued.playback_id, queued.quality, queued.media_quality)
                == (playback.id, playback.quality, playback.source_quality())
                && position >= queued.first
                && playback.items[usize::from(position)..]
                    .iter()
                    .map(MediaItem::media_ref)
                    .eq(queued.items[usize::from(position - queued.first)..]
                        .iter()
                        .cloned())
        });
        let generation = queued.as_ref().map_or(0, |queued| queued.generation);
        let wanted = tag(generation, position);
        let status = self.shared.status.borrow().clone();
        // The session playing the wanted track, if one is
        let playing = session.filter(|_| in_queue && !status.ended.contains(&wanted.0));
        let current = status.current == Some(wanted);

        match (playing, seek) {
            (Some(session), seek) if session.is_paused() && current => {
                // Resume in place when asked to continue from where it paused.
                let here = playback.progress;
                match seek {
                    Some(seek) if (seek.as_secs_f64() - here).abs() > 0.5 => {
                        session.seek(seek).await.map_err(playback_error)?;
                    }
                    _ => {}
                }
                session.set_volume(self.volume());
                session.resume();
            }
            // Already playing it.
            (Some(_), None) => {}
            (Some(session), Some(seek)) if current => {
                session.seek(seek).await.map_err(playback_error)?;
                session.resume();
            }
            (_, seek) => {
                // Its outputs opened at the first item's rate, to play it unresampled
                let rate = playback
                    .current_item()
                    .and_then(|item| playback_rate(item, playback.quality));
                let session = self.session_at(rate).await?;
                self.queue(&session, &playback, seek.unwrap_or_default())
                    .await?;
                session.resume();
            }
        }

        let wanted = tag(
            lock(&self.shared.queued)
                .as_ref()
                .map_or(0, |queued| queued.generation),
            position,
        );
        self.wait_for_end(wanted).await
    }

    async fn trigger_stop(&self) -> Result<(), PlayerError> {
        log::info!("Stopping playback");
        if let Some(session) = self.current_session() {
            session.stop().await.map_err(playback_error)?;
        }
        lock(&self.shared.queued).take();
        self.renew_abort();
        self.set_buffering(false);
        Ok(())
    }

    async fn trigger_pause(&self) -> Result<(), PlayerError> {
        log::info!("Pausing playback");
        if let Some(session) = self.current_session() {
            session.pause();
        }
        // End the handler's wait; the session keeps its place.
        self.renew_abort();
        self.set_buffering(false);
        Ok(())
    }

    async fn trigger_resume(&self) -> Result<(), PlayerError> {
        let progress = self
            .playback
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .ok_or(PlayerError::NoPlayersPlaying)?
            .progress;
        log::info!("Resuming playback from position: {progress:.2}s");
        let handler = self
            .playback_handler
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(mut handler) = handler {
            handler.play_playback(Some(progress), None).await?;
        }
        Ok(())
    }

    async fn trigger_seek(&self, seek: f64) -> Result<(), PlayerError> {
        let to = Duration::try_from_secs_f64(seek).map_err(playback_error)?;
        if let Some(session) = self.current_session() {
            // Heard at once; the handler keeps waiting for the same track to end.
            if let Err(err) = session.seek(to).await {
                if session.is_failed() {
                    self.clear_session_if(&session);
                }
                return Err(playback_error(err));
            }
        }
        if let Some(playback) = self
            .playback
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            playback.progress = seek;
        }
        Ok(())
    }

    fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError> {
        Ok(ApiPlaybackStatus {
            active_playbacks: self
                .playback
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .map(Into::into),
        })
    }

    fn get_source(&self) -> &PlayerSource {
        &self.source
    }

    fn signal_path(&self, playback_target: &str) -> moosicbox_audio_pipeline::models::SignalPath {
        Self::signal_path(self, playback_target)
    }

    fn pipeline(&self) -> Option<moosicbox_audio_pipeline::PipelineHandle> {
        self.current_session()
            .filter(|session| !session.is_failed())
            .map(|session| session.handle().clone())
    }
}

impl LocalPlayer {
    /// Creates a new local player instance.
    ///
    /// # Errors
    ///
    /// * If failed to generate a `LocalPlayer` `id`
    pub async fn new(
        source: PlayerSource,
        playback_type: Option<PlaybackType>,
    ) -> Result<Self, PlayerError> {
        let id = switchy_async::runtime::Handle::current()
            .spawn_blocking_with_name("player: local player rng", || {
                switchy_random::rng().next_u64()
            })
            .await?;

        Ok(Self {
            id,
            playback_type: playback_type.unwrap_or_default(),
            decode_options: crate::DecodeOptions {
                decoder: symphonia::core::codecs::audio::AudioDecoderOptions::default()
                    .verify(true),
            },
            source,
            output: None,
            outputs: vec![],
            sinks: vec![],
            playback: Arc::new(RwLock::new(None)),
            playback_handler: Arc::new(RwLock::new(None)),
            pipeline_label: None,
            shared: Arc::new(Shared {
                session: Mutex::new(None),
                crossfade: Mutex::new(Duration::ZERO),
                generation: AtomicU64::new(0),
                queued: Mutex::new(None),
                status: watch::Sender::new(Status::default()),
                buffering: AtomicBool::new(false),
                http_telemetry: Arc::new(Mutex::new(
                    moosicbox_stream_utils::http_range_source::HttpSourceTelemetry::default(),
                )),
            }),
        })
    }

    /// Select decoding behavior for this player's subsequent playback sessions.
    #[must_use]
    pub const fn with_decode_options(mut self, options: crate::DecodeOptions) -> Self {
        self.decode_options = options;
        self
    }

    /// Lists this player's pipelines as `label` among the live pipelines,
    /// instead of after the player's ID.
    #[must_use]
    pub fn with_pipeline_label(mut self, label: impl Into<String>) -> Self {
        self.pipeline_label = Some(label.into());
        self
    }

    /// Plays to `output` (resolved to its device when playback starts).
    #[must_use]
    pub fn with_output(self, output: AudioOutputInfo) -> Self {
        self.with_outputs(vec![output])
    }

    /// Plays to every output of an audio zone at once; the first is the primary, whose
    /// clock the progress follows.
    #[must_use]
    pub fn with_outputs(mut self, outputs: Vec<AudioOutputInfo>) -> Self {
        self.output = outputs
            .first()
            .cloned()
            .map(|output| Arc::new(Mutex::new(output)));
        self.outputs = outputs;
        self
    }

    /// Plays to sinks from `sinks` (a device, or a simulated one) instead of `output`.
    #[must_use]
    pub fn with_sink_factory(self, sinks: SinkFactory) -> Self {
        self.with_sink_factories(vec![sinks])
    }

    /// Plays to a sink from each of `sinks` at once (a zone); the first is the primary.
    #[must_use]
    pub fn with_sink_factories(mut self, sinks: Vec<SinkFactory>) -> Self {
        self.sinks = sinks;
        self
    }

    /// Overlaps consecutive tracks by `duration` with an equal-power crossfade (zero, the
    /// default, plays them gaplessly). Changeable while playing; consecutive tracks of one
    /// album stay gapless.
    pub fn set_crossfade(&self, duration: Duration) {
        *lock(&self.shared.crossfade) = duration;
        if let Some(session) = self.current_session() {
            session.set_crossfade(duration);
        }
    }

    /// The session, if playback has started.
    #[must_use]
    pub fn current_session(&self) -> Option<Arc<PlaybackSession>> {
        lock(&self.shared.session).clone()
    }

    /// Assembles the live tip-to-tail [`moosicbox_audio_pipeline::models::SignalPath`]
    /// for this player's current playback state and running audio pipeline.
    #[must_use]
    pub fn signal_path(
        &self,
        playback_target: impl Into<String>,
    ) -> moosicbox_audio_pipeline::models::SignalPath {
        let playback = self
            .playback
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let session = self.current_session();
        let telemetry = lock(&self.shared.http_telemetry).clone();
        crate::signal_path::build_signal_path(
            playback.as_ref(),
            session.as_deref(),
            Some(&telemetry),
            playback_target,
        )
    }

    fn volume(&self) -> f64 {
        self.playback
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or(1.0, |playback| playback.volume.load(Ordering::SeqCst))
    }

    fn renew_abort(&self) {
        if let Some(playback) = self
            .playback
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            playback.abort.cancel();
            playback.abort = CancellationToken::new();
        }
    }

    fn sink_factories(&self) -> Result<Vec<SinkFactory>, PlayerError> {
        if !self.sinks.is_empty() {
            return Ok(self.sinks.clone());
        }
        #[cfg(feature = "cpal")]
        {
            let devices = moosicbox_audio_output::device::scan_devices();
            let mut factories: Vec<SinkFactory> = vec![];
            for output in &self.outputs {
                let Some(device) = devices.iter().find(|device| device.info.id == output.id) else {
                    log::warn!(
                        "LocalPlayer {}: no device for output {}",
                        self.id,
                        output.id
                    );
                    continue;
                };
                log::debug!("LocalPlayer {}: playing to {}", self.id, device.info.name);
                let device = device.clone();
                factories.push(Arc::new(move |rate| device.open_at(rate)));
            }
            if factories.is_empty() {
                let device = moosicbox_audio_output::device::default_device()
                    .ok_or(PlayerError::NoAudioOutputs)?;
                factories.push(Arc::new(move |rate| device.open_at(rate)));
            }
            Ok(factories)
        }
        #[cfg(not(feature = "cpal"))]
        Err(PlayerError::NoAudioOutputs)
    }

    /// Evicts `failed` from `self.shared.session` (and clears `queued`) if it
    /// is still the installed session, so the next `play()` starts a fresh
    /// pipeline instead of hitting `ErrorKind::Closed` forever.
    fn clear_session_if(&self, failed: &Arc<PlaybackSession>) {
        let cleared = {
            let mut slot = lock(&self.shared.session);
            if slot
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, failed))
            {
                slot.take();
                true
            } else {
                false
            }
        };
        if cleared {
            lock(&self.shared.queued).take();
        }
    }

    /// The session with its outputs opened for audio at `rate` Hz (see
    /// [`PlaybackSession::start_at_rate`]), started (with its event listener) on first
    /// use, or restarted if the previous session's pipeline failed or was opened for
    /// another rate.
    async fn session_at(&self, rate: Option<u32>) -> Result<Arc<PlaybackSession>, PlayerError> {
        let stale = {
            let mut slot = lock(&self.shared.session);
            match slot.take() {
                Some(session) if !session.is_failed() && session.rate() == rate => {
                    slot.replace(Arc::clone(&session));
                    drop(slot);
                    return Ok(session);
                }
                stale => stale,
            }
        };
        if let Some(stale) = stale {
            lock(&self.shared.queued).take();
            // The devices are released before they are opened again at the new rate
            if !stale.is_failed() {
                log::debug!(
                    "LocalPlayer {}: reopening the outputs for {rate:?} Hz audio (were {:?} Hz)",
                    self.id,
                    stale.rate()
                );
                stale.close().await;
            }
        }

        let mut slot = lock(&self.shared.session);
        if let Some(session) = slot
            .as_ref()
            .filter(|session| !session.is_failed() && session.rate() == rate)
        {
            // Started meanwhile
            return Ok(Arc::clone(session));
        }
        let session = Arc::new(
            PlaybackSession::start_at_rate(
                &self.sink_factories()?,
                &self
                    .pipeline_label
                    .clone()
                    .unwrap_or_else(|| format!("playback: player {}", self.id)),
                rate,
            )
            .map_err(playback_error)?,
        );
        session.set_volume(self.volume());
        session.set_crossfade(*lock(&self.shared.crossfade));
        self.listen(&session);
        slot.replace(Arc::clone(&session));
        drop(slot);
        Ok(session)
    }

    /// Queues the playlist from its current position, the first track from `start`.
    async fn queue(
        &self,
        session: &PlaybackSession,
        playback: &Playback,
        start: Duration,
    ) -> Result<(), PlayerError> {
        let generation = self.shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let first = playback.position;
        let context = TrackContext {
            playback_type: self.playback_type,
            player_source: self.source.clone(),
            profile: playback.profile.clone(),
            quality: playback.quality,
            media_quality: playback.source_quality(),
            decode: self.decode_options,
            runtime: switchy_async::runtime::Handle::current(),
            telemetry: Some(Arc::clone(&self.shared.http_telemetry)),
        };
        let upcoming = &playback.items[usize::from(first)..];
        let tracks = upcoming
            .iter()
            .enumerate()
            .map(|(offset, item)| {
                let position = first + u16::try_from(offset).unwrap_or(u16::MAX);
                let from = if offset == 0 { start } else { Duration::ZERO };
                let previous = offset.checked_sub(1).map(|offset| &upcoming[offset]);
                sequenced(item, tag(generation, position), from, previous, &context)
            })
            .collect();
        lock(&self.shared.queued).replace(Queued {
            generation,
            playback_id: playback.id,
            first,
            items: upcoming.iter().map(MediaItem::media_ref).collect(),
            quality: playback.quality,
            media_quality: playback.source_quality(),
        });
        self.shared.status.send_modify(|status| {
            status.ended.clear();
            status.failed = None;
        });
        session.set_volume(self.volume());
        // Waiting for the first track's audio until the device starts playing it
        self.set_buffering(true);
        session
            .play(tracks, start)
            .await
            .inspect_err(|_| self.set_buffering(false))
            .map_err(playback_error)
    }

    /// Waits until `wanted` has been played to its end (or playback failed).
    async fn wait_for_end(&self, wanted: TrackTag) -> Result<(), PlayerError> {
        let mut status = self.shared.status.subscribe();
        let status = status
            .wait_for(|status| status.ended.contains(&wanted.0) || status.failed.is_some())
            .await
            .map_err(playback_error)?
            .clone();
        match status.failed {
            Some(error) if !status.ended.contains(&wanted.0) => Err(PlayerError::Playback(error)),
            _ => Ok(()),
        }
    }

    /// Turns the session's events into progress and track state.
    fn listen(&self, session: &Arc<PlaybackSession>) {
        let mut events = session.events();
        let player = self.clone();
        let watched = Arc::clone(session);
        switchy_async::runtime::Handle::current().spawn_with_name(
            "player: session events",
            async move {
                let mut last_second = None;
                while let Some(record) = events.next().await {
                    match record.event {
                        PipelineEvent::TrackStarted { track } => {
                            player.shared.status.send_modify(|status| {
                                status.current = Some(track);
                            });
                            player.set_buffering(false);
                            player.started(track);
                        }
                        PipelineEvent::Progress { track, position } => {
                            let seconds = position.as_secs_f64();
                            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                            let second = seconds as u64;
                            let report = last_second != Some((track, second));
                            if player.progress(track, seconds, report) {
                                last_second = Some((track, second));
                                // The current track is audible again after an underrun
                                player.set_buffering(false);
                            }
                        }
                        PipelineEvent::Underrun { .. } => {
                            // Only a playing track running dry is waiting for audio,
                            // not a paused or finished session.
                            if player.shared.status.borrow().current.is_some()
                                && !watched.is_paused()
                            {
                                player.set_buffering(true);
                            }
                        }
                        PipelineEvent::TrackEnded { track } => {
                            // The playlist's track played out (the device may have run
                            // dry on the way): nothing is waiting for its audio. A track
                            // left behind for another isn't, so that one's loading stays.
                            // Reported before the end is, which the handler acts on.
                            let current = player
                                .playback
                                .read()
                                .unwrap_or_else(PoisonError::into_inner)
                                .as_ref()
                                .is_some_and(|playback| player.is_current(track, playback));
                            if current {
                                player.set_buffering(false);
                            }
                            player.shared.status.send_modify(|status| {
                                status.ended.insert(track.0);
                                if status.current == Some(track) {
                                    status.current = None;
                                }
                            });
                        }
                        PipelineEvent::Failed { message, .. } => {
                            log::error!("LocalPlayer {}: playback failed: {message}", player.id);
                            player.clear_session_if(&watched);
                            player.shared.status.send_modify(|status| {
                                status.current = None;
                                status.failed = Some(message);
                            });
                            player.set_buffering(false);
                        }
                        _ => {}
                    }
                }
                player.clear_session_if(&watched);
            },
        );
    }

    /// Whether `track` is the playlist's current track in the queue being played.
    fn is_current(&self, track: TrackTag, playback: &Playback) -> bool {
        lock(&self.shared.queued).as_ref().is_some_and(|queued| {
            queued.playback_id == playback.id && tag(queued.generation, playback.position) == track
        })
    }

    /// Reports whether the player is waiting for audio, when that changed:
    /// the current track is loading, or the device ran out of audio.
    fn set_buffering(&self, buffering: bool) {
        if self.shared.buffering.swap(buffering, Ordering::AcqRel) == buffering {
            return;
        }
        // A copy: listeners run without the lock held.
        let Some(playback) = self
            .playback
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        let Some(playback_target) = playback.playback_target.clone() else {
            return;
        };
        let update = UpdateSession {
            session_id: playback.session_id,
            profile: playback.profile.clone(),
            playback_target,
            buffering: Some(buffering),
            ..UpdateSession::default()
        };
        send_playback_event(&update, &playback);
    }

    /// Reports that playback of the current track started.
    fn started(&self, track: TrackTag) {
        // A copy: listeners run without the lock held.
        let Some(playback) = self
            .playback
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        let Some(playback_target) = playback.playback_target.clone() else {
            return;
        };
        let rolled_over = position_of(track) != playback.position;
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
            seek: Some(if rolled_over { 0.0 } else { playback.progress }),
            volume: None,
            playlist: None,
            quality: None,
            media_quality: None,
            repeat: None,
            shuffle: None,
            buffering: None,
        };
        send_playback_event(&update, &playback);
    }

    /// Records the current track's position; reports it when `report` (a new second).
    /// Returns whether it was the current track.
    fn progress(&self, track: TrackTag, seconds: f64, report: bool) -> bool {
        let mut binding = self
            .playback
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(playback) = binding.as_mut() else {
            return false;
        };
        if !self.is_current(track, playback) {
            return false;
        }
        let old = playback.clone();
        playback.progress = seconds;
        let target = playback.playback_target.clone();
        drop(binding);
        if report && let Some(playback_target) = target {
            let update = UpdateSession {
                session_id: old.session_id,
                profile: old.profile.clone(),
                playback_target,
                play: None,
                stop: None,
                name: None,
                active: None,
                playing: None,
                position: None,
                seek: Some(seconds),
                volume: None,
                playlist: None,
                quality: None,
                media_quality: None,
                repeat: None,
                shuffle: None,
                buffering: None,
            };
            send_playback_event(&update, &old);
        }
        true
    }
}
