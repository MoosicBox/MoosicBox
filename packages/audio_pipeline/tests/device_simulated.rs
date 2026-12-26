#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(feature = "simulator", feature = "resample"))]
//! Playback on a simulated device (spec/audio-pipeline Phase 8.6): a `ClockedSink` plays
//! its ring every period of simulated time, so progress, seek latency, pause, and
//! underruns are checked deterministically, seed by seed.
//!
//! Run: `cargo test -p moosicbox_audio_pipeline --features simulator,resample --test device_simulated`

use std::time::Duration;

use moosicbox_audio_pipeline::{
    ErrorKind, PipelineBuilder, PipelineHandle, PipelineOptions,
    models::{ChannelLayout, MediaPos, PipelineEvent, SampleFormat, StreamSpec},
    nodes::{ClockedSink, DeviceCapture, MemorySource},
};
use switchy_thread::{simulator, thread};

const SOURCE_RATE: u32 = 44_100;
const DEVICE_RATE: u32 = 48_000;
const SEEDS: u64 = 20;
/// The device plays 10 ms per period.
const PERIOD: Duration = Duration::from_millis(10);
const PERIOD_FRAMES: usize = 480;

/// Runs `f` under the simulator with a 1 ms clock step (the default step size is drawn per
/// seed and can be hours, far coarser than a device period).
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

/// 2 s of stereo audio at 44.1 kHz: 0.25 for the first second, 0.75 for the second.
fn source() -> MemorySource {
    let plane: Vec<f32> = (0..2 * SOURCE_RATE as usize)
        .map(|i| if i < SOURCE_RATE as usize { 0.25 } else { 0.75 })
        .collect();
    MemorySource::new(
        StreamSpec::new(SOURCE_RATE, ChannelLayout::Stereo, SampleFormat::F32),
        vec![plane.clone(), plane],
    )
    .unwrap()
    .with_block_frames(441)
}

struct Playback {
    handle: PipelineHandle,
    capture: DeviceCapture,
    clock: moosicbox_audio_pipeline::SinkClock,
}

fn play(ring: Duration, options: PipelineOptions) -> Playback {
    let device = ClockedSink::new(
        StreamSpec::new(DEVICE_RATE, ChannelLayout::Stereo, SampleFormat::F32),
        ring,
        PERIOD,
    );
    let capture = device.capture();
    let clock = device.sink_clock();
    let handle = PipelineBuilder::new(source())
        .with_options(PipelineOptions {
            clock_interval: Duration::from_millis(20),
            ..options
        })
        .start(device)
        .unwrap();
    Playback {
        handle,
        capture,
        clock,
    }
}

fn played(playback: &Playback) -> u64 {
    playback
        .clock
        .stats()
        .played
        .map_or(0, |played| played.rescale(rate(SOURCE_RATE)).frames())
}

fn rate(rate: u32) -> std::num::NonZeroU32 {
    std::num::NonZeroU32::new(rate).unwrap()
}

#[test]
fn progress_after_a_seek_is_the_source_position_on_a_device_at_another_rate() {
    // K14: the source is 44.1 kHz, the device 48 kHz.
    for seed in 0..SEEDS {
        simulate(seed, || {
            let playback = play(Duration::from_millis(150), PipelineOptions::default());
            thread::sleep(Duration::from_millis(300));
            playback
                .handle
                .blocking()
                .seek(Duration::from_secs(1))
                .unwrap();
            thread::sleep(Duration::from_millis(400));
            let position = played(&playback);
            let after = Duration::from_millis(400);
            // At least the seek target; at most the target plus the time since (the device
            // cannot have played more than real time allows).
            assert!(
                position >= u64::from(SOURCE_RATE),
                "seed {seed}: at {position} after a seek to 1 s"
            );
            let elapsed = (after.as_secs_f64() * f64::from(SOURCE_RATE)) as u64;
            assert!(
                position <= u64::from(SOURCE_RATE) + elapsed,
                "seed {seed}: at {position}, beyond 1 s + {after:?}"
            );
            assert_eq!(
                playback.handle.snapshot().clock.map(|clock| clock.epoch),
                Some(playback.handle.epoch())
            );
            playback.handle.blocking().stop();
        });
    }
}

#[test]
fn a_seek_silences_the_old_audio_within_one_period() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let playback = play(Duration::from_millis(150), PipelineOptions::default());
            thread::sleep(Duration::from_millis(200));
            // The device has 150 ms of the first second buffered; seek into the second.
            let at = playback.capture.samples().len();
            playback
                .handle
                .blocking()
                .seek(Duration::from_millis(1_500))
                .unwrap();
            thread::sleep(Duration::from_millis(200));
            let samples = playback.capture.samples();
            // At most the period in flight when the seek was asked plays old audio.
            let cut = at + 2 * PERIOD_FRAMES * 2;
            let old = samples[cut..]
                .iter()
                .filter(|sample| (**sample - 0.25).abs() < 0.01)
                .count();
            assert_eq!(old, 0, "seed {seed}: old audio played after the seek");
            assert!(
                samples[cut..]
                    .iter()
                    .any(|sample| (*sample - 0.75).abs() < 0.01),
                "seed {seed}: the new position never played"
            );
            playback.handle.blocking().stop();
        });
    }
}

#[test]
fn pause_consumes_nothing_and_loses_nothing() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let playback = play(Duration::from_millis(150), PipelineOptions::default());
            thread::sleep(Duration::from_millis(300));
            playback.handle.pause();
            thread::sleep(Duration::from_millis(50));
            let paused_at = playback.clock.consumed_frames();
            let position = played(&playback);
            thread::sleep(Duration::from_millis(500));
            assert_eq!(
                playback.clock.consumed_frames(),
                paused_at,
                "seed {seed}: a paused device consumed audio"
            );
            assert_eq!(played(&playback), position, "seed {seed}");
            playback.handle.resume();
            playback.handle.blocking().finished().unwrap();
            // Every frame of the source was played exactly once despite the pause.
            assert_eq!(
                playback.clock.consumed_frames(),
                2 * u64::from(DEVICE_RATE),
                "seed {seed}"
            );
            assert_eq!(playback.clock.stats().underruns, 0, "seed {seed}");
            playback.handle.blocking().stop();
        });
    }
}

#[test]
fn a_device_that_runs_dry_counts_underruns_and_finishes() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            // A 5 ms ring cannot cover a 10 ms period: it runs dry every period.
            let playback = play(Duration::from_millis(5), PipelineOptions::default());
            let mut events = playback.handle.events_from_start();
            playback.handle.blocking().finished().unwrap();
            playback.handle.blocking().stop();
            let underruns = playback.clock.stats().underruns;
            assert!(underruns > 0, "seed {seed}");
            let mut reported = 0;
            while let Some(record) = events.try_next() {
                if let PipelineEvent::Underrun { total, .. } = record.event {
                    reported = total;
                }
            }
            assert!(reported > 0, "seed {seed}: no underrun event");
        });
    }
}

#[test]
fn a_track_starts_progresses_and_ends() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let playback = play(Duration::from_millis(150), PipelineOptions::default());
            let mut events = playback.handle.events_from_start();
            playback.handle.blocking().finished().unwrap();
            playback.handle.blocking().stop();
            let mut seen = vec![];
            let mut last = MediaPos::zero(rate(SOURCE_RATE));
            while let Some(record) = events.try_next() {
                match record.event {
                    PipelineEvent::TrackStarted { .. } => seen.push("started"),
                    PipelineEvent::TrackEnded { .. } => seen.push("ended"),
                    PipelineEvent::Progress { position, .. } => {
                        assert!(
                            position.rescale(rate(SOURCE_RATE)).frames()
                                >= last.rescale(rate(SOURCE_RATE)).frames(),
                            "seed {seed}: progress went backwards"
                        );
                        last = position;
                        if seen.last() != Some(&"progress") {
                            seen.push("progress");
                        }
                    }
                    _ => {}
                }
            }
            assert_eq!(seen, ["started", "progress", "ended"], "seed {seed}");
            // The last progress is the end of the source.
            assert!(
                last.rescale(rate(SOURCE_RATE)).frames() + 441 >= 2 * u64::from(SOURCE_RATE),
                "seed {seed}: last progress {last:?}"
            );
        });
    }
}

/// A device that stops asking for audio fails playback within a few seconds, in the middle
/// of the audio and at its end, but a paused one (which plays silence) never does.
#[test]
fn a_lost_device_is_reported_and_a_paused_one_is_not() {
    for (seed, lost_after) in [(0, 200), (1, 1_000), (2, 1_950)] {
        simulate(seed, || {
            let device = ClockedSink::new(
                StreamSpec::new(DEVICE_RATE, ChannelLayout::Stereo, SampleFormat::F32),
                Duration::from_millis(100),
                Duration::from_millis(10),
            );
            let unplugged = device.unplugged();
            let handle = PipelineBuilder::new(source()).start(device).unwrap();
            thread::sleep(Duration::from_millis(100));
            handle.pause();
            thread::sleep(Duration::from_secs(20));
            assert!(handle.failure().is_none(), "seed {seed}: failed by a pause");
            handle.resume();
            thread::sleep(Duration::from_millis(lost_after - 100));
            unplugged.store(true, std::sync::atomic::Ordering::Relaxed);
            let start = switchy_time::instant_now();
            let error = handle.blocking().finished().unwrap_err();
            assert_eq!(error.kind, ErrorKind::Device, "seed {seed}: {error}");
            let took = switchy_time::instant_now() - start;
            assert!(took < Duration::from_secs(5), "seed {seed}: {took:?}");
            handle.blocking().stop();
        });
    }
}
