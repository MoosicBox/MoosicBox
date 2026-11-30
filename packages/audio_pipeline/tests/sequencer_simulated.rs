#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "simulator")]
//! A playback session's sequencer on a simulated device (spec/audio-pipeline Phase 9.5):
//! gapless boundaries (same rate, and across a rate change), track events, seeking within
//! a track, and replacing the queue, deterministically by seed.
//!
//! Run: `cargo test -p moosicbox_audio_pipeline --features simulator --test sequencer_simulated`

use std::{sync::Arc, time::Duration};

use moosicbox_audio_pipeline::{
    PipelineBuilder, PipelineHandle, PipelineOptions,
    models::{ChannelLayout, PipelineEvent, SampleFormat, StreamSpec, TrackTag},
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
