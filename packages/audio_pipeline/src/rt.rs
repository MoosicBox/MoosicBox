//! The realtime device boundary (spec/audio-pipeline §7.3, Phase 8).
//!
//! A device callback runs on a realtime thread that must never block, so it shares no lock
//! with the pipeline. [`rt_ring`] makes a single-producer, single-consumer ring of
//! interleaved samples between the output segment ([`RtProducer`], fed by
//! [`RtRingSink`](crate::nodes::RtRingSink)) and the callback ([`RtConsumer`]). Every
//! shared value is an atomic: samples are stored as `f32` bit patterns in `AtomicU32`s
//! (relaxed loads and stores compile to plain moves), so the ring needs no `unsafe` and
//! no lock (the `rb` crate takes a mutex on every read and write).
//!
//! Each pushed run of samples carries a marker (its epoch, track, and source position),
//! so the callback knows exactly which source frame is audible, even when the device
//! plays at a different rate than the source (K14). [`SinkClock`] joins the two sides to
//! the pipeline: the pipeline sets `paused` and `flush_epoch` the moment it pauses or
//! seeks, and the callback publishes what it played through a seqlock that readers poll
//! without ever making the callback wait.
//!
//! The callback ([`RtConsumer::fill`]) copies samples out, and nothing else: no locks,
//! logging, allocation, or user code (K15). It
//!
//! * discards everything older than a new flush epoch, so a seek cuts over at once;
//! * fades out over a few milliseconds on pause, then plays silence without consuming, and
//!   fades back in on resume, continuing from the exact frame;
//! * plays silence and counts an underrun when the ring runs dry mid-stream;
//! * stops before the next track while the queue behind the current one is being changed,
//!   and skips what was buffered of the tracks that were replaced.

use std::{
    num::NonZeroU32,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence},
    },
    time::Duration,
};

use moosicbox_audio_pipeline_models::{Epoch, MediaPos, SinkClockStats, TrackTag};

/// Stands for no track at all (tags count up from small numbers).
const NO_TRACK: u64 = u64::MAX;

/// The pipeline's view of a device: controls it sets, and what the device reports back.
#[derive(Debug, Clone)]
pub struct SinkClock {
    inner: Arc<ClockInner>,
}

impl Default for SinkClock {
    fn default() -> Self {
        Self {
            inner: Arc::new(ClockInner {
                volume: AtomicU32::new(1.0f32.to_bits()),
                hold_after: AtomicU64::new(NO_TRACK),
                continued: AtomicU64::new(NO_TRACK),
                ..ClockInner::default()
            }),
        }
    }
}

#[derive(Debug, Default)]
struct ClockInner {
    // Set by the pipeline.
    paused: AtomicBool,
    /// The output volume (an `f32`), applied by the device with a short ramp.
    volume: AtomicU32,
    flush_epoch: AtomicU64,
    /// The device plays no track after this one ([`NO_TRACK`]: it plays them all). The
    /// lowest of `holds`, which the callback never locks.
    hold_after: AtomicU64,
    /// The cuts the sink has not carried out yet: their serials and the tracks they keep.
    holds: Mutex<Vec<(u64, u64)>>,
    /// The track that more audio follows though the stream ended with it.
    continued: AtomicU64,
    closed: AtomicBool,
    draining: AtomicBool,
    ended: AtomicBool,
    // Published by the device, behind a seqlock (single writer: the callback).
    seq: AtomicU64,
    epoch: AtomicU64,
    track: AtomicU64,
    /// The source position just played, as frames at `played_rate`; rate 0 = none yet.
    played_frames: AtomicU64,
    played_rate: AtomicU32,
    latency_frames: AtomicU64,
    /// The device's rate, and its own latency when it last played audio (its last sample
    /// is heard that much later).
    device_rate: AtomicU32,
    device_latency_frames: AtomicU64,
    // Plain counters.
    underruns: AtomicU64,
    consumed_frames: AtomicU64,
    silent_frames: AtomicU64,
}

impl SinkClock {
    /// A clock for a new device.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Pauses playback: the device fades out and then plays silence without consuming.
    pub fn pause(&self) {
        self.inner.paused.store(true, Ordering::Release);
    }

    /// Resumes playback from the exact frame it paused at.
    pub fn resume(&self) {
        self.inner.paused.store(false, Ordering::Release);
    }

    /// Whether playback is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.inner.paused.load(Ordering::Acquire)
    }

    /// Sets the output volume (1.0 = unchanged). The device applies it within one
    /// callback, ramping over a few milliseconds so it does not click: volume changes are
    /// heard at once instead of after the buffered audio plays out.
    pub fn set_volume(&self, volume: f32) {
        let volume = if volume.is_finite() {
            volume.max(0.0)
        } else {
            0.0
        };
        self.inner.volume.store(volume.to_bits(), Ordering::Release);
    }

    /// The output volume.
    #[must_use]
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.inner.volume.load(Ordering::Acquire))
    }

    /// Discards every buffered sample older than `epoch` (a seek started).
    pub fn flush(&self, epoch: Epoch) {
        self.inner.flush_epoch.fetch_max(epoch.0, Ordering::AcqRel);
    }

    /// The epoch older samples are discarded before.
    #[must_use]
    pub fn flush_epoch(&self) -> Epoch {
        Epoch(self.inner.flush_epoch.load(Ordering::Acquire))
    }

    /// Plays no track after `after` until the sink carried out cut `serial`: the tracks
    /// that were to follow have been replaced, and what is buffered of them must not be
    /// heard. Silence is played if `after` ends first.
    // Stored under the lock, so concurrent holds and releases apply in order.
    #[allow(clippy::significant_drop_tightening)]
    pub(crate) fn hold_after(&self, after: TrackTag, serial: u64) {
        let mut holds = self
            .inner
            .holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        holds.push((serial, after.0));
        self.apply_holds(&holds);
    }

    /// Ends the holds of every cut up to `serial` (cuts are carried out in order).
    #[allow(clippy::significant_drop_tightening)]
    fn release_hold(&self, serial: u64) {
        let mut holds = self
            .inner
            .holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        holds.retain(|(held, _)| *held > serial);
        self.apply_holds(&holds);
    }

    fn apply_holds(&self, holds: &[(u64, u64)]) {
        let after = holds.iter().map(|(_, after)| *after).min();
        self.inner
            .hold_after
            .store(after.unwrap_or(NO_TRACK), Ordering::Release);
    }

    /// The last track the device may play.
    fn held_after(&self) -> u64 {
        self.inner.hold_after.load(Ordering::Acquire)
    }

    /// Whether a cut not carried out yet drops `track`.
    pub(crate) fn is_held(&self, track: TrackTag) -> bool {
        track.0 > self.held_after()
    }

    /// Says that more follows `track`, though the stream ended with it: a sink playing out
    /// its end need not wait for it.
    pub(crate) fn set_continued(&self, track: Option<TrackTag>) {
        self.inner
            .continued
            .store(track.map_or(NO_TRACK, |track| track.0), Ordering::Release);
    }

    /// Whether more follows `track` though the stream ended with it.
    pub(crate) fn is_continued(&self, track: TrackTag) -> bool {
        self.inner.continued.load(Ordering::Acquire) == track.0
    }

    /// Ends playback: a sink waiting for the device gives up, and the device stops.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
    }

    /// Whether playback was ended.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// The clock to follow of the devices playing a stream: the first that still plays.
    pub(crate) fn followed<'a>(clocks: impl IntoIterator<Item = &'a Self>) -> Option<&'a Self> {
        let mut clocks = clocks.into_iter();
        let first = clocks.next()?;
        if first.is_closed() {
            return clocks.find(|clock| !clock.is_closed()).or(Some(first));
        }
        Some(first)
    }

    /// Marks the end of the stream: running dry is then the end, not an underrun.
    pub fn set_draining(&self, draining: bool) {
        self.inner.draining.store(draining, Ordering::Release);
        if !draining {
            self.inner.ended.store(false, Ordering::Release);
        }
    }

    /// Marks that the device played everything up to the end of the stream.
    pub fn set_ended(&self) {
        self.inner.ended.store(true, Ordering::Release);
    }

    /// Whether the device played everything up to the end of the stream.
    pub(crate) fn is_ended(&self) -> bool {
        self.inner.ended.load(Ordering::Acquire)
    }

    /// How long the device takes to make audible what it took last, as far as it says.
    #[must_use]
    pub fn output_latency(&self) -> Duration {
        let frames = self.inner.device_latency_frames.load(Ordering::Relaxed);
        NonZeroU32::new(self.inner.device_rate.load(Ordering::Relaxed))
            .map_or(Duration::ZERO, |rate| {
                MediaPos::new(frames, rate).as_duration()
            })
    }

    fn is_draining(&self) -> bool {
        self.inner.draining.load(Ordering::Acquire)
    }

    /// What the device has played.
    #[must_use]
    pub fn stats(&self) -> SinkClockStats {
        let inner = &*self.inner;
        loop {
            let before = inner.seq.load(Ordering::Acquire);
            if before % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let epoch = inner.epoch.load(Ordering::Relaxed);
            let track = inner.track.load(Ordering::Relaxed);
            let frames = inner.played_frames.load(Ordering::Relaxed);
            let rate = inner.played_rate.load(Ordering::Relaxed);
            let latency = inner.latency_frames.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if inner.seq.load(Ordering::Relaxed) != before {
                continue;
            }
            let played = NonZeroU32::new(rate).map(|rate| MediaPos::new(frames, rate));
            return SinkClockStats {
                epoch: Epoch(epoch),
                track: played.map(|_| TrackTag(track)),
                played,
                underruns: inner.underruns.load(Ordering::Relaxed),
                latency_frames: latency,
                ended: inner.ended.load(Ordering::Acquire),
            };
        }
    }

    /// Device frames consumed from the ring (excluding silence played while paused or dry).
    #[must_use]
    pub fn consumed_frames(&self) -> u64 {
        self.inner.consumed_frames.load(Ordering::Relaxed)
    }

    /// Device frames of silence played (paused, flushed, or dry).
    #[must_use]
    pub fn silent_frames(&self) -> u64 {
        self.inner.silent_frames.load(Ordering::Relaxed)
    }

    /// Publishes what was just played (the callback is the only writer).
    fn publish(&self, epoch: Epoch, track: TrackTag, played: MediaPos, latency_frames: u64) {
        let inner = &*self.inner;
        inner.seq.fetch_add(1, Ordering::Relaxed);
        fence(Ordering::Release);
        inner.epoch.store(epoch.0, Ordering::Relaxed);
        inner.track.store(track.0, Ordering::Relaxed);
        inner
            .played_frames
            .store(played.frames(), Ordering::Relaxed);
        inner
            .played_rate
            .store(played.rate().get(), Ordering::Relaxed);
        inner
            .latency_frames
            .store(latency_frames, Ordering::Relaxed);
        inner.seq.fetch_add(1, Ordering::Release);
    }
}

/// Where a run of pushed samples comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    /// The epoch the samples belong to.
    pub epoch: Epoch,
    /// The track they belong to.
    pub track: TrackTag,
    /// The source position of their first frame.
    pub pts: MediaPos,
}

#[derive(Debug, Default)]
struct MarkerSlot {
    start: AtomicU64,
    epoch: AtomicU64,
    track: AtomicU64,
    pts_frames: AtomicU64,
    pts_rate: AtomicU32,
    /// The run was cut from the queue: it must not be heard.
    retracted: AtomicBool,
}

#[derive(Debug, Clone, Copy)]
struct Marker {
    index: u64,
    /// The ring frame index of the run's first frame.
    start: u64,
    mark: Mark,
}

struct Ring {
    samples: Box<[AtomicU32]>,
    channels: usize,
    capacity: u64,
    /// Total frames written and read (positions in the stream, not the buffer).
    write: AtomicU64,
    read: AtomicU64,
    markers: Box<[MarkerSlot]>,
    marker_write: AtomicU64,
    marker_read: AtomicU64,
    /// The device's sample rate (to turn device frames into source positions).
    rate: u32,
    clock: SinkClock,
}

impl Ring {
    fn marker(&self, index: u64) -> Marker {
        let slot = &self.markers[slot_index(index, self.markers.len())];
        let rate = slot.pts_rate.load(Ordering::Relaxed);
        Marker {
            index,
            start: slot.start.load(Ordering::Relaxed),
            mark: Mark {
                epoch: Epoch(slot.epoch.load(Ordering::Relaxed)),
                track: TrackTag(slot.track.load(Ordering::Relaxed)),
                pts: MediaPos::new(
                    slot.pts_frames.load(Ordering::Relaxed),
                    NonZeroU32::new(rate).unwrap_or(NonZeroU32::MIN),
                ),
            },
        }
    }

    /// Whether the run was cut from the queue. (Its slot is its own until the run after it
    /// was played: [`RtProducer::push`] leaves the slot of the run being played alone.)
    fn is_retracted(&self, marker: &Marker) -> bool {
        self.markers[slot_index(marker.index, self.markers.len())]
            .retracted
            .load(Ordering::Relaxed)
    }
}

fn slot_index(index: u64, len: usize) -> usize {
    usize::try_from(index % len as u64).unwrap_or(0)
}

/// Makes a ring of `capacity_frames` frames of `channels` interleaved samples for a device
/// playing at `rate`, reporting through `clock`.
#[must_use]
pub fn rt_ring(
    capacity_frames: usize,
    channels: usize,
    rate: u32,
    clock: SinkClock,
) -> (RtProducer, RtConsumer) {
    let channels = channels.max(1);
    let capacity_frames = capacity_frames.max(1);
    clock.inner.device_rate.store(rate, Ordering::Relaxed);
    let ring = Arc::new(Ring {
        samples: (0..capacity_frames * channels)
            .map(|_| AtomicU32::new(0))
            .collect(),
        channels,
        capacity: capacity_frames as u64,
        write: AtomicU64::new(0),
        read: AtomicU64::new(0),
        markers: (0..256).map(|_| MarkerSlot::default()).collect(),
        marker_write: AtomicU64::new(0),
        marker_read: AtomicU64::new(0),
        rate: rate.max(1),
        clock,
    });
    let fade_frames = u16::try_from(rate.max(200) / 200).unwrap_or(u16::MAX);
    (
        RtProducer {
            ring: Arc::clone(&ring),
        },
        RtConsumer {
            ring,
            current: None,
            seen_flush: 0,
            gain: 1.0,
            volume: 1.0,
            fade_step: 1.0 / f32::from(fade_frames),
        },
    )
}

/// The writing side of an [`rt_ring`], used by the output segment.
pub struct RtProducer {
    ring: Arc<Ring>,
}

impl RtProducer {
    /// Frames the ring can take now.
    #[must_use]
    pub fn writable_frames(&self) -> usize {
        let ring = &*self.ring;
        let used = ring.write.load(Ordering::Relaxed) - ring.read.load(Ordering::Acquire);
        usize::try_from(ring.capacity - used.min(ring.capacity)).unwrap_or(0)
    }

    /// Frames written and not yet played.
    #[must_use]
    pub fn buffered_frames(&self) -> usize {
        let ring = &*self.ring;
        usize::try_from(ring.write.load(Ordering::Relaxed) - ring.read.load(Ordering::Acquire))
            .unwrap_or(usize::MAX)
    }

    /// The ring's capacity in frames.
    #[must_use]
    pub fn capacity_frames(&self) -> usize {
        usize::try_from(self.ring.capacity).unwrap_or(usize::MAX)
    }

    /// Interleaved samples per frame.
    #[must_use]
    pub fn channels(&self) -> usize {
        self.ring.channels
    }

    /// Writes as many whole frames of `samples` (interleaved) as fit, all marked with
    /// `mark` (its position is that of `samples[0]`); returns the frames written (0 when
    /// the ring or its marker list is full).
    pub fn push(&mut self, samples: &[f32], mark: Mark) -> usize {
        let ring = &*self.ring;
        let frames = (samples.len() / ring.channels).min(self.writable_frames());
        let marker_write = ring.marker_write.load(Ordering::Relaxed);
        // One slot less than there are: the run being played keeps its own.
        if frames == 0
            || marker_write - ring.marker_read.load(Ordering::Acquire)
                >= ring.markers.len() as u64 - 1
        {
            return 0;
        }
        let write = ring.write.load(Ordering::Relaxed);
        let slot = &ring.markers[slot_index(marker_write, ring.markers.len())];
        slot.start.store(write, Ordering::Relaxed);
        slot.epoch.store(mark.epoch.0, Ordering::Relaxed);
        slot.track.store(mark.track.0, Ordering::Relaxed);
        slot.pts_frames.store(mark.pts.frames(), Ordering::Relaxed);
        slot.pts_rate
            .store(mark.pts.rate().get(), Ordering::Relaxed);
        slot.retracted.store(false, Ordering::Relaxed);
        let len = ring.samples.len();
        let start = slot_index(write, usize::try_from(ring.capacity).unwrap_or(1)) * ring.channels;
        for (offset, sample) in samples[..frames * ring.channels].iter().enumerate() {
            ring.samples[(start + offset) % len].store(sample.to_bits(), Ordering::Relaxed);
        }
        ring.marker_write.store(marker_write + 1, Ordering::Release);
        ring.write.store(write + frames as u64, Ordering::Release);
        frames
    }

    /// Takes back every buffered run of a track after `after`, even the one being played:
    /// the device skips them. What is pushed next follows the end of `after` without a gap
    /// if `after` is still playing. Carries out cut `serial`.
    pub(crate) fn retract(&self, after: TrackTag, serial: u64) {
        let ring = &*self.ring;
        let played = ring.marker_read.load(Ordering::Acquire);
        for index in played.saturating_sub(1)..ring.marker_write.load(Ordering::Relaxed) {
            let slot = &ring.markers[slot_index(index, ring.markers.len())];
            if slot.track.load(Ordering::Relaxed) > after.0 {
                slot.retracted.store(true, Ordering::Relaxed);
            }
        }
        // The device sees the runs retracted once it sees the hold released.
        ring.clock.release_hold(serial);
    }
}

/// The reading side of an [`rt_ring`], owned by the device callback.
pub struct RtConsumer {
    ring: Arc<Ring>,
    /// The marker of the run being played.
    current: Option<Marker>,
    seen_flush: u64,
    /// The pause fade, 0 to 1.
    gain: f32,
    /// The volume being applied, ramping toward the clock's.
    volume: f32,
    fade_step: f32,
}

impl RtConsumer {
    /// Interleaved samples per frame.
    #[must_use]
    pub fn channels(&self) -> usize {
        self.ring.channels
    }

    /// The clock this ring reports through.
    #[must_use]
    pub fn clock(&self) -> &SinkClock {
        &self.ring.clock
    }

    /// Fills `out` (interleaved, a whole number of frames) for the device. Realtime safe:
    /// no locks, allocation, logging, or blocking.
    pub fn fill(&mut self, out: &mut [f32]) {
        self.fill_with_latency(out, 0);
    }

    /// [`RtConsumer::fill`], also reporting the device's own output latency in frames.
    pub fn fill_with_latency(&mut self, out: &mut [f32], device_latency_frames: u64) {
        let channels = self.ring.channels;
        let frames = out.len() / channels;
        self.apply_flush();
        let paused = self.ring.clock.is_paused();
        let target = self.ring.clock.volume();
        let mut done = 0;
        // The run of the last frame played, and the ring position after that frame.
        let mut played = None;
        while done < frames {
            // Paused: fade out what was playing, then hold. Audio that nothing has played
            // from since a flush (or the start) is held at once, so a seek or a new track
            // while paused starts on resume at full level from its first frame.
            if paused && (self.gain <= 0.0 || self.current.is_none()) {
                break;
            }
            if !paused && self.gain <= 0.0 {
                self.gain = self.fade_step;
            }
            let Some(frame) = self.next_frame() else {
                break;
            };
            if self.volume < target {
                self.volume = (self.volume + self.fade_step).min(target);
            } else if self.volume > target {
                self.volume = (self.volume - self.fade_step).max(target);
            }
            let gain = self.gain * self.volume;
            let base =
                slot_index(frame, usize::try_from(self.ring.capacity).unwrap_or(1)) * channels;
            for channel in 0..channels {
                out[done * channels + channel] =
                    f32::from_bits(self.ring.samples[base + channel].load(Ordering::Relaxed))
                        * gain;
            }
            self.ring.read.store(frame + 1, Ordering::Release);
            played = self.current.map(|current| (current, frame + 1));
            done += 1;
            self.gain = if paused {
                (self.gain - self.fade_step).max(0.0)
            } else {
                (self.gain + self.fade_step).min(1.0)
            };
        }
        let silent = frames - done;
        if silent > 0 {
            out[done * channels..frames * channels].fill(0.0);
            let clock = &self.ring.clock;
            clock
                .inner
                .silent_frames
                .fetch_add(silent as u64, Ordering::Relaxed);
            let held = clock.held_after() != NO_TRACK;
            if !paused && !held && !clock.is_draining() && self.current.is_some() {
                clock.inner.underruns.fetch_add(1, Ordering::Relaxed);
            }
        }
        if done > 0 {
            let clock = &self.ring.clock;
            clock
                .inner
                .consumed_frames
                .fetch_add(done as u64, Ordering::Relaxed);
            clock.inner.device_latency_frames.store(
                device_latency_frames.saturating_add(done as u64),
                Ordering::Relaxed,
            );
            if let Some((run, end)) = played {
                let read = self.ring.read.load(Ordering::Relaxed);
                let latency =
                    self.ring.write.load(Ordering::Acquire) - read + device_latency_frames;
                clock.publish(
                    run.mark.epoch,
                    run.mark.track,
                    self.position(run, end),
                    latency,
                );
            }
        }
    }

    /// The source position after the device frame before `read` was played.
    fn position(&self, marker: Marker, read: u64) -> MediaPos {
        let device_frames = read.saturating_sub(marker.start);
        let pts = marker.mark.pts;
        let source_frames =
            u128::from(device_frames) * u128::from(pts.rate().get()) / u128::from(self.ring.rate);
        MediaPos::new(
            pts.frames() + u64::try_from(source_frames).unwrap_or(u64::MAX),
            pts.rate(),
        )
    }

    /// The ring index of the next frame to play, advancing through markers and skipping
    /// runs older than the latest flush or cut from the queue; `None` when the ring is dry
    /// or the next track is held.
    fn next_frame(&mut self) -> Option<u64> {
        let ring = &*self.ring;
        let seen_flush = self.seen_flush;
        let dropped = |run: &Marker| run.mark.epoch.0 < seen_flush || ring.is_retracted(run);
        loop {
            // First: seeing a hold released is seeing the runs it was about retracted.
            let held_after = ring.clock.held_after();
            let read = ring.read.load(Ordering::Relaxed);
            if read >= ring.write.load(Ordering::Acquire) {
                return None;
            }
            let marker_read = ring.marker_read.load(Ordering::Relaxed);
            if marker_read < ring.marker_write.load(Ordering::Acquire) {
                let next = ring.marker(marker_read);
                if next.start <= read {
                    if next.mark.track.0 > held_after && !dropped(&next) {
                        return None;
                    }
                    self.current = Some(next);
                    ring.marker_read.store(marker_read + 1, Ordering::Release);
                    continue;
                }
            }
            match self.current {
                Some(current) if dropped(&current) => {
                    // A stale run that arrived after the flush, or one cut from the queue:
                    // skip to the next run.
                    let (write, marker_write) = self.pushed();
                    let end = if marker_read < marker_write {
                        ring.marker(marker_read).start
                    } else {
                        write
                    };
                    ring.read.store(end, Ordering::Release);
                }
                Some(current) if current.mark.track.0 > held_after => return None,
                _ => return Some(read),
            }
        }
    }

    /// The write position and marker count, read in that order: the producer publishes a
    /// run's marker before moving the write position past the run, so every run up to the
    /// write position read here has its marker counted. (Read the other way round, a run
    /// pushed between the two reads lies before the write position with no marker seen,
    /// and skipping "to the write position" silently drops its first frames.)
    fn pushed(&self) -> (u64, u64) {
        let write = self.ring.write.load(Ordering::Acquire);
        (write, self.ring.marker_write.load(Ordering::Acquire))
    }

    /// Discards everything older than a new flush epoch.
    fn apply_flush(&mut self) {
        let flush = self.ring.clock.inner.flush_epoch.load(Ordering::Acquire);
        if flush <= self.seen_flush {
            return;
        }
        self.seen_flush = flush;
        let ring = &*self.ring;
        let mut marker_read = ring.marker_read.load(Ordering::Relaxed);
        let (write, marker_write) = self.pushed();
        while marker_read < marker_write && ring.marker(marker_read).mark.epoch.0 < flush {
            marker_read += 1;
        }
        let read = if marker_read < marker_write {
            ring.marker(marker_read).start
        } else {
            write
        };
        ring.marker_read.store(marker_read, Ordering::Release);
        ring.read.store(read, Ordering::Release);
        self.current = None;
        // The new audio starts at full level (the old one was cut, not faded).
        self.gain = 1.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate(rate: u32) -> NonZeroU32 {
        NonZeroU32::new(rate).unwrap()
    }

    fn mark(epoch: u64, frames: u64) -> Mark {
        Mark {
            epoch: Epoch(epoch),
            track: TrackTag(1),
            pts: MediaPos::new(frames, rate(44_100)),
        }
    }

    #[test]
    fn samples_come_out_in_order_with_their_source_position() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(100, 2, 44_100, clock.clone());
        let samples: Vec<f32> = (0..60u16).map(f32::from).collect();
        assert_eq!(producer.push(&samples, mark(0, 1_000)), 30);
        let mut out = vec![0.0; 20];
        consumer.fill(&mut out);
        assert_eq!(out, samples[..20]);
        let stats = clock.stats();
        assert_eq!(stats.played, Some(MediaPos::new(1_010, rate(44_100))));
        assert_eq!(stats.track, Some(TrackTag(1)));
        assert_eq!(stats.latency_frames, 20);
    }

    #[test]
    fn positions_are_in_source_time_on_a_device_at_another_rate() {
        // A 44.1 kHz source resampled for a 48 kHz device (K14).
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(48_000, 1, 48_000, clock.clone());
        producer.push(&vec![0.5; 48_000], mark(0, 44_100));
        consumer.fill(&mut vec![0.0; 24_000]);
        assert_eq!(
            clock.stats().played,
            Some(MediaPos::new(66_150, rate(44_100)))
        );
    }

    #[test]
    fn a_flush_discards_older_audio_at_once() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(100, 1, 44_100, clock.clone());
        producer.push(&[1.0; 50], mark(0, 0));
        clock.flush(Epoch(1));
        producer.push(&[2.0; 10], mark(1, 5_000));
        let mut out = vec![9.0; 20];
        consumer.fill(&mut out);
        assert_eq!(out[..10], [2.0; 10]);
        assert_eq!(out[10..], [0.0; 10]);
        assert_eq!(
            clock.stats().played,
            Some(MediaPos::new(5_010, rate(44_100)))
        );
        assert_eq!(clock.stats().epoch, Epoch(1));
    }

    fn track(tag: u64) -> Mark {
        Mark {
            track: TrackTag(tag),
            ..mark(0, 0)
        }
    }

    #[test]
    fn a_held_device_stops_after_the_track_and_skips_what_is_retracted() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(100, 1, 44_100, clock.clone());
        producer.push(&[1.0; 10], track(1));
        producer.push(&[2.0; 10], track(2));
        clock.hold_after(TrackTag(1), 1);
        let mut out = vec![9.0; 15];
        consumer.fill(&mut out);
        assert_eq!(out[..10], [1.0; 10]);
        assert_eq!(out[10..], [0.0; 5], "the replaced track is not heard");
        assert_eq!(clock.stats().underruns, 0);
        assert_eq!(clock.stats().track, Some(TrackTag(1)));
        producer.retract(TrackTag(1), 1);
        producer.push(&[3.0; 10], track(3));
        let mut out = vec![9.0; 10];
        consumer.fill(&mut out);
        assert_eq!(out, [3.0; 10]);
        assert_eq!(clock.stats().track, Some(TrackTag(3)));
    }

    #[test]
    fn a_retraction_in_time_leaves_no_gap() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(100, 1, 44_100, clock.clone());
        producer.push(&[1.0; 10], track(1));
        producer.push(&[2.0; 10], track(2));
        consumer.fill(&mut [0.0; 5]);
        clock.hold_after(TrackTag(1), 1);
        producer.retract(TrackTag(1), 1);
        producer.push(&[3.0; 10], track(3));
        let mut out = vec![9.0; 15];
        consumer.fill(&mut out);
        assert_eq!(out[..5], [1.0; 5]);
        assert_eq!(out[5..], [3.0; 10]);
    }

    #[test]
    fn retracting_the_track_being_played_cuts_it() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(100, 1, 44_100, clock.clone());
        producer.push(&[1.0; 5], track(1));
        producer.push(&[2.0; 50], track(2));
        consumer.fill(&mut [0.0; 10]);
        clock.hold_after(TrackTag(1), 1);
        let mut out = vec![9.0; 5];
        consumer.fill(&mut out);
        assert_eq!(out, [0.0; 5]);
        producer.retract(TrackTag(1), 1);
        producer.push(&[3.0; 5], track(3));
        consumer.fill(&mut out);
        assert_eq!(out, [3.0; 5]);
    }

    #[test]
    fn a_later_hold_outlives_an_earlier_retraction() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(100, 1, 44_100, clock.clone());
        producer.push(&[1.0; 5], track(1));
        producer.push(&[2.0; 5], track(2));
        // The first cut replaces 2 with 3 and 4, the second drops 4.
        clock.hold_after(TrackTag(1), 1);
        clock.hold_after(TrackTag(3), 2);
        assert!(clock.is_held(TrackTag(2)), "the first cut still counts");
        producer.retract(TrackTag(1), 1);
        assert!(!clock.is_held(TrackTag(3)));
        assert!(clock.is_held(TrackTag(4)));
        producer.push(&[3.0; 5], track(3));
        producer.push(&[4.0; 5], track(4));
        let mut out = vec![9.0; 15];
        consumer.fill(&mut out);
        assert_eq!(out[..5], [1.0; 5]);
        assert_eq!(out[5..10], [3.0; 5]);
        assert_eq!(out[10..], [0.0; 5]);
    }

    #[test]
    fn stale_audio_pushed_after_a_flush_is_skipped() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(100, 1, 44_100, clock.clone());
        clock.flush(Epoch(1));
        consumer.fill(&mut [0.0; 1]);
        producer.push(&[1.0; 10], mark(0, 0));
        producer.push(&[2.0; 10], mark(1, 0));
        let mut out = vec![9.0; 10];
        consumer.fill(&mut out);
        assert_eq!(out, [2.0; 10]);
    }

    #[test]
    fn pause_fades_out_then_holds_without_consuming() {
        let clock = SinkClock::new();
        // Fades last 1/200 s: 10 frames at 2 kHz.
        let (mut producer, mut consumer) = rt_ring(1_000, 1, 2_000, clock.clone());
        producer.push(&[1.0; 1_000], mark(0, 0));
        consumer.fill(&mut [0.0; 100]);
        clock.pause();
        let mut out = vec![9.0; 100];
        consumer.fill(&mut out);
        // A 10-frame fade (2000 / 200), then silence.
        assert!(out[0] > out[5] && out[5] > out[9]);
        assert_eq!(out[10..], [0.0; 90]);
        let held = clock.consumed_frames();
        consumer.fill(&mut [0.0; 100]);
        assert_eq!(
            clock.consumed_frames(),
            held,
            "paused playback consumes nothing"
        );
        assert_eq!(clock.stats().underruns, 0, "a pause is not an underrun");
        clock.resume();
        let mut out = vec![0.0; 100];
        consumer.fill(&mut out);
        assert!(out[0] < out[9], "resume fades in");
        assert_eq!(out[20..], [1.0; 80]);
        assert_eq!(clock.consumed_frames(), held + 100);
    }

    /// Issue #40: audio that replaces the ring's while the device is paused (a seek or a
    /// new track while paused) waits for the resume, then starts at full level from its
    /// first frame: none of it is played into the pause fade or lost to the resume fade.
    #[test]
    fn audio_flushed_in_while_paused_starts_at_full_level_on_resume() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(1_000, 1, 2_000, clock.clone());
        producer.push(&[1.0; 500], mark(0, 0));
        consumer.fill(&mut [0.0; 100]);
        clock.pause();
        consumer.fill(&mut [0.0; 100]);
        let held = clock.consumed_frames();

        clock.flush(Epoch(1));
        let fresh: Vec<f32> = (1..=300u16).map(|i| f32::from(i) / 1_000.0).collect();
        producer.push(&fresh, mark(1, 0));
        let mut out = vec![9.0; 100];
        consumer.fill(&mut out);
        assert_eq!(out, [0.0; 100], "a paused device plays nothing");
        assert_eq!(clock.consumed_frames(), held, "and consumes nothing");

        clock.resume();
        let mut out = vec![0.0; 100];
        consumer.fill(&mut out);
        assert_eq!(out, fresh[..100], "the new audio starts at its first frame");
    }

    #[test]
    fn running_dry_mid_stream_is_an_underrun_but_draining_is_not() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(100, 1, 44_100, clock.clone());
        // Dry before anything was played: not an underrun.
        consumer.fill(&mut [0.0; 10]);
        assert_eq!(clock.stats().underruns, 0);
        producer.push(&[1.0; 5], mark(0, 0));
        consumer.fill(&mut [0.0; 10]);
        assert_eq!(clock.stats().underruns, 1);
        clock.set_draining(true);
        consumer.fill(&mut [0.0; 10]);
        assert_eq!(clock.stats().underruns, 1);
    }

    #[test]
    fn a_full_ring_takes_nothing_more_until_played() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(10, 2, 44_100, clock);
        assert_eq!(producer.push(&[0.0; 30], mark(0, 0)), 10);
        assert_eq!(producer.push(&[0.0; 2], mark(0, 10)), 0);
        consumer.fill(&mut [0.0; 8]);
        assert_eq!(producer.writable_frames(), 4);
        // Wraps around the end of the buffer.
        assert_eq!(producer.push(&[3.0; 8], mark(0, 10)), 4);
        let mut out = vec![0.0; 20];
        consumer.fill(&mut out);
        assert_eq!(out[12..], [3.0; 8]);
    }

    #[test]
    fn volume_changes_apply_within_one_callback_without_a_jump() {
        let clock = SinkClock::new();
        let (mut producer, mut consumer) = rt_ring(1_000, 1, 2_000, clock.clone());
        producer.push(&[1.0; 1_000], mark(0, 0));
        consumer.fill(&mut [0.0; 10]);
        clock.set_volume(0.5);
        let mut out = vec![0.0; 50];
        consumer.fill(&mut out);
        // A 10-frame ramp from 1.0 to 0.5, then 0.5.
        assert!(out[0] < 1.0 && out[0] > 0.5);
        assert!(out.windows(2).all(|pair| pair[1] <= pair[0]));
        assert!(out[10..].iter().all(|sample| (*sample - 0.5).abs() < 1e-6));
        clock.set_volume(f32::NAN);
        assert!((clock.volume() - 0.0).abs() < f32::EPSILON);
    }
}
