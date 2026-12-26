//! Device sinks (spec/audio-pipeline Phase 8): the output segment's end of an
//! [`rt_ring`](crate::rt_ring), and a simulated device that plays it on `switchy_time`.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    num::NonZeroU32,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};

use moosicbox_audio_pipeline_models::{MediaPos, NodeDescriptor, PortKind, StreamSpec, TrackTag};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use crate::{
    Data, ErrorKind, FormatConstraint, FormatInfo, Item, Negotiated, PipelineError, Result, Sink,
    StreamEvent,
    node::pcm_spec,
    rt::{Mark, RtConsumer, RtProducer, SinkClock, rt_ring},
    segment::sink_descriptor,
};

/// How long a device may take nothing, not even silence, until it counts as lost.
const LOST_AFTER: Duration = Duration::from_secs(3);

/// The most one wait for the device counts: more is the machine's doing (it was suspended).
const LONGEST_WAIT: Duration = Duration::from_millis(100);

/// Notices a device that stopped asking for audio (unplugged, for example).
///
/// A device plays silence while it is paused or has nothing to play, so one that plays
/// nothing at all is gone, whatever its driver reports.
struct Watch<'a> {
    clock: &'a SinkClock,
    played: u64,
    idle: Duration,
}

impl<'a> Watch<'a> {
    fn new(clock: &'a SinkClock) -> Self {
        Self {
            clock,
            played: Self::played(clock),
            idle: Duration::ZERO,
        }
    }

    /// The frames played, silence included.
    fn played(clock: &SinkClock) -> u64 {
        clock.consumed_frames() + clock.silent_frames()
    }

    /// Waits `poll` for the device; fails once it is closed or lost.
    fn wait(&mut self, poll: Duration) -> Result<()> {
        if self.clock.is_closed() {
            return Err(PipelineError::cancelled());
        }
        let start = switchy_time::instant_now();
        switchy_thread::thread::sleep(poll);
        let played = Self::played(self.clock);
        if played != self.played {
            self.played = played;
            self.idle = Duration::ZERO;
            return Ok(());
        }
        let waited = switchy_time::instant_now().saturating_duration_since(start);
        self.idle += waited.min(LONGEST_WAIT);
        if self.idle >= LOST_AFTER {
            return Err(PipelineError::new(
                ErrorKind::Device,
                "the audio device stopped playing",
            ));
        }
        Ok(())
    }
}

/// Plays decoded audio through an [`rt_ring`].
///
/// It interleaves each block into the ring, waiting while it is full, and marks it with
/// its epoch, track, and source position so the device reports exactly what it plays.
///
/// It takes audio at the device's rate and layout only (the pipeline converts to them),
/// drops audio from before the latest seek, and at the end of the stream waits until the
/// device has played everything, so the pipeline finishes when the last frame is heard.
///
/// A device that stops asking for audio for a few seconds fails the sink with
/// [`ErrorKind::Device`].
pub struct RtRingSink {
    name: &'static str,
    producer: RtProducer,
    clock: SinkClock,
    spec: StreamSpec,
    interleaved: Vec<f32>,
    poll: Duration,
    /// The last track written.
    last_track: TrackTag,
    extra_config: BTreeMap<String, String>,
}

impl RtRingSink {
    /// A sink writing into `producer` for a device playing `spec`.
    #[must_use]
    pub const fn new(producer: RtProducer, clock: SinkClock, spec: StreamSpec) -> Self {
        Self {
            name: "rt_ring_sink",
            producer,
            clock,
            spec,
            interleaved: Vec::new(),
            poll: Duration::from_millis(2),
            last_track: TrackTag(0),
            extra_config: BTreeMap::new(),
        }
    }

    /// Names the sink in descriptions (for example after its device).
    #[must_use]
    pub const fn with_name(mut self, name: &'static str) -> Self {
        self.name = name;
        self
    }

    /// Attaches a human-readable configuration entry to the sink's descriptor
    /// (for example the output device name, audio backend, or hardware sample format).
    #[must_use]
    pub fn with_config(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_config.insert(key.into(), value.into());
        self
    }

    /// How long to wait between checks while the ring is full.
    #[must_use]
    pub const fn with_poll(mut self, poll: Duration) -> Self {
        self.poll = poll;
        self
    }

    /// The device's format.
    #[must_use]
    pub const fn spec(&self) -> StreamSpec {
        self.spec
    }

    fn write_block(&mut self, block: &crate::AudioBlock) -> Result<()> {
        let channels = self.producer.channels();
        let frames = block.frames();
        self.interleaved.resize(frames * channels, 0.0);
        block.write_interleaved(&mut self.interleaved);
        let pts = block.pts();
        let mut offset = 0;
        self.last_track = block.track();
        let mut watch = Watch::new(&self.clock);
        while offset < frames {
            if block.epoch() < self.clock.flush_epoch() || self.clock.is_held(block.track()) {
                // A seek started, or the track was replaced in the queue: this block will
                // never be heard.
                return Ok(());
            }
            let mark = Mark {
                epoch: block.epoch(),
                track: block.track(),
                pts: advance(pts, offset, self.spec.sample_rate),
            };
            let written = self
                .producer
                .push(&self.interleaved[offset * channels..], mark);
            if written == 0 {
                watch.wait(self.poll)?;
            }
            offset += written;
        }
        Ok(())
    }

    /// Waits until the device has played everything written; `false` when the queue was
    /// changed meanwhile, so that this is not the end after all.
    fn drain(&self) -> Result<bool> {
        let mut watch = Watch::new(&self.clock);
        loop {
            if self.clock.is_continued(self.last_track) || self.clock.is_held(self.last_track) {
                return Ok(false);
            }
            if self.producer.buffered_frames() == 0 {
                return Ok(true);
            }
            watch.wait(self.poll)?;
        }
    }
}

/// `pts` advanced by `device_frames` frames played at `device_rate`.
fn advance(pts: MediaPos, device_frames: usize, device_rate: u32) -> MediaPos {
    let source =
        device_frames as u128 * u128::from(pts.rate().get()) / u128::from(device_rate.max(1));
    pts.advance(u64::try_from(source).unwrap_or(u64::MAX))
}

impl Sink for RtRingSink {
    fn descriptor(&self) -> NodeDescriptor {
        let mut desc = sink_descriptor(self.name, PortKind::Pcm)
            .with_config("rate", &self.spec.sample_rate)
            .with_config("channels", &self.spec.channels.count())
            .with_config("ring_frames", &self.producer.capacity_frames());
        for (key, value) in &self.extra_config {
            desc = desc.with_config(key, value);
        }
        desc
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        if spec.sample_rate != self.spec.sample_rate || spec.channels != self.spec.channels {
            return Ok(Negotiated::Requires(FormatConstraint {
                sample_rates: Some(BTreeSet::from([self.spec.sample_rate])),
                channels: Some(BTreeSet::from([self.spec.channels])),
            }));
        }
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        match item {
            Item::Data(Data::Pcm(block)) => {
                self.clock.set_draining(false);
                self.write_block(&block)
            }
            Item::Event(StreamEvent::EndOfStream) => {
                self.clock.set_draining(true);
                if self.drain()? {
                    self.clock.set_ended();
                }
                Ok(())
            }
            Item::Event(StreamEvent::Retract { after, serial }) => {
                self.last_track = self.last_track.min(after);
                self.producer.retract(after, serial);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn clock(&self) -> Option<SinkClock> {
        Some(self.clock.clone())
    }
}

/// What a [`ClockedSink`] played, sample by sample (interleaved).
#[derive(Debug, Clone, Default)]
pub struct DeviceCapture {
    samples: Arc<Mutex<Vec<f32>>>,
}

impl DeviceCapture {
    /// Every sample played so far, silence included.
    #[must_use]
    pub fn samples(&self) -> Vec<f32> {
        self.samples
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// A simulated audio device, playing its ring on `switchy_time` like a device callback.
///
/// A thread wakes every period and plays the frames owed for the time passed.
/// Deterministic under the simulator, so underruns, progress, pause, and seek latency are
/// testable by seed.
pub struct ClockedSink {
    sink: RtRingSink,
    device: Option<switchy_thread::thread::JoinHandle<()>>,
    capture: DeviceCapture,
    /// In frames.
    latency: Arc<AtomicU64>,
    lost: Arc<AtomicBool>,
}

impl ClockedSink {
    /// A device playing `spec` from a ring of `ring` duration, every `period`.
    ///
    /// # Panics
    ///
    /// * If the device thread cannot be spawned
    #[must_use]
    pub fn new(spec: StreamSpec, ring: Duration, period: Duration) -> Self {
        let clock = SinkClock::new();
        let rate = spec.sample_rate;
        let channels = usize::from(spec.channels.count());
        let frames_in = |duration: Duration| {
            usize::try_from(u128::from(rate) * duration.as_micros() / 1_000_000)
                .unwrap_or(usize::MAX)
                .max(1)
        };
        let (producer, consumer) = rt_ring(frames_in(ring), channels, rate, clock.clone());
        let capture = DeviceCapture::default();
        let latency = Arc::new(AtomicU64::new(0));
        let lost = Arc::new(AtomicBool::new(false));
        let device = switchy_thread::thread::Builder::new()
            .name("audio_pipeline: simulated device".to_string())
            .spawn({
                let capture = capture.clone();
                let latency = Arc::clone(&latency);
                let lost = Arc::clone(&lost);
                let period_frames = frames_in(period);
                move || {
                    play(
                        consumer,
                        rate,
                        period_frames,
                        period,
                        &capture,
                        &latency,
                        &lost,
                    );
                }
            })
            .expect("spawn the simulated device thread");
        Self {
            sink: RtRingSink::new(producer, clock, spec)
                .with_name("clocked_sink")
                .with_poll(period / 2),
            device: Some(device),
            capture,
            latency,
            lost,
        }
    }

    /// Set to unplug the device: it takes nothing any more, and tells nobody.
    #[must_use]
    pub fn unplugged(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.lost)
    }

    /// A device that is `latency` behind (a Bluetooth speaker): what it takes is played, and
    /// captured, that much later, or never if it is closed before.
    #[must_use]
    pub fn with_latency(self, latency: Duration) -> Self {
        let rate = NonZeroU32::new(self.sink.spec.sample_rate).unwrap_or(NonZeroU32::MIN);
        self.latency.store(
            MediaPos::from_duration(latency, rate).frames(),
            Ordering::Relaxed,
        );
        self
    }

    /// What the device has played.
    #[must_use]
    pub fn capture(&self) -> DeviceCapture {
        self.capture.clone()
    }

    /// The device's clock.
    #[must_use]
    pub fn sink_clock(&self) -> SinkClock {
        self.sink.clock.clone()
    }
}

/// The device loop: wakes every `period` and plays the frames owed for the time that has
/// passed (like a device callback, whose bursts vary with scheduling), in period-sized
/// fills, so it plays at its true rate whatever the clock's granularity.
fn play(
    mut consumer: RtConsumer,
    rate: u32,
    period_frames: usize,
    period: Duration,
    capture: &DeviceCapture,
    latency: &AtomicU64,
    lost: &AtomicBool,
) {
    // Taken, but not audible yet
    let mut behind = VecDeque::new();
    let mut buffer = vec![0.0; period_frames * consumer.channels()];
    let start = switchy_time::instant_now();
    let mut played: u64 = 0;
    while !consumer.clock().is_closed() {
        switchy_thread::thread::sleep(period);
        if lost.load(Ordering::Relaxed) {
            continue;
        }
        let elapsed = switchy_time::instant_now().saturating_duration_since(start);
        let due =
            u64::try_from(elapsed.as_micros() * u128::from(rate) / 1_000_000).unwrap_or(u64::MAX);
        // Catch up at most one second at a time (a coarse simulated clock can jump far).
        let mut owed = due.saturating_sub(played).min(u64::from(rate));
        while owed > 0 && !consumer.clock().is_closed() {
            let frames = usize::try_from(owed)
                .unwrap_or(usize::MAX)
                .min(period_frames);
            let samples = &mut buffer[..frames * consumer.channels()];
            let latency = latency.load(Ordering::Relaxed);
            consumer.fill_with_latency(samples, latency);
            behind.extend(samples.iter().copied());
            let kept = usize::try_from(latency)
                .unwrap_or(usize::MAX)
                .saturating_mul(consumer.channels());
            let audible = behind.len().saturating_sub(kept);
            capture
                .samples
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(behind.drain(..audible));
            owed -= frames as u64;
            played += frames as u64;
        }
        played = played.max(due.saturating_sub(u64::from(rate)));
    }
}

impl Drop for ClockedSink {
    fn drop(&mut self) {
        self.sink.clock.close();
        if let Some(device) = self.device.take() {
            let _ = device.join();
        }
    }
}

impl Sink for ClockedSink {
    fn descriptor(&self) -> NodeDescriptor {
        self.sink.descriptor()
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        self.sink.negotiate(input)
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        self.sink.consume(item)
    }

    fn clock(&self) -> Option<SinkClock> {
        self.sink.clock()
    }
}
