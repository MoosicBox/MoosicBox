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
    collections::{BTreeSet, VecDeque},
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use moosicbox_audio_output::AudioOutputInfo;
use moosicbox_audio_pipeline::{
    models::{PipelineEvent, TrackTag},
    nodes::SequencedTrack,
};
use moosicbox_media_models::{MediaItem, Playable as _};
use moosicbox_music_api::models::{MediaQualityRequest, MediaRef};
use moosicbox_music_models::PlaybackQuality;
use moosicbox_session::models::{RepeatMode, UpdateSession};
use switchy_async::{sync::watch, util::CancellationToken};

pub use moosicbox_config::AppType;

use crate::{
    ApiPlaybackStatus, Playback, PlaybackHandler, PlaybackType, Player, PlayerError, PlayerSource,
    position_after, send_playback_event,
    session::{PlaybackSession, SinkFactory, TrackContext, playback_rate, sequenced},
};

/// How many entries after the current one the session has queued (repeating a queue, there
/// is always another).
const UPCOMING_ENTRIES: usize = 16;

/// How much longer than their latency the outputs stay open after the end of the queue: a
/// device drops what it has not played when it is closed, and what it says of its latency
/// (above all through a sound server) may be too little.
const END_MARGIN: Duration = Duration::from_millis(500);

/// The most latency waited for, whatever a device says.
const MAX_LATENCY: Duration = Duration::from_secs(5);

/// What the session is playing, as the event listener last saw it.
#[derive(Debug, Clone, Default)]
struct Status {
    current: Option<TrackTag>,
    ended: BTreeSet<u64>,
    failed: Option<String>,
}

/// An entry of the playlist queued in the session.
#[derive(Debug, Clone)]
struct Entry {
    /// What the session calls it: higher than every entry's before.
    tag: TrackTag,
    position: u16,
    media: MediaRef,
}

/// What of the playlist is queued in the session.
struct Queued {
    playback_id: u64,
    quality: PlaybackQuality,
    media_quality: MediaQualityRequest,
    /// The playlist it was made from.
    items: Vec<MediaRef>,
    /// The entry the handler is at, and those that follow it.
    entries: VecDeque<Entry>,
    /// How the session opens the items.
    context: TrackContext,
    /// The first entry was started (not only loaded).
    started: bool,
}

impl Queued {
    /// Whether its items are streamed as `playback` says.
    fn is_of(&self, playback: &Playback) -> bool {
        (self.playback_id, self.quality, self.media_quality)
            == (playback.id, playback.quality, playback.source_quality())
    }

    /// The entry `playback` is at, if it is the first queued.
    ///
    /// An entry is its position while the playlist stays the same (the same item elsewhere
    /// is another entry). When the playlist itself changed, the entry may have moved: it is
    /// the first one still if its item is at the position the playback is now at.
    fn current(&self, playback: &Playback) -> Option<&Entry> {
        let entry = self.entries.front().filter(|_| self.is_of(playback))?;
        let media = playback.current_item()?.media_ref();
        let moved = || {
            !self
                .items
                .iter()
                .cloned()
                .eq(playback.items.iter().map(MediaItem::media_ref))
        };
        (media == entry.media && (entry.position == playback.position || moved())).then_some(entry)
    }
}

struct Shared {
    session: Mutex<Option<Arc<PlaybackSession>>>,
    /// Held while the session is replaced, so a device is released before it is opened
    /// again.
    opening: switchy_async::sync::Mutex<()>,
    /// Set by [`LocalPlayer::set_crossfade`].
    crossfade: Mutex<Option<Duration>>,
    /// The tag the next entry queued gets.
    next_tag: AtomicU64,
    /// Locked after [`LocalPlayer::playback`] if both are.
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
    /// The app whose profile config files the playback preferences are in
    profile_config: Option<AppType>,
    shared: Arc<Shared>,
}

/// The entries of `queued` for the session, the first from `start`.
fn tracks(queued: &Queued, playback: &Playback, start: Duration) -> Vec<SequencedTrack> {
    let mut previous = None;
    let mut tracks = vec![];
    for entry in &queued.entries {
        let Some(item) = playback.items.get(usize::from(entry.position)) else {
            break;
        };
        let from = if tracks.is_empty() {
            start
        } else {
            Duration::ZERO
        };
        tracks.push(sequenced(item, entry.tag, from, previous, &queued.context));
        previous = Some(item);
    }
    tracks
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
        self.sync_queue();
        Ok(())
    }

    fn after_repeat_change(&self) {
        self.sync_queue();
    }

    fn after_advance(&self, playback: &Playback) {
        let mut queued = lock(&self.shared.queued);
        if let Some(queued) = queued.as_mut()
            && queued.is_of(playback)
            && queued
                .entries
                .get(1)
                .is_some_and(|next| next.position == playback.position)
        {
            // The session went on to it by itself
            queued.entries.pop_front();
            self.update_upcoming(queued, playback);
            if let Some(entry) = queued.entries.front() {
                let first = entry.tag.0;
                self.shared.status.send_modify(|status| {
                    status.ended = status.ended.split_off(&first);
                });
            }
        }
    }

    // Decided and done in one step, so nothing starts to play meanwhile
    #[allow(clippy::significant_drop_tightening)]
    async fn after_playback_finished(&self) {
        // The devices took the last audio, but it isn't heard yet
        let Some((last, session)) = self.current_tag().zip(self.current_session()) else {
            return;
        };
        let latency = session.output_latency().min(MAX_LATENCY);
        drop(session);
        switchy_async::time::sleep(latency + END_MARGIN).await;

        let _opening = self.shared.opening.lock().await;
        let session = {
            // Unless something plays again already, or did and ended just now
            let playback = self.playback.read().unwrap_or_else(PoisonError::into_inner);
            let mut queued = lock(&self.shared.queued);
            let finished = !playback.as_ref().is_some_and(|playback| playback.playing)
                && self.has_ended(last)
                && queued
                    .as_ref()
                    .and_then(|queued| queued.entries.front())
                    .is_some_and(|entry| entry.tag == last);
            if !finished {
                return;
            }
            queued.take();
            lock(&self.shared.session).take()
        };
        if let Some(session) = session {
            log::debug!("LocalPlayer {}: releasing the outputs", self.id);
            session.close().await;
        }
    }

    async fn before_play_playback(&self, _seek: Option<f64>) -> Result<(), PlayerError> {
        // End the handler's previous wait (the audio is replaced by the next play, not
        // stopped first).
        self.renew_abort();
        Ok(())
    }

    #[allow(clippy::significant_drop_tightening)]
    async fn trigger_play(&self, seek: Option<f64>) -> Result<(), PlayerError> {
        let seek = seek.and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
        self.sync_queue();
        // The session playing the wanted item, if one is, and what it calls it. (Queued at
        // another quality, the items are streamed again at the new one.)
        let playing = {
            let binding = self.playback.read().unwrap_or_else(PoisonError::into_inner);
            let playback = binding.as_ref().ok_or(PlayerError::NoPlayersPlaying)?;
            lock(&self.shared.queued)
                .as_ref()
                .filter(|queued| queued.started)
                .and_then(|queued| queued.current(playback))
                .map(|entry| entry.tag)
        }
        .filter(|tag| !self.has_ended(*tag))
        .and_then(|tag| Some((self.current_session()?, tag)))
        .filter(|(session, _)| !session.is_failed());

        let wanted = match (playing, seek) {
            // Already playing it.
            (Some((session, tag)), None) => {
                session.resume();
                tag
            }
            (Some((session, tag)), Some(seek)) if session.is_playing(tag) => {
                // Resume in place when asked to continue from where it paused.
                let here = session.is_paused()
                    && session
                        .position()
                        .is_some_and(|here| here.abs_diff(seek) <= Duration::from_millis(500));
                if !here {
                    session.seek(seek).await.map_err(playback_error)?;
                }
                session.set_volume(self.volume());
                session.resume();
                tag
            }
            (_, seek) => self.start(seek.unwrap_or_default()).await?,
        };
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

    fn get_source(&self) -> PlayerSource {
        self.source.clone()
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
            profile_config: None,
            shared: Arc::new(Shared {
                session: Mutex::new(None),
                opening: switchy_async::sync::Mutex::new(()),
                crossfade: Mutex::new(None),
                next_tag: AtomicU64::new(1),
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
    ///
    /// Without a call, it is the `crossfadeDuration` of the profile played in (see
    /// [`Self::with_profile_config`]).
    pub fn set_crossfade(&self, duration: Duration) {
        lock(&self.shared.crossfade).replace(duration);
        if let Some(session) = self.current_session() {
            session.set_crossfade(duration);
        }
    }

    /// Takes the playback preferences from the config file `app` has for the profile
    /// played in, read each time a playback session is made: the crossfade between tracks
    /// (`playback.crossfadeDuration`).
    #[must_use]
    pub const fn with_profile_config(mut self, app: AppType) -> Self {
        self.profile_config = Some(app);
        self
    }

    /// How long consecutive tracks overlap in a new session.
    fn crossfade(&self) -> Duration {
        let set = *lock(&self.shared.crossfade);
        set.or_else(|| {
            let app = self.profile_config?;
            let profile = self
                .playback
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()?
                .profile
                .clone();
            moosicbox_config::file::load_profile_config(app, &profile)
                .inspect_err(|error| {
                    log::error!("Playing without the settings of profile {profile}: {error}");
                })
                .ok()?
                .playback?
                .crossfade()
        })
        .unwrap_or_default()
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
        let _opening = self.shared.opening.lock().await;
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
        session.set_crossfade(self.crossfade());
        self.listen(&session);
        lock(&self.shared.session).replace(Arc::clone(&session));
        Ok(session)
    }

    /// What the session calls the entry the handler is at.
    fn current_tag(&self) -> Option<TrackTag> {
        let queued = lock(&self.shared.queued);
        Some(queued.as_ref()?.entries.front()?.tag)
    }

    /// Whether the session played the entry `tag` to its end.
    fn has_ended(&self, tag: TrackTag) -> bool {
        self.shared.status.borrow().ended.contains(&tag.0)
    }

    fn next_tag(&self) -> TrackTag {
        TrackTag(self.shared.next_tag.fetch_add(1, Ordering::Relaxed))
    }

    /// How playback repeats.
    fn repeat(&self) -> RepeatMode {
        self.playback_handler
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or(RepeatMode::Off, PlaybackHandler::repeat)
    }

    /// Makes the session play what follows the current item in the playlist now, if that
    /// changed, without a break in the item. Does nothing when the current item is another
    /// than the session plays: playing it queues what follows it.
    // The playback stays as it is until the session follows it
    #[allow(clippy::significant_drop_tightening)]
    fn sync_queue(&self) {
        let playback = self.playback.read().unwrap_or_else(PoisonError::into_inner);
        let Some(playback) = playback.as_ref() else {
            return;
        };
        let mut queued = lock(&self.shared.queued);
        let Some(queued) = queued.as_mut() else {
            return;
        };
        // One that ended when playback stopped stays ended
        let follows = queued
            .current(playback)
            .is_some_and(|entry| playback.playing || !self.has_ended(entry.tag));
        if follows {
            self.update_upcoming(queued, playback);
        }
    }

    /// Queues what follows the current entry, the first of `queued`, in `playback`.
    fn update_upcoming(&self, queued: &mut Queued, playback: &Playback) {
        let Some(current) = queued.entries.front_mut() else {
            return;
        };
        current.position = playback.position;
        let current = current.clone();
        let entries = self.entries_from(current.clone(), &queued.entries, playback);
        let changed = !entries
            .iter()
            .map(|entry| entry.tag)
            .eq(queued.entries.iter().map(|entry| entry.tag));
        queued.items = playback.items.iter().map(MediaItem::media_ref).collect();
        queued.entries = entries;
        if changed && let Some(session) = self.current_session() {
            let mut tracks = tracks(queued, playback, Duration::ZERO);
            tracks.remove(0);
            if !session.set_upcoming(current.tag, tracks) {
                log::debug!("LocalPlayer {}: {current:?} isn't playing", self.id);
            }
        }
    }

    /// `current` and the entries that follow it in `playback`. Those that follow it in
    /// `queued` too, in the same places, stay what they are.
    fn entries_from(
        &self,
        current: Entry,
        queued: &VecDeque<Entry>,
        playback: &Playback,
    ) -> VecDeque<Entry> {
        let repeat = self.repeat();
        let mut position = current.position;
        let mut entries = VecDeque::from([current]);
        let mut same = true;
        while entries.len() <= UPCOMING_ENTRIES
            && let Some(next) = position_after(position, playback.items.len(), repeat)
        {
            position = next;
            let media = playback.items[usize::from(position)].media_ref();
            let kept = queued
                .get(entries.len())
                .filter(|entry| same && entry.media == media)
                .map(|entry| entry.tag);
            same = kept.is_some();
            entries.push_back(Entry {
                tag: kept.unwrap_or_else(|| self.next_tag()),
                position,
                media,
            });
        }
        entries
    }

    /// Plays the playlist from its current position, that item from `start`; returns what
    /// the session calls it.
    async fn start(&self, start: Duration) -> Result<TrackTag, PlayerError> {
        // Its outputs opened at the first item's rate, to play it unresampled
        let rate = self
            .playback
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|playback| playback_rate(playback.current_item()?, playback.quality));
        let session = self.session_at(rate).await?;
        let tag = self.load(&session, start)?;
        session.set_volume(self.volume());
        // Waiting for the first track's audio until the device starts playing it
        self.set_buffering(true);
        session
            .start_from(start)
            .await
            .inspect_err(|_| self.set_buffering(false))
            .map_err(playback_error)?;
        if let Some(queued) = lock(&self.shared.queued).as_mut()
            && queued.entries.front().is_some_and(|entry| entry.tag == tag)
        {
            queued.started = true;
        }
        Ok(tag)
    }

    /// Queues the playlist from its current position in `session`, in place of what is.
    // Edits of the playlist wait until it is, so none is lost.
    #[allow(clippy::significant_drop_tightening)]
    fn load(&self, session: &PlaybackSession, start: Duration) -> Result<TrackTag, PlayerError> {
        let binding = self.playback.read().unwrap_or_else(PoisonError::into_inner);
        let playback = binding.as_ref().ok_or(PlayerError::NoPlayersPlaying)?;
        let item = playback
            .current_item()
            .ok_or(PlayerError::PositionOutOfBounds(playback.position))?;
        let tag = self.next_tag();
        let current = Entry {
            tag,
            position: playback.position,
            media: item.media_ref(),
        };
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
        let queued = Queued {
            playback_id: playback.id,
            quality: playback.quality,
            media_quality: playback.source_quality(),
            items: playback.items.iter().map(MediaItem::media_ref).collect(),
            entries: self.entries_from(current, &VecDeque::new(), playback),
            context,
            started: false,
        };
        let mut slot = lock(&self.shared.queued);
        session.load(tracks(&queued, playback, start));
        slot.replace(queued);
        self.shared.status.send_modify(|status| {
            status.ended.clear();
            status.failed = None;
        });
        Ok(tag)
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

    /// Whether `track` is the playlist's current entry.
    fn is_current(&self, track: TrackTag, playback: &Playback) -> bool {
        lock(&self.shared.queued)
            .as_ref()
            .and_then(|queued| queued.current(playback))
            .is_some_and(|entry| entry.tag == track)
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
        let rolled_over = !self.is_current(track, &playback);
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
