#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "simulator")]
//! Changing what follows the track being played, on a simulated device: the samples heard
//! say which track and frame they are, so every break, cut, and repetition is seen.
//!
//! Run: `cargo test -p moosicbox_audio_pipeline --features simulator --test queue_edits_simulated`

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use moosicbox_audio_pipeline::{
    BranchOptions, PipelineBuilder, PipelineHandle, PipelineOptions, Sink,
    models::{ChannelLayout, PipelineEvent, PipelineState, SampleFormat, StreamSpec, TrackTag},
    nodes::{
        ClockedSink, DeviceCapture, MemorySource, SequencedTrack, Sequencer, SequencerHandle,
        StartAt, TrackFeed, UpcomingChange,
    },
};
use switchy_thread::{simulator, thread};

const RATE: u32 = 48_000;
/// The frames the device plays at once: they may be on their way when an edit is made.
const PERIOD: usize = 480;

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

fn stereo() -> StreamSpec {
    StreamSpec::new(RATE, ChannelLayout::Stereo, SampleFormat::F32)
}

/// A track whose samples say what they are: the tag, plus the frame index / 65536.
fn coded(tag: u64, frames: usize) -> SequencedTrack {
    SequencedTrack {
        tag: TrackTag(tag),
        start: Duration::ZERO,
        open: Arc::new(move |start, _| {
            let plane: Vec<f32> = (0..frames)
                .map(|i| tag as f32 + i as f32 / 65_536.0)
                .collect();
            let source =
                MemorySource::new(stereo(), vec![plane.clone(), plane])?.with_block_frames(480);
            TrackFeed::start(PipelineBuilder::new(StartAt::new(source, start)), 24_000)
        }),
        crossfade_into: false,
    }
}

/// Consecutive frames of one [`coded`] track, or silence (track 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    track: u64,
    from: usize,
    frames: usize,
}

const fn run(track: u64, from: usize, frames: usize) -> Run {
    Run {
        track,
        from,
        frames,
    }
}

struct Session {
    handle: PipelineHandle,
    sequencer: SequencerHandle,
    capture: DeviceCapture,
}

impl Session {
    fn new(tracks: Vec<SequencedTrack>) -> Self {
        let (sequencer, control) = Sequencer::new(stereo());
        control.replace(tracks);
        let device = ClockedSink::new(
            stereo(),
            Duration::from_millis(100),
            Duration::from_millis(10),
        );
        let capture = device.capture();
        control.set_clocks([device.sink_clock()]);
        let handle = PipelineBuilder::new(sequencer)
            .with_options(PipelineOptions {
                linger: true,
                clock_interval: Duration::from_millis(10),
                ..PipelineOptions::default()
            })
            .start(device)
            .unwrap();
        Self {
            handle,
            sequencer: control,
            capture,
        }
    }

    fn set_upcoming(&self, after: u64, tracks: Vec<SequencedTrack>) {
        match self.sequencer.set_upcoming(TrackTag(after), tracks) {
            UpcomingChange::Applied { resume: true } => self.handle.continue_stream(),
            UpcomingChange::Applied { resume: false } => {}
            UpcomingChange::NotPlaying => panic!("track {after} isn't playing"),
        }
    }

    /// Waits until the device has played everything.
    fn wait_until_ended(&self) {
        for _ in 0..1_000 {
            let clock = self.handle.snapshot().clock;
            if clock.is_some_and(|clock| clock.ended) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("playback never ended: {:?}", self.runs(0));
    }

    fn frames_played(&self) -> usize {
        self.capture.samples().len() / 2
    }

    /// What was played from device frame `at` on, without the silence at either end.
    fn runs(&self, at: usize) -> Vec<Run> {
        let mut runs: Vec<Run> = vec![];
        for sample in self.capture.samples().iter().step_by(2).skip(at) {
            let track = sample.trunc() as u64;
            let frame = (sample.fract() * 65_536.0) as usize;
            match runs.last_mut() {
                Some(last)
                    if last.track == track && (track == 0 || last.from + last.frames == frame) =>
                {
                    last.frames += 1;
                }
                _ => runs.push(run(track, frame, 1)),
            }
        }
        if runs.last().is_some_and(|last| last.track == 0) {
            runs.pop();
        }
        if runs.first().is_some_and(|first| first.track == 0) {
            runs.remove(0);
        }
        runs
    }
}

/// The next track is replaced at any moment of the first, up to its last milliseconds,
/// when the device already has the start of the old next one, and also after that started.
#[test]
fn a_replaced_next_track_is_never_heard() {
    for seed in 0..120 {
        simulate(seed, || {
            let session = Session::new(vec![coded(1, 24_000), coded(2, 24_000)]);
            thread::sleep(Duration::from_millis(seed * 5));
            session.set_upcoming(1, vec![coded(3, 9_600), coded(4, 9_600)]);
            let edited = session.frames_played();
            session.wait_until_ended();

            let after = session.runs(edited + PERIOD);
            assert!(
                after.iter().all(|run| run.track != 2),
                "seed {seed}: {after:?}"
            );
            let all = session.runs(0);
            assert_eq!(all[0], run(1, 0, 24_000), "seed {seed}: {all:?}");
            assert!(
                all.ends_with(&[run(3, 0, 9_600), run(4, 0, 9_600)]),
                "seed {seed}: {all:?}"
            );
            // No break, unless the edit came when the first track was as good as over.
            if edited + 4 * PERIOD < 24_000 {
                assert_eq!(all.len(), 3, "seed {seed}: {all:?}");
            }
            session.handle.blocking().stop();
        });
    }
}

/// Taking out everything that follows ends the stream after the current track, also when
/// the sequencer had long read past it.
#[test]
fn clearing_what_follows_ends_after_the_current_track() {
    for seed in 0..100 {
        simulate(seed, || {
            let session = Session::new(vec![coded(1, 24_000), coded(2, 2_400), coded(3, 2_400)]);
            thread::sleep(Duration::from_millis(seed * 5));
            session.set_upcoming(1, vec![]);
            let edited = session.frames_played();
            session.wait_until_ended();
            let after = session.runs(edited + PERIOD);
            assert!(
                after.iter().all(|run| run.track == 1),
                "seed {seed}: {after:?}"
            );
            assert_eq!(session.runs(0)[0], run(1, 0, 24_000), "seed {seed}");
            session.handle.blocking().stop();
        });
    }
}

/// A track added while the last one is playing out (all its audio is in the device, and
/// the stream has ended) follows it without a gap.
#[test]
fn a_track_added_while_the_last_one_plays_out_follows_gaplessly() {
    for seed in 0..100 {
        simulate(seed, || {
            let session = Session::new(vec![coded(1, 24_000)]);
            thread::sleep(Duration::from_millis(seed * 5));
            session.set_upcoming(1, vec![coded(2, 9_600)]);
            let edited = session.frames_played();
            thread::sleep(Duration::from_millis(1_200));
            session.wait_until_ended();
            let all = session.runs(0);
            assert_eq!(all[0], run(1, 0, 24_000), "seed {seed}: {all:?}");
            assert!(all.ends_with(&[run(2, 0, 9_600)]), "seed {seed}: {all:?}");
            if edited + 4 * PERIOD < 24_000 {
                assert_eq!(all.len(), 2, "seed {seed}: {all:?}");
            }
            session.handle.blocking().stop();
        });
    }
}

/// A track added while the last one plays out on two outputs is played by a pipeline that
/// runs: the outputs, each on its own thread, notice later than the source that it goes on.
#[test]
fn a_zone_that_goes_on_is_not_finished() {
    for seed in 0..60 {
        simulate(seed, || {
            let (sequencer, control) = Sequencer::new(stereo());
            control.replace([coded(1, 24_000)]);
            let mut builder = PipelineBuilder::new(sequencer).with_options(PipelineOptions {
                linger: true,
                clock_interval: Duration::from_millis(10),
                ..PipelineOptions::default()
            });
            let mut clocks = vec![];
            let sinks = (0..2)
                .map(|_| {
                    let device = ClockedSink::new(
                        stereo(),
                        Duration::from_millis(100),
                        Duration::from_millis(10),
                    );
                    clocks.push(device.sink_clock());
                    let branch = builder.branch(BranchOptions::new(4_800));
                    (branch, Box::new(device) as Box<dyn Sink>)
                })
                .collect();
            control.set_clocks(clocks.iter().cloned());
            let handle = builder.start_branches(sinks).unwrap();

            // Everything is in the devices from 0.4 s on
            thread::sleep(Duration::from_millis(400 + seed));
            let change = control.set_upcoming(TrackTag(1), [coded(2, 24_000)]);
            if matches!(change, UpcomingChange::Applied { resume: true }) {
                handle.continue_stream();
            }
            thread::sleep(Duration::from_millis(300));
            for clock in &clocks {
                assert_eq!(clock.stats().track, Some(TrackTag(2)), "seed {seed}");
            }
            assert_eq!(handle.state(), PipelineState::Running, "seed {seed}");
            thread::sleep(Duration::from_millis(700));
            assert_eq!(handle.state(), PipelineState::Finished, "seed {seed}");
            handle.blocking().stop();
        });
    }
}

/// A stop (nothing queued, and a seek) right after an edit ends the stream, though the edit
/// said that more follows the track playing.
#[test]
fn a_stop_after_an_edit_ends_the_stream() {
    for seed in 0..80 {
        simulate(seed, || {
            // Added behind the last track, or in place of another one
            let mut queue = vec![coded(1, 24_000)];
            if seed % 2 == 1 {
                queue.push(coded(2, 9_600));
            }
            let session = Session::new(queue);
            let mut events = session.handle.events_from_start();
            thread::sleep(Duration::from_millis(50 + seed * 5));
            session.set_upcoming(1, vec![coded(3, 9_600)]);
            session.sequencer.replace([]);
            session.handle.blocking().seek(Duration::ZERO).unwrap();
            thread::sleep(Duration::from_millis(100));

            let clock = session.handle.snapshot().clock.unwrap();
            assert!(clock.ended, "seed {seed}: {clock:?}");
            assert_eq!(
                session.handle.state(),
                PipelineState::Finished,
                "seed {seed}"
            );
            let mut ended = vec![];
            while let Some(record) = events.try_next() {
                if let PipelineEvent::TrackEnded { track } = record.event {
                    ended.push(track.0);
                }
            }
            assert_eq!(ended, [1], "seed {seed}");
            session.handle.blocking().stop();
        });
    }
}

/// The next track was mixed into the end of the current one already, but not heard yet,
/// when it is taken out: the current one ends as it is.
#[test]
fn replacing_a_track_mixed_in_already_puts_the_end_back() {
    for seed in 0..60 {
        simulate(seed, || {
            let next = SequencedTrack {
                crossfade_into: true,
                ..coded(2, 24_000)
            };
            let session = Session::new(vec![coded(1, 24_000), next]);
            session.sequencer.set_crossfade(Duration::from_millis(100));
            // The mix is heard from 0.4 s, and made up to 0.1 s before.
            thread::sleep(Duration::from_millis(80 + seed * 5));
            session.set_upcoming(1, vec![coded(3, 9_600)]);
            session.wait_until_ended();
            assert_eq!(
                session.runs(0),
                [run(1, 0, 24_000), run(3, 0, 9_600)],
                "seed {seed}"
            );
            session.handle.blocking().stop();
        });
    }
}

/// A seek in the last moments of a track, when the next is being decoded already, is one
/// in the track being heard.
#[test]
fn a_seek_near_the_end_is_in_the_track_being_heard() {
    for seed in 0..60 {
        simulate(seed, || {
            let session = Session::new(vec![coded(1, 24_000), coded(2, 9_600), coded(3, 9_600)]);
            thread::sleep(Duration::from_millis(150 + seed * 5));
            session.sequencer.seek_next_in(TrackTag(1));
            session
                .handle
                .blocking()
                .seek(Duration::from_millis(100))
                .unwrap();
            session.wait_until_ended();
            let all = session.runs(0);
            assert!(
                all.ends_with(&[run(1, 4_800, 19_200), run(2, 0, 9_600), run(3, 0, 9_600)]),
                "seed {seed}: {all:?}"
            );
            assert!(all.len() <= 5, "seed {seed}: {all:?}");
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

/// Any sequence of edits, made at any moment: a track taken out is not heard after the
/// edit, no track that stays is cut, and in the end the last list plays in order.
#[test]
fn random_edits_play_what_the_last_one_says() {
    // `SEQ_SEED=<n>` replays one seed.
    let seeds: Vec<u64> = std::env::var("SEQ_SEED")
        .map_or_else(|_| (0..200).collect(), |seed| vec![seed.parse().unwrap()]);
    for seed in seeds {
        simulate(seed, || random_edits(seed));
    }
}

fn fresh(rng: &mut Lcg, tag: &mut u64) -> (u64, usize) {
    *tag += 1;
    let frames = 480 * (5 + rng.next(45)) + rng.next(480);
    (*tag, frames as usize)
}

fn tracks(list: &[(u64, usize)]) -> Vec<SequencedTrack> {
    list.iter()
        .map(|(tag, frames)| coded(*tag, *frames))
        .collect()
}

fn random_edits(seed: u64) {
    let mut rng = Lcg(seed);
    let mut tag = 0;
    let mut list: Vec<_> = (0..3).map(|_| fresh(&mut rng, &mut tag)).collect();
    let mut removed = BTreeSet::new();
    let session = Session::new(tracks(&list));
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(rng.next(300)));
        let clock = session.handle.snapshot().clock.unwrap();
        let playing = clock.track.map_or(list[0].0, |track| track.0);
        let index = list.iter().position(|(tag, _)| *tag == playing);
        list.drain(..index.unwrap_or_else(|| panic!("seed {seed}: {playing} plays")));
        let kept = 1 + rng.next(list.len() as u64) as usize;
        removed.extend(list.split_off(kept).into_iter().map(|(tag, _)| tag));
        for _ in 0..rng.next(4) {
            list.push(fresh(&mut rng, &mut tag));
        }
        session.set_upcoming(playing, tracks(&list[1..]));
        let edited = session.frames_played();
        thread::sleep(Duration::from_millis(30));
        let after = session.runs(edited + PERIOD);
        assert!(
            after.iter().all(|run| !removed.contains(&run.track)),
            "seed {seed}: {after:?} has one of {removed:?}"
        );
    }
    let left: usize = list.iter().map(|(_, frames)| frames).sum();
    thread::sleep(Duration::from_millis(left as u64 / 48 + 300));
    session.wait_until_ended();

    let mut all: Vec<Run> = vec![];
    for run in session.runs(0).into_iter().filter(|run| run.track != 0) {
        match all.last_mut() {
            // A track that starts when the device has nothing (the one before was cut) may
            // run dry once at its start.
            Some(last)
                if last.track == run.track
                    && last.frames == run.from
                    && last.frames < 2 * PERIOD =>
            {
                last.frames += run.frames;
            }
            _ => all.push(run),
        }
    }
    let last: Vec<Run> = list
        .iter()
        .map(|(tag, frames)| run(*tag, 0, *frames))
        .collect();
    assert!(all.ends_with(&last), "seed {seed}: {all:?}, not {last:?}");
    // In order, and none twice.
    assert!(
        all.windows(2).all(|pair| pair[0].track < pair[1].track),
        "seed {seed}: {all:?}"
    );
    session.handle.blocking().stop();
}
