#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "simulator")]
//! Multi-segment pipelines under switchy's deterministic simulator (spec/audio-pipeline
//! Phase 3): every thread, lock, condvar, and clock read is scheduled by a seeded
//! scheduler, so each seed is one reproducible interleaving.
//!
//! Run: `cargo test -p moosicbox_audio_pipeline --features simulator --test pipeline_simulated`

use std::time::Duration;

use moosicbox_audio_pipeline::{
    Data, Emitter, ErrorKind, FormatInfo, Item, Negotiated, PipelineBuilder, PipelineError,
    PipelineHandle, PipelineOptions, Processor, Result, Sink,
    models::{
        ChannelLayout, Epoch, NodeDescriptor, PipelineState, PortKind, SampleFormat, StreamSpec,
    },
    nodes::{Gain, MemorySource, NullSink},
    segment::{processor_descriptor, sink_descriptor},
};
use switchy_thread::{
    simulator,
    sync::{Arc, Mutex},
    thread,
};

const RATE: u32 = 48_000;
const FRAMES: usize = 48_000;
const BLOCK: usize = 480;
const SEEDS: u64 = 200;
const SEEKS_PER_RUN: u64 = 10;

fn counting_source() -> MemorySource {
    #[allow(clippy::cast_precision_loss)]
    let plane: Vec<f32> = (0..FRAMES).map(|i| i as f32).collect();
    MemorySource::new(
        StreamSpec::new(RATE, ChannelLayout::Stereo, SampleFormat::F32),
        vec![plane.clone(), plane],
    )
    .unwrap()
    .with_block_frames(BLOCK)
}

/// (epoch, first position, first sample, frames) per block reaching the sink.
type Blocks = Arc<Mutex<Vec<(Epoch, u64, f32, usize)>>>;

/// The pipeline's handle, for sinks that check the current epoch as data arrives.
type HandleSlot = Arc<Mutex<Option<PipelineHandle>>>;

/// Counts blocks that were already stale (older than the pipeline's epoch) when they
/// reached the sink.
struct StaleCountingSink {
    blocks: Blocks,
    handle: HandleSlot,
    stale: Arc<Mutex<u64>>,
}

impl Sink for StaleCountingSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("stale_counting_sink", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        if let Item::Data(Data::Pcm(block)) = item {
            let current = self
                .handle
                .lock()
                .unwrap()
                .as_ref()
                .map(PipelineHandle::epoch);
            if current.is_some_and(|current| block.epoch() < current) {
                *self.stale.lock().unwrap() += 1;
            }
            self.blocks.lock().unwrap().push((
                block.epoch(),
                block.pts().frames(),
                block.plane(0)[0],
                block.frames(),
            ));
        }
        Ok(())
    }
}

/// Yields to the scheduler a few times per block, widening the window in which a seek
/// can land while a block is in flight.
struct Yielder;

impl Processor for Yielder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("yielder", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        for _ in 0..3 {
            thread::yield_now();
        }
        out.emit(data)
    }
}

/// A small deterministic generator for the controller's choices.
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

fn simulate<R>(seed: u64, f: impl FnOnce() -> R) -> (R, u64) {
    let outcome = simulator::run(seed, f);
    assert!(
        outcome.report.leaked.is_empty(),
        "seed {seed}: {:?}",
        outcome.report
    );
    let result = outcome
        .result
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    (result, outcome.report.trace_hash)
}

fn three_segments(options: PipelineOptions, sink: impl Sink) -> PipelineHandle {
    let mut builder = PipelineBuilder::new(counting_source()).with_options(options);
    builder.queue(1_920);
    builder.push(Gain::new());
    builder.queue(1_920);
    builder.start(sink).unwrap()
}

type StormResult = (Vec<(Epoch, u64, f32, usize)>, Vec<(Epoch, u64)>, u64);

/// Seeks at random moments to random positions, then lets the last epoch play out.
/// Returns the blocks the sink saw, each epoch's landing position, and how many blocks
/// were already stale when they reached the sink.
fn seek_storm(seed: u64) -> StormResult {
    let blocks = Blocks::default();
    let slot = HandleSlot::default();
    let stale = Arc::new(Mutex::new(0));
    let mut builder = PipelineBuilder::new(counting_source()).with_options(PipelineOptions {
        linger: true,
        ..PipelineOptions::default()
    });
    builder.queue(1_920);
    builder.push(Gain::new());
    builder.queue(1_920);
    builder.push(Yielder);
    builder.push(Yielder);
    let handle = builder
        .start(StaleCountingSink {
            blocks: Arc::clone(&blocks),
            handle: Arc::clone(&slot),
            stale: Arc::clone(&stale),
        })
        .unwrap();
    *slot.lock().unwrap() = Some(handle.clone());
    let mut rng = Lcg(seed);
    let mut landings = vec![(Epoch(0), 0)];
    for _ in 0..SEEKS_PER_RUN {
        for _ in 0..rng.next(60) {
            thread::yield_now();
        }
        let to = Duration::from_millis(rng.next(1_000));
        let landed = handle.blocking().seek(to).unwrap();
        landings.push((handle.epoch(), landed.frames()));
    }
    handle.blocking().finished().unwrap();
    handle.blocking().stop();
    let blocks = blocks.lock().unwrap().clone();
    let stale = *stale.lock().unwrap();
    (blocks, landings, stale)
}

#[test]
fn seek_storms_never_deliver_stale_audio_and_replay_by_seed() {
    let mut schedules = std::collections::BTreeSet::new();
    let mut interrupted = 0;
    for seed in 0..SEEDS {
        let ((blocks, landings, stale), hash) = simulate(seed, || seek_storm(seed));
        // A seek can race only with the one block between the sink's epoch check and its
        // consume, so at most one stale block per seek; anything more means stale audio is
        // getting through. (Measured with the gate: at most 2 in any of the 200 seeds;
        // with the gate disabled, a seed lets 17 through.)
        assert!(
            stale <= SEEKS_PER_RUN,
            "seed {seed}: {stale} stale blocks reached the sink"
        );
        let epochs: std::collections::BTreeSet<_> = blocks.iter().map(|b| b.0).collect();
        if epochs.len() > 1 {
            interrupted += 1;
        }

        let landing = |epoch: Epoch| {
            landings
                .iter()
                .find(|(e, _)| *e == epoch)
                .map(|(_, frames)| *frames)
                .unwrap_or_else(|| panic!("seed {seed}: data from unknown epoch {epoch:?}"))
        };
        let mut previous: Option<(Epoch, u64)> = None;
        for &(epoch, pts, first, frames) in &blocks {
            #[allow(clippy::cast_precision_loss)]
            let expected = pts as f32;
            assert!(
                (first - expected).abs() < f32::EPSILON,
                "seed {seed}: sample {first} at position {pts}"
            );
            match previous {
                Some((last_epoch, next_pts)) if last_epoch == epoch => {
                    assert_eq!(pts, next_pts, "seed {seed}: gap or repeat in {epoch:?}");
                }
                Some((last_epoch, _)) => {
                    assert!(epoch > last_epoch, "seed {seed}: epoch went backwards");
                    assert_eq!(
                        pts,
                        landing(epoch),
                        "seed {seed}: {epoch:?} started off target"
                    );
                }
                None => assert_eq!(pts, landing(epoch), "seed {seed}: first block off target"),
            }
            previous = Some((epoch, pts + frames as u64));
        }
        let (last_epoch, end) = previous.expect("the last epoch plays");
        assert_eq!(last_epoch, landings.last().unwrap().0, "seed {seed}");
        assert_eq!(
            end, FRAMES as u64,
            "seed {seed}: the last epoch did not play to the end"
        );

        let ((replayed, _, _), replay_hash) = simulate(seed, || seek_storm(seed));
        assert_eq!(replay_hash, hash, "seed {seed} did not replay");
        assert_eq!(replayed, blocks, "seed {seed} replayed different audio");
        schedules.insert(hash);
    }
    assert!(schedules.len() > 1, "every seed produced the same schedule");
    assert!(
        interrupted > SEEDS / 4,
        "only {interrupted} seeds interrupted playback with a seek"
    );
}

/// Fails when audio arrives before its format.
struct FormatFirstSink {
    announced: bool,
    frames: Arc<Mutex<usize>>,
}

impl Sink for FormatFirstSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("format_first_sink", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        self.announced = true;
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        if let Item::Data(Data::Pcm(block)) = item {
            if !self.announced {
                return Err(PipelineError::new(
                    ErrorKind::Internal,
                    "audio without a format",
                ));
            }
            *self.frames.lock().unwrap() += block.frames();
        }
        Ok(())
    }
}

#[test]
fn a_seek_while_the_pipeline_starts_leaves_every_segment_its_format() {
    let mut failures = vec![];
    for seed in 0..SEEDS {
        let ((result, frames), _) = simulate(seed, || {
            let frames = Arc::new(Mutex::new(0));
            let handle = three_segments(
                PipelineOptions {
                    // Else the source may reach its end before it hears of the seek.
                    linger: true,
                    ..PipelineOptions::default()
                },
                FormatFirstSink {
                    announced: false,
                    frames: Arc::clone(&frames),
                },
            );
            for _ in 0..seed % 20 {
                thread::yield_now();
            }
            let result = handle
                .blocking()
                .seek(Duration::from_millis(500))
                .and_then(|_| handle.blocking().finished());
            handle.blocking().stop();
            let frames = *frames.lock().unwrap();
            (result.map(|_| ()), frames)
        });
        if let Err(error) = result {
            failures.push(format!("seed {seed}: {error}"));
        } else {
            assert!(frames >= FRAMES / 2, "seed {seed}: only {frames} frames");
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {SEEDS} seeds failed: {:#?}",
        failures.len(),
        &failures[..failures.len().min(5)]
    );
}

#[test]
fn stopping_wakes_every_blocked_segment() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let handle = three_segments(
                PipelineOptions {
                    start_paused: true,
                    ..PipelineOptions::default()
                },
                NullSink::new(PortKind::Pcm),
            );
            let mut rng = Lcg(seed);
            for _ in 0..rng.next(400) {
                thread::yield_now();
            }
            handle.blocking().stop();
            assert_eq!(handle.state(), PipelineState::Cancelled, "seed {seed}");
            assert!(handle.blocking().finished().unwrap_err().is_cancelled());
        });
    }
}

/// Fails on its `n`th block.
struct Faulty(usize);

impl Processor for Faulty {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("faulty", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        if self.0 == 0 {
            return Err(PipelineError::new(ErrorKind::Decode, "corrupt block"));
        }
        self.0 -= 1;
        out.emit(data)
    }
}

#[test]
fn failures_reach_every_waiter_and_every_segment_exits() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let mut builder = PipelineBuilder::new(counting_source());
            builder.queue(1_920);
            let faulty = builder.push(Faulty(usize::try_from(seed % 50).unwrap()));
            builder.queue(1_920);
            builder.push(Gain::new());
            let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
            let error = handle.blocking().finished().unwrap_err();
            assert_eq!((error.kind, error.node), (ErrorKind::Decode, Some(faulty)));
            handle.blocking().wait_exited();
            assert_eq!(handle.state(), PipelineState::Failed, "seed {seed}");
        });
    }
}

#[test]
fn backpressure_holds_under_every_schedule() {
    for seed in 0..SEEDS {
        simulate(seed, || {
            let mut builder = PipelineBuilder::new(counting_source());
            let first = builder.queue(1_920);
            builder.push(Gain::new());
            let second = builder.queue(960);
            let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
            let summary = handle.blocking().finished().unwrap();
            let snapshot = handle.snapshot();
            for (queue, capacity) in [(first, 1_920), (second, 960)] {
                let stats = snapshot.queues[&queue];
                assert!(
                    stats.high_watermark < capacity + BLOCK as u64,
                    "seed {seed}: {stats:?}"
                );
                assert_eq!(stats.pushes, stats.pops, "seed {seed}: {stats:?}");
            }
            let sink = summary.nodes.values().last().unwrap();
            assert_eq!(sink.stats.frames_in, FRAMES as u64, "seed {seed}");
            handle.blocking().wait_exited();
        });
    }
}

#[test]
fn taps_never_stall_or_lose_data_under_every_schedule() {
    use moosicbox_audio_pipeline::{TapItem, TapOptions, TapPoint, TapPolicy};

    for seed in 0..SEEDS {
        simulate(seed, || {
            let mut builder =
                PipelineBuilder::new(counting_source()).with_options(PipelineOptions {
                    start_paused: true,
                    ..PipelineOptions::default()
                });
            builder.queue(1_920);
            let gain = builder.push(Gain::new());
            let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
            let unread = handle
                .tap(
                    TapPoint::After(gain),
                    TapOptions {
                        capacity: 2,
                        policy: TapPolicy::DropOldest,
                    },
                )
                .unwrap();
            let mut lossless = handle
                .tap(
                    TapPoint::After(gain),
                    TapOptions {
                        capacity: 2,
                        policy: TapPolicy::Block,
                    },
                )
                .unwrap();
            let reader = thread::spawn(move || {
                let mut frames = 0;
                while let Some(item) = lossless.next_blocking() {
                    if let TapItem::Pcm(block) = item {
                        frames += block.frames();
                    }
                }
                frames
            });
            handle.resume();
            handle.blocking().finished().unwrap();
            handle.blocking().wait_exited();
            assert_eq!(reader.join().unwrap(), FRAMES, "seed {seed}");
            assert!(unread.dropped() > 0, "seed {seed}");
        });
    }
}

/// Multiplies by 1.0: audible-neutral, so edits must not change any sample.
struct Unity;

impl Processor for Unity {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("unity", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        out.emit(data)
    }
}

type EditStormResult = (Vec<(Epoch, u64, f32, usize)>, Vec<(Epoch, u64)>, usize);

/// Interleaves seeks with inserts, removals, and bypass toggles of neutral nodes in every
/// segment, then plays the last epoch out.
fn edit_storm(seed: u64) -> EditStormResult {
    let blocks = Blocks::default();
    let slot = HandleSlot::default();
    let mut builder = PipelineBuilder::new(counting_source()).with_options(PipelineOptions {
        linger: true,
        ..PipelineOptions::default()
    });
    let first = builder.push(Unity);
    builder.queue(1_920);
    let middle = builder.push(Gain::new());
    builder.queue(1_920);
    let last = builder.push(Yielder);
    let handle = builder
        .start(StaleCountingSink {
            blocks: Arc::clone(&blocks),
            handle: Arc::clone(&slot),
            stale: Arc::new(Mutex::new(0)),
        })
        .unwrap();
    *slot.lock().unwrap() = Some(handle.clone());

    let mut rng = Lcg(seed);
    let mut landings = vec![(Epoch(0), 0)];
    let mut inserted = vec![];
    let mut bypassed = false;
    let mut edits = 0;
    for _ in 0..16 {
        for _ in 0..rng.next(40) {
            thread::yield_now();
        }
        let blocking = handle.blocking();
        match rng.next(5) {
            0 => {
                let landed = blocking
                    .seek(Duration::from_millis(rng.next(1_000)))
                    .unwrap();
                landings.push((handle.epoch(), landed.frames()));
            }
            1 => {
                let at = [first, middle, last][usize::try_from(rng.next(3)).unwrap()];
                inserted.push(blocking.insert_after(at, Unity).unwrap());
                edits += 1;
            }
            2 => {
                if let Some(node) = inserted.pop() {
                    blocking.remove(node).unwrap();
                    edits += 1;
                }
            }
            3 => {
                bypassed = !bypassed;
                blocking.bypass(middle, bypassed).unwrap();
                edits += 1;
            }
            _ => {
                let at = [middle, last][usize::try_from(rng.next(2)).unwrap()];
                inserted.push(blocking.insert_before(at, Unity).unwrap());
                edits += 1;
            }
        }
    }
    handle.blocking().finished().unwrap();
    let description = handle.describe();
    assert_connected(&description);
    handle.blocking().stop();
    let blocks = blocks.lock().unwrap().clone();
    (blocks, landings, edits)
}

/// The description's edges form one path from the source to the sink.
fn assert_connected(description: &moosicbox_audio_pipeline::models::PipelineDescription) {
    let mut edges = description.edges.clone();
    let mut at = moosicbox_audio_pipeline::models::NodeId(0);
    let mut visited = 1;
    while let Some(index) = edges.iter().position(|edge| edge.from == at) {
        at = edges.remove(index).to;
        visited += 1;
    }
    assert!(edges.is_empty(), "dangling edges: {edges:?}");
    let real = description.nodes.values().filter(|d| !d.auto).count();
    assert_eq!(visited, real, "{description:?}");
}

#[test]
fn live_edits_interleaved_with_seeks_keep_audio_and_graph_intact() {
    let mut total_edits = 0;
    for seed in 0..SEEDS {
        let ((blocks, landings, edits), hash) = simulate(seed, || edit_storm(seed));
        total_edits += edits;
        let landing = |epoch: Epoch| {
            landings
                .iter()
                .find(|(e, _)| *e == epoch)
                .map(|(_, frames)| *frames)
                .unwrap_or_else(|| panic!("seed {seed}: unknown epoch {epoch:?}"))
        };
        let mut previous: Option<(Epoch, u64)> = None;
        for &(epoch, pts, first, frames) in &blocks {
            #[allow(clippy::cast_precision_loss)]
            let expected = pts as f32;
            assert!(
                (first - expected).abs() <= expected * 1e-6 + 1e-6,
                "seed {seed}: an edit changed the audio ({first} at {pts})"
            );
            match previous {
                Some((last_epoch, next)) if last_epoch == epoch => {
                    assert_eq!(pts, next, "seed {seed}: gap or repeat in {epoch:?}");
                }
                Some((last_epoch, _)) => {
                    assert!(epoch > last_epoch, "seed {seed}");
                    assert_eq!(pts, landing(epoch), "seed {seed}");
                }
                None => assert_eq!(pts, landing(epoch), "seed {seed}"),
            }
            previous = Some((epoch, pts + frames as u64));
        }
        assert_eq!(previous.map(|p| p.1), Some(FRAMES as u64), "seed {seed}");
        let ((replayed, _, _), replay) = simulate(seed, || edit_storm(seed));
        assert_eq!(replay, hash, "seed {seed} did not replay");
        assert_eq!(replayed, blocks, "seed {seed}");
    }
    assert!(
        total_edits as u64 > SEEDS * 5,
        "only {total_edits} edits were exercised"
    );
}

/// A sink that yields many times per block: the slowest consumer in the run.
struct Sluggish(Arc<Mutex<u64>>);

impl Sink for Sluggish {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("sluggish", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        if let Item::Data(Data::Pcm(block)) = item {
            for _ in 0..50 {
                thread::yield_now();
            }
            *self.0.lock().unwrap() += block.frames() as u64;
        }
        Ok(())
    }
}

/// Counts frames as fast as they come.
struct Counting(Arc<Mutex<u64>>);

impl Sink for Counting {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("counting", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        if let Item::Data(Data::Pcm(block)) = item {
            *self.0.lock().unwrap() += block.frames() as u64;
        }
        Ok(())
    }
}

#[test]
fn a_lossy_slow_branch_never_costs_a_lossless_branch_any_audio() {
    use moosicbox_audio_pipeline::{BranchOptions, BranchPolicy};

    for seed in 0..SEEDS {
        simulate(seed, || {
            let mut builder = PipelineBuilder::new(counting_source());
            builder.push(Gain::new());
            let lossless = builder.branch(BranchOptions::new(1_920));
            let lossy = builder.branch(BranchOptions {
                capacity: 960,
                policy: BranchPolicy::DropOldest,
                detach_on_failure: false,
            });
            let lossless_frames = Arc::new(Mutex::new(0));
            let lossy_frames = Arc::new(Mutex::new(0));
            let handle = builder
                .start_branches(vec![
                    (lossless, Box::new(Counting(Arc::clone(&lossless_frames)))),
                    (lossy, Box::new(Sluggish(Arc::clone(&lossy_frames)))),
                ])
                .unwrap();
            handle.blocking().finished().unwrap();
            handle.blocking().wait_exited();
            assert_eq!(
                *lossless_frames.lock().unwrap(),
                FRAMES as u64,
                "seed {seed}"
            );
            assert!(
                *lossy_frames.lock().unwrap() <= FRAMES as u64,
                "seed {seed}"
            );
        });
    }
}
