#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "simulator")]
//! A playback session's sequencer on a simulated device (spec/audio-pipeline Phase 9.5):
//! gapless boundaries (same rate, and across a rate change), track events, seeking within
//! a track, and replacing the queue, deterministically by seed.
//!
//! Run: `cargo test -p moosicbox_audio_pipeline --features simulator --test sequencer_simulated`

use std::{sync::Arc, time::Duration};

use moosicbox_audio_pipeline::{
    Data, Emitter, ErrorKind, FormatInfo, Negotiated, PipelineBuilder, PipelineError,
    PipelineHandle, PipelineOptions, Processor,
    models::{
        ChannelLayout, NodeDescriptor, PipelineEvent, PortKind, SampleFormat, StreamSpec, TrackTag,
    },
    nodes::{
        ClockedSink, DeviceCapture, MemorySource, SequencedTrack, Sequencer, SequencerHandle,
        StartAt, TrackFeed,
    },
};
use switchy_thread::{simulator, thread};

const DEVICE_RATE: u32 = 48_000;
const SEEDS: u64 = 15;

fn simulate<R>(seed: u64, f: impl FnOnce() -> R) -> R {
    let outcome = simulator::run(seed, || {
        switchy_time::simulator::set_step_multiplier(1);
        f()
    });
    assert!(
        outcome.report.leaked.is_empty(),
        "seed {seed}: {:?}",
        outcome.report
    );
    outcome
        .result
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn stereo(rate: u32) -> StreamSpec {
    StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::F32)
}

/// A track of `frames` frames at `rate` whose samples are `value(i)` on both channels.
fn track(tag: u64, rate: u32, frames: usize, value: fn(usize) -> f32) -> SequencedTrack {
    SequencedTrack {
        tag: TrackTag(tag),
        start: Duration::ZERO,
        open: Arc::new(move |start| {
            let plane: Vec<f32> = (0..frames).map(value).collect();
            let source =
                MemorySource::new(stereo(rate), vec![plane.clone(), plane])?.with_block_frames(480);
            TrackFeed::start(PipelineBuilder::new(StartAt::new(source, start)), 24_000)
        }),
        crossfade_into: true,
    }
}

struct Session {
    handle: PipelineHandle,
    sequencer: SequencerHandle,
    capture: DeviceCapture,
}

fn session(tracks: Vec<SequencedTrack>) -> Session {
    let (sequencer, control) = Sequencer::new(stereo(DEVICE_RATE));
    control.replace(tracks);
    let device = ClockedSink::new(
        stereo(DEVICE_RATE),
        Duration::from_millis(100),
        Duration::from_millis(10),
    );
    let capture = device.capture();
    let handle = PipelineBuilder::new(sequencer)
        .with_options(PipelineOptions {
            linger: true,
            clock_interval: Duration::from_millis(10),
            ..PipelineOptions::default()
        })
        .start(device)
        .unwrap();
    Session {
        handle,
        sequencer: control,
        capture,
    }
}

/// Waits until the device has played everything (the session lingers, so the pipeline
/// does not finish).
fn wait_until_ended(session: &Session) {
    for _ in 0..1_000 {
        if session
            .handle
            .snapshot()
            .clock
            .is_some_and(|clock| clock.ended)
        {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("playback never ended");
}

/// The left channel of what was played, between the first and last non-silent samples.
fn audible(capture: &DeviceCapture) -> Vec<f32> {
    let left: Vec<f32> = capture.samples().into_iter().step_by(2).collect();
    let first = left.iter().position(|s| *s != 0.0).unwrap_or(0);
    let last = left.iter().rposition(|s| *s != 0.0).map_or(0, |i| i + 1);
    left[first..last].to_vec()
}

fn ramp_a(i: usize) -> f32 {
    0.1 + (i % 1_000) as f32 / 10_000.0
}

fn ramp_b(i: usize) -> f32 {
    -0.1 - (i % 1_000) as f32 / 10_000.0
}

#[test]
fn same_rate_tracks_play_as_one_unbroken_stream() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let session = session(vec![
                track(1, DEVICE_RATE, 24_000, ramp_a),
                track(2, DEVICE_RATE, 24_000, ramp_b),
            ]);
            wait_until_ended(&session);
            let expected: Vec<f32> = (0..24_000)
                .map(ramp_a)
                .chain((0..24_000).map(ramp_b))
                .collect();
            let played = audible(&session.capture);
            assert_eq!(played.len(), expected.len(), "seed {seed}");
            assert!(
                played == expected,
                "seed {seed}: the boundary is not seamless"
            );
            session.handle.blocking().stop();
        });
    }
}

#[cfg(feature = "resample")]
#[test]
fn a_rate_change_at_the_boundary_inserts_no_silence() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            // 0.5 s at 44.1 kHz, then 0.5 s at 48 kHz, on a 48 kHz device.
            let session = session(vec![
                track(1, 44_100, 22_050, |_| 0.5),
                track(2, DEVICE_RATE, 24_000, |_| 0.5),
            ]);
            wait_until_ended(&session);
            let played = audible(&session.capture);
            let longest_gap = played
                .split(|sample| sample.abs() > 0.05)
                .map(<[f32]>::len)
                .max()
                .unwrap_or(0);
            assert!(
                longest_gap <= 2,
                "seed {seed}: {longest_gap} silent frames at the boundary"
            );
            // Both tracks played in full (the resampler keeps the length).
            assert!(
                (played.len() as i64 - 48_000).abs() < 64,
                "seed {seed}: {} frames",
                played.len()
            );
            session.handle.blocking().stop();
        });
    }
}

#[test]
fn each_track_starts_and_ends_in_order() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let session = session(vec![
                track(1, DEVICE_RATE, 9_600, ramp_a),
                track(2, DEVICE_RATE, 9_600, ramp_b),
            ]);
            let mut events = session.handle.events_from_start();
            wait_until_ended(&session);
            thread::sleep(Duration::from_millis(50));
            let mut seen = vec![];
            while let Some(record) = events.try_next() {
                match record.event {
                    PipelineEvent::TrackStarted { track } => seen.push(("started", track.0)),
                    PipelineEvent::TrackEnded { track } => seen.push(("ended", track.0)),
                    _ => {}
                }
            }
            assert_eq!(
                seen,
                [("started", 1), ("ended", 1), ("started", 2), ("ended", 2)],
                "seed {seed}"
            );
            session.handle.blocking().stop();
        });
    }
}

#[test]
fn a_seek_reopens_the_track_at_the_target() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            // The value is the frame index / 48000: the seconds into the track.
            let session = session(vec![track(1, DEVICE_RATE, 96_000, |i| {
                0.01 + i as f32 / 96_000.0
            })]);
            thread::sleep(Duration::from_millis(200));
            let at = session.capture.samples().len();
            session
                .handle
                .blocking()
                .seek(Duration::from_millis(1_500))
                .unwrap();
            thread::sleep(Duration::from_millis(100));
            let after: Vec<f32> = session.capture.samples()[at..]
                .iter()
                .step_by(2)
                .copied()
                .filter(|s| *s != 0.0)
                .collect();
            // At most the period in flight is from before; then 1.5 s on (0.01 + 1.5 / 2).
            let new = after
                .iter()
                .position(|s| *s >= 0.759)
                .unwrap_or(after.len());
            assert!(new <= 480, "seed {seed}: {new} frames from before the seek");
            assert!(
                (after[new] - 0.76).abs() < 0.002,
                "seed {seed}: audio after the seek starts at {}",
                after[new]
            );
            session.handle.blocking().stop();
        });
    }
}

#[test]
fn replacing_the_queue_plays_the_new_track_from_the_seek_target() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let session = session(vec![track(1, DEVICE_RATE, 96_000, |_| 0.25)]);
            thread::sleep(Duration::from_millis(200));
            session
                .sequencer
                .replace([track(2, DEVICE_RATE, 96_000, |i| {
                    0.01 + i as f32 / 96_000.0
                })]);
            let at = session.capture.samples().len();
            session
                .handle
                .blocking()
                .seek(Duration::from_millis(500))
                .unwrap();
            thread::sleep(Duration::from_millis(200));
            let after: Vec<f32> = session.capture.samples()[at..]
                .iter()
                .step_by(2)
                .copied()
                .filter(|s| *s != 0.0)
                .collect();
            // At most the period in flight is the old track; then the new one from 0.5 s.
            let new = after
                .iter()
                .position(|s| (*s - 0.25).abs() > 1e-6)
                .unwrap_or(after.len());
            assert!(
                new <= 480,
                "seed {seed}: {new} old frames after the replace"
            );
            assert!(
                (after[new] - 0.26).abs() < 0.01,
                "seed {seed}: the new track starts at {}",
                after[new]
            );
            assert!(session.sequencer.queued().is_empty());
            session.handle.blocking().stop();
        });
    }
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

/// A track whose value encodes its tag and position: tag / 10 + seconds / 100.
fn marked(tag: u64) -> SequencedTrack {
    SequencedTrack {
        tag: TrackTag(tag),
        start: Duration::ZERO,
        open: Arc::new(move |start| {
            let frames = 2 * DEVICE_RATE as usize;
            let plane: Vec<f32> = (0..frames)
                .map(|i| tag as f32 / 10.0 + i as f32 / DEVICE_RATE as f32 / 100.0)
                .collect();
            let source = MemorySource::new(stereo(DEVICE_RATE), vec![plane.clone(), plane])?
                .with_block_frames(480);
            TrackFeed::start(PipelineBuilder::new(StartAt::new(source, start)), 24_000)
        }),
        crossfade_into: true,
    }
}

#[test]
fn rapid_skips_seeks_and_pauses_end_in_the_last_requested_state() {
    // `SEQ_SEED=<n>` replays one seed.
    let seeds: Vec<u64> = std::env::var("SEQ_SEED")
        .map_or_else(|_| (0..500).collect(), |seed| vec![seed.parse().unwrap()]);
    for seed in seeds {
        simulate(seed, || {
            let mut rng = Lcg(seed);
            let session = session(vec![marked(1), marked(2)]);
            let handle = session.handle.blocking();
            let mut last = (1, 0);
            // Simulated time since the last request (an upper bound on what played since).
            let mut since = 0;
            for _ in 0..12 {
                match rng.next(4) {
                    0 => {
                        let tag = 1 + rng.next(5);
                        session.sequencer.replace([marked(tag), marked(tag + 1)]);
                        let at = rng.next(150) * 10;
                        handle.seek(Duration::from_millis(at)).unwrap();
                        last = (tag, at);
                        since = 0;
                    }
                    1 => {
                        let at = rng.next(150) * 10;
                        handle.seek(Duration::from_millis(at)).unwrap();
                        last.1 = at;
                        since = 0;
                    }
                    2 => session.handle.pause(),
                    _ => session.handle.resume(),
                }
                if rng.next(3) == 0 {
                    let pause = rng.next(30);
                    thread::sleep(Duration::from_millis(pause));
                    since += pause;
                }
            }
            session.handle.resume();
            thread::sleep(Duration::from_millis(100));
            since += 100;

            // The device plays the last requested track, from the last requested position.
            let (tag, from) = last;
            let clock = session.handle.snapshot().clock.unwrap();
            assert_eq!(clock.track, Some(TrackTag(tag)), "seed {seed}");
            let played = clock.played.unwrap().as_duration().as_millis() as u64;
            assert!(
                played + 1 >= from && played <= from + since + 20,
                "seed {seed}: at {played} ms after a request for {from} ms ({since} ms since)"
            );
            // And what it played there is that track at that position.
            let last_sample = session
                .capture
                .samples()
                .iter()
                .rev()
                .copied()
                .find(|s| *s != 0.0)
                .unwrap();
            let expected = tag as f32 / 10.0 + played as f32 / 1_000.0 / 100.0;
            assert!(
                (last_sample - expected).abs() < 0.002,
                "seed {seed}: heard {last_sample}, expected {expected}"
            );
            assert_eq!(
                session.handle.snapshot().state,
                moosicbox_audio_pipeline::models::PipelineState::Running,
                "seed {seed}"
            );
            handle.stop();
        });
    }
}

fn constant(tag: u64, frames: usize, value: f32, crossfade_into: bool) -> SequencedTrack {
    SequencedTrack {
        crossfade_into,
        ..track(
            tag,
            DEVICE_RATE,
            frames,
            match value {
                v if (v - 0.4).abs() < 1e-6 => |_| 0.4,
                _ => |_| 0.8,
            },
        )
    }
}

#[test]
fn a_crossfade_mixes_the_overlap_with_equal_power() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let session = session(vec![
                constant(1, 24_000, 0.4, true),
                constant(2, 24_000, 0.8, true),
            ]);
            session.sequencer.set_crossfade(Duration::from_millis(100));
            wait_until_ended(&session);
            let played = audible(&session.capture);
            let overlap = 4_800;
            assert_eq!(
                played.len(),
                48_000 - overlap,
                "seed {seed}: the overlap shortens the pair"
            );
            let start = 24_000 - overlap;
            for (index, sample) in played.iter().enumerate() {
                let expected = if index < start {
                    0.4
                } else if index < 24_000 {
                    let angle = ((index - start) as f32 + 0.5) / overlap as f32
                        * std::f32::consts::FRAC_PI_2;
                    0.4f32.mul_add(angle.cos(), 0.8 * angle.sin())
                } else {
                    0.8
                };
                assert!(
                    (sample - expected).abs() < 1e-5,
                    "seed {seed}: frame {index} is {sample}, expected {expected}"
                );
            }
            session.handle.blocking().stop();
        });
    }
}

#[test]
fn tracks_of_a_continuous_album_stay_gapless_with_crossfade_on() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let session = session(vec![
                constant(1, 24_000, 0.4, true),
                constant(2, 24_000, 0.8, false),
            ]);
            session.sequencer.set_crossfade(Duration::from_millis(100));
            wait_until_ended(&session);
            let played = audible(&session.capture);
            assert_eq!(played.len(), 48_000, "seed {seed}");
            assert!(played[..24_000].iter().all(|s| (*s - 0.4).abs() < 1e-6));
            assert!(played[24_000..].iter().all(|s| (*s - 0.8).abs() < 1e-6));
            session.handle.blocking().stop();
        });
    }
}

#[test]
fn a_seek_during_a_crossfade_cancels_it_cleanly() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let session = session(vec![
                constant(1, 48_000, 0.4, true),
                constant(2, 48_000, 0.8, true),
            ]);
            session.sequencer.set_crossfade(Duration::from_millis(300));
            // The overlap runs from 0.7 s to 1.0 s of playback.
            thread::sleep(Duration::from_millis(820));
            let at = session.capture.samples().len();
            session
                .handle
                .blocking()
                .seek(Duration::from_millis(100))
                .unwrap();
            thread::sleep(Duration::from_millis(100));
            let after: Vec<f32> = session.capture.samples()[at..]
                .iter()
                .step_by(2)
                .copied()
                .filter(|s| *s != 0.0)
                .collect();
            // After the period in flight, only the new track: no mix left over.
            let clean = &after[after.len().min(2 * 480)..];
            assert!(!clean.is_empty(), "seed {seed}");
            assert!(
                clean.iter().all(|s| (*s - 0.8).abs() < 1e-6),
                "seed {seed}: mixed audio after the seek"
            );
            session.handle.blocking().stop();
        });
    }
}

/// Fails on the block after `blocks` blocks, as a decoder hitting a corrupt file would.
struct BreaksAfter {
    blocks: usize,
}

impl Processor for BreaksAfter {
    fn descriptor(&self) -> NodeDescriptor {
        moosicbox_audio_pipeline::segment::processor_descriptor(
            "breaks_after",
            PortKind::Pcm,
            PortKind::Pcm,
        )
    }

    fn negotiate(&mut self, input: &FormatInfo) -> moosicbox_audio_pipeline::Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(
        &mut self,
        data: Data,
        out: &mut Emitter<'_>,
    ) -> moosicbox_audio_pipeline::Result<()> {
        if self.blocks == 0 {
            return Err(PipelineError::new(
                ErrorKind::Decode,
                "the track's file is corrupt",
            ));
        }
        self.blocks -= 1;
        out.emit(data)
    }
}

/// A track whose decode fails fails playback with that error, not a generic cancellation.
#[test]
fn a_failing_track_reports_why_it_failed() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let track = SequencedTrack {
                tag: TrackTag(1),
                start: Duration::ZERO,
                open: Arc::new(|start| {
                    let plane = vec![0.25_f32; 48_000];
                    let source = MemorySource::new(stereo(48_000), vec![plane.clone(), plane])?
                        .with_block_frames(480);
                    let mut builder = PipelineBuilder::new(StartAt::new(source, start));
                    builder.push(BreaksAfter { blocks: 10 });
                    TrackFeed::start(builder, 24_000)
                }),
                crossfade_into: true,
            };
            let session = session(vec![track]);
            let error = session
                .handle
                .blocking()
                .finished()
                .expect_err("playback of a failing track must fail");
            assert_eq!(error.kind, ErrorKind::Decode, "seed {seed}: {error}");
            assert!(
                error.to_string().contains("the track's file is corrupt"),
                "seed {seed}: {error}"
            );
            session.handle.blocking().stop();
        });
    }
}

#[test]
fn seeking_a_seekable_track_reuses_feed_in_place() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    for seed in 0..SEEDS {
        simulate(seed, || {
            let opens = Arc::new(AtomicUsize::new(0));
            let opens_clone = Arc::clone(&opens);
            let track = SequencedTrack {
                tag: TrackTag(1),
                start: Duration::ZERO,
                open: Arc::new(move |start| {
                    opens_clone.fetch_add(1, Ordering::SeqCst);
                    let frames = 10 * DEVICE_RATE as usize;
                    let plane: Vec<f32> = (0..frames)
                        .map(|i| 0.01 + i as f32 / (10 * DEVICE_RATE) as f32)
                        .collect();
                    let source =
                        MemorySource::new(stereo(DEVICE_RATE), vec![plane.clone(), plane])?
                            .with_block_frames(480);
                    TrackFeed::start(PipelineBuilder::new(StartAt::new(source, start)), 24_000)
                }),
                crossfade_into: true,
            };
            let session = session(vec![track]);
            thread::sleep(Duration::from_millis(100));
            assert_eq!(opens.load(Ordering::SeqCst), 1, "seed {seed}: initial open");

            session
                .handle
                .blocking()
                .seek(Duration::from_millis(1_500))
                .unwrap();
            thread::sleep(Duration::from_millis(100));
            session
                .handle
                .blocking()
                .seek(Duration::from_millis(500))
                .unwrap();
            thread::sleep(Duration::from_millis(100));

            assert_eq!(
                opens.load(Ordering::SeqCst),
                1,
                "seed {seed}: in-place seeks must not reopen a seekable track feed"
            );
            session.handle.blocking().stop();
        });
    }
}

/// Takes 5 ms per block, as a slow link would.
struct Slow;

impl Processor for Slow {
    fn descriptor(&self) -> NodeDescriptor {
        moosicbox_audio_pipeline::segment::processor_descriptor(
            "slow",
            PortKind::Pcm,
            PortKind::Pcm,
        )
    }

    fn negotiate(&mut self, input: &FormatInfo) -> moosicbox_audio_pipeline::Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(
        &mut self,
        data: Data,
        out: &mut Emitter<'_>,
    ) -> moosicbox_audio_pipeline::Result<()> {
        thread::sleep(Duration::from_millis(5));
        out.emit(data)
    }
}

/// Three seconds of `value` that arrive at twice the speed they play at.
fn slow(tag: u64, value: f32) -> SequencedTrack {
    SequencedTrack {
        tag: TrackTag(tag),
        start: Duration::ZERO,
        open: Arc::new(move |start| {
            let plane = vec![value; 144_000];
            let source = MemorySource::new(stereo(DEVICE_RATE), vec![plane.clone(), plane])?
                .with_block_frames(480);
            let mut builder = PipelineBuilder::new(StartAt::new(source, start));
            builder.push(Slow);
            // Much less than the crossfade
            TrackFeed::start(builder, 9_600)
        }),
        crossfade_into: true,
    }
}

/// A crossfade longer than what is usually buffered, of tracks that arrive slowly: the
/// start and a seek are heard at once, and the overlap is whole.
#[test]
fn a_long_crossfade_delays_nothing() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let session = session(vec![]);
            session.sequencer.set_crossfade(Duration::from_secs(1));
            session.sequencer.replace([slow(1, 0.4), slow(2, 0.8)]);
            let mut at = 0;
            for _ in 0..2 {
                at = session.capture.samples().len();
                session.handle.blocking().seek(Duration::ZERO).unwrap();
                thread::sleep(Duration::from_millis(100));
                let heard = session.capture.samples()[at..].to_vec();
                assert!(
                    heard.iter().any(|sample| *sample != 0.0),
                    "seed {seed}: silent for 0.1 s"
                );
            }
            wait_until_ended(&session);
            // Since the second seek
            let left: Vec<f32> = session.capture.samples()[at..]
                .iter()
                .step_by(2)
                .copied()
                .collect();
            let mixed = left.iter().position(|s| *s > 0.41).unwrap();
            let end = left.iter().rposition(|s| *s != 0.0).unwrap() + 1;
            assert!(left[mixed..end].iter().all(|s| *s != 0.0), "seed {seed}");
            let heard = left[..end].iter().filter(|s| **s != 0.0).count();
            // Both tracks but for the overlap (and what the device had on its way)
            assert!(
                (240_000..=240_960).contains(&heard),
                "seed {seed}: {heard} frames"
            );
            session.handle.blocking().stop();
        });
    }
}

/// The next track opens when its crossfade should have begun: the current one plays on
/// until it is there, and is mixed into it from then on.
#[test]
fn a_late_next_track_shortens_the_crossfade() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let (open, opened) = switchy_thread::sync::mpsc::channel();
            let session = session(vec![
                constant(1, 48_000, 0.4, true),
                gated(2, 48_000, |_| 0.8, opened),
            ]);
            // Due from 0.5 s on
            session.sequencer.set_crossfade(Duration::from_millis(500));
            thread::sleep(Duration::from_millis(700));
            open.send(()).unwrap();
            wait_until_ended(&session);
            let played = audible(&session.capture);
            assert!(played.iter().all(|s| *s != 0.0), "seed {seed}: a gap");
            let overlap = 96_000 - played.len();
            assert!(
                (4_800..=16_800).contains(&overlap),
                "seed {seed}: {overlap}"
            );
            session.handle.blocking().stop();
        });
    }
}

/// A track that opens only once `opened` is told to (a remote track the server is still
/// resolving), playing `value(i)` like [`track`].
fn gated(tag: u64, frames: usize, value: fn(usize) -> f32, opened: GateReceiver) -> SequencedTrack {
    let opened = Arc::new(switchy_thread::sync::Mutex::new(opened));
    SequencedTrack {
        tag: TrackTag(tag),
        start: Duration::ZERO,
        open: Arc::new(move |start| {
            opened
                .lock()
                .unwrap()
                .recv()
                .map_err(|_| PipelineError::new(ErrorKind::Io, "never resolved"))?;
            let plane: Vec<f32> = (0..frames).map(value).collect();
            let source = MemorySource::new(stereo(DEVICE_RATE), vec![plane.clone(), plane])?
                .with_block_frames(480);
            TrackFeed::start(PipelineBuilder::new(StartAt::new(source, start)), 24_000)
        }),
        crossfade_into: true,
    }
}

type GateReceiver = switchy_thread::sync::mpsc::Receiver<()>;

/// The next track opens on its own thread: the current one plays while the next is still
/// opening (a server resolving a `YouTube` stream takes seconds), and the boundary stays
/// gapless once it has opened.
#[test]
fn the_next_track_opens_while_the_current_one_plays() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let (open, opened) = switchy_thread::sync::mpsc::channel();
            let session = session(vec![
                track(1, DEVICE_RATE, 48_000, ramp_a),
                gated(2, 24_000, ramp_b, opened),
            ]);
            // The first track is heard before the second has opened.
            let mut heard = false;
            for _ in 0..500 {
                if session
                    .capture
                    .samples()
                    .iter()
                    .any(|sample| *sample != 0.0)
                {
                    heard = true;
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            open.send(()).unwrap();
            assert!(
                heard,
                "seed {seed}: the first track waited for the next to open"
            );
            wait_until_ended(&session);
            let expected: Vec<f32> = (0..48_000)
                .map(ramp_a)
                .chain((0..24_000).map(ramp_b))
                .collect();
            let played = audible(&session.capture);
            assert_eq!(played.len(), expected.len(), "seed {seed}");
            assert!(
                played == expected,
                "seed {seed}: the boundary isn't gapless"
            );
            session.handle.blocking().stop();
        });
    }
}

/// A next track that fails to open ahead is opened again when it is due, and fails
/// playback then if it still can't.
#[test]
fn a_next_track_failing_to_open_ahead_is_retried_when_due() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    for seed in 0..SEEDS {
        simulate(seed, || {
            let attempts = Arc::new(AtomicUsize::new(0));
            let failing = {
                let attempts = Arc::clone(&attempts);
                SequencedTrack {
                    tag: TrackTag(2),
                    start: Duration::ZERO,
                    open: Arc::new(move |_| {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        Err(PipelineError::new(ErrorKind::Io, "the server is gone"))
                    }),
                    crossfade_into: true,
                }
            };
            let session = session(vec![track(1, DEVICE_RATE, 24_000, ramp_a), failing]);
            let error = session
                .handle
                .blocking()
                .finished()
                .expect_err("a track that can't open fails playback");
            assert!(
                error.to_string().contains("the server is gone"),
                "seed {seed}: {error}"
            );
            // Ahead, then again when due.
            assert_eq!(attempts.load(Ordering::SeqCst), 2, "seed {seed}");
            // The first track played until then.
            assert!(!audible(&session.capture).is_empty(), "seed {seed}");
            session.handle.blocking().stop();
        });
    }
}
