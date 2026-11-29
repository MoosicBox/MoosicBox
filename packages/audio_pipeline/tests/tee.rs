#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(not(feature = "simulator"))]
//! Fan-out into branches (spec/audio-pipeline Phase 4.2).

use std::time::Duration;

use moosicbox_audio_pipeline::{
    BranchOptions, BranchPolicy, Data, ErrorKind, FormatInfo, Item, Negotiated, PipelineBuilder,
    PipelineError, PipelineOptions, Result, Sink,
    models::{
        ChannelLayout, Epoch, NodeDescriptor, PipelineEvent, PipelineState, PortKind, SampleFormat,
        StreamSpec,
    },
    nodes::{Gain, Hasher, MemorySource, NullSink},
    segment::sink_descriptor,
};
use pretty_assertions::assert_eq;
use switchy_thread::sync::{Arc, Mutex};

fn counting(frames: usize) -> MemorySource {
    #[allow(clippy::cast_precision_loss)]
    let plane: Vec<f32> = (0..frames).map(|i| i as f32).collect();
    MemorySource::new(
        StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32),
        vec![plane.clone(), plane],
    )
    .unwrap()
    .with_block_frames(480)
}

/// (epoch, first position, frames) per received block.
type FrameLog = Arc<Mutex<Vec<(Epoch, u64, usize)>>>;

/// Counts frames; optionally slow, optionally failing after some blocks.
struct TestSink {
    frames: FrameLog,
    delay: Duration,
    fail_after: Option<usize>,
}

impl TestSink {
    fn new() -> (Self, FrameLog) {
        let frames = Arc::new(Mutex::new(vec![]));
        (
            Self {
                frames: Arc::clone(&frames),
                delay: Duration::ZERO,
                fail_after: None,
            },
            frames,
        )
    }
}

impl Sink for TestSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("test_sink", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        if let Item::Data(Data::Pcm(block)) = item {
            let mut frames = self.frames.lock().unwrap();
            if self.fail_after.is_some_and(|after| frames.len() >= after) {
                return Err(PipelineError::new(ErrorKind::Device, "device unplugged"));
            }
            frames.push((block.epoch(), block.pts().frames(), block.frames()));
            drop(frames);
            if !self.delay.is_zero() {
                std::thread::sleep(self.delay);
            }
        }
        Ok(())
    }
}

fn total(frames: &FrameLog) -> usize {
    frames.lock().unwrap().iter().map(|f| f.2).sum()
}

#[test]
fn every_blocking_branch_receives_the_same_audio() {
    let mut builder = PipelineBuilder::new(counting(48_000));
    builder.push(Gain::new());
    let a = builder.branch(BranchOptions::new(1_920));
    let (hasher_a, totals_a) = Hasher::new(PortKind::Pcm);
    builder.push_to(a, hasher_a);
    let b = builder.branch(BranchOptions::new(960));
    let (hasher_b, totals_b) = Hasher::new(PortKind::Pcm);
    builder.push_to(b, hasher_b);
    let handle = builder
        .start_branches(vec![
            (a, Box::new(NullSink::new(PortKind::Pcm))),
            (b, Box::new(NullSink::new(PortKind::Pcm))),
        ])
        .unwrap();
    let summary = handle.blocking().finished().unwrap();
    assert_eq!(totals_a.frames(), 48_000);
    assert_eq!(
        (totals_a.hash(), totals_a.frames()),
        (totals_b.hash(), totals_b.frames())
    );

    let description = summary.description;
    assert_eq!(description.segments.len(), 3, "trunk + two branches");
    assert!(description.nodes.values().any(|d| d.name == "tee"));
    assert_eq!(description.queues.len(), 2);
    assert!(
        description
            .edges
            .iter()
            .filter(|e| e.queue.is_some())
            .all(|e| e.format.is_some()),
        "branch edges carry the negotiated format"
    );
}

#[test]
fn a_slow_drop_oldest_branch_never_slows_the_others() {
    let mut builder = PipelineBuilder::new(counting(48_000));
    let fast = builder.branch(BranchOptions::new(1_920));
    let slow = builder.branch(BranchOptions {
        capacity: 960,
        policy: BranchPolicy::DropOldest,
        detach_on_failure: false,
    });
    let (fast_sink, fast_frames) = TestSink::new();
    let (mut slow_sink, slow_frames) = TestSink::new();
    slow_sink.delay = Duration::from_millis(5);
    let handle = builder
        .start_branches(vec![
            (fast, Box::new(fast_sink)),
            (slow, Box::new(slow_sink)),
        ])
        .unwrap();
    let start = std::time::Instant::now();
    while total(&fast_frames) < 48_000 {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the fast branch was held back"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // 100 blocks at 5 ms each would take 500 ms if the slow branch set the pace.
    assert!(
        start.elapsed() < Duration::from_millis(400),
        "{:?}",
        start.elapsed()
    );
    handle.blocking().finished().unwrap();
    let dropped: u64 = handle
        .snapshot()
        .queues
        .values()
        .map(|q| q.dropped_items)
        .sum();
    assert!(dropped > 0);
    assert!(total(&slow_frames) < 48_000);
}

#[test]
fn a_detachable_branch_that_fails_is_detached_and_the_rest_finishes() {
    let mut builder = PipelineBuilder::new(counting(48_000)).with_options(PipelineOptions {
        start_paused: true,
        ..PipelineOptions::default()
    });
    let healthy = builder.branch(BranchOptions::new(1_920));
    let broken = builder.branch(BranchOptions {
        detach_on_failure: true,
        ..BranchOptions::new(1_920)
    });
    let (healthy_sink, healthy_frames) = TestSink::new();
    let (mut broken_sink, _) = TestSink::new();
    broken_sink.fail_after = Some(10);
    let handle = builder
        .start_branches(vec![
            (healthy, Box::new(healthy_sink)),
            (broken, Box::new(broken_sink)),
        ])
        .unwrap();
    let mut events = handle.events_from_start();
    handle.resume();
    handle.blocking().finished().unwrap();
    assert_eq!(total(&healthy_frames), 48_000);
    assert_eq!(handle.state(), PipelineState::Finished);
    handle.blocking().stop();
    let events: Vec<PipelineEvent> = std::iter::from_fn(|| events.next_blocking())
        .map(|record| record.event)
        .collect();
    assert!(
        events.iter().any(|event| matches!(
            event,
            PipelineEvent::BranchDetached { message, .. } if message.contains("unplugged")
        )),
        "{events:?}"
    );
}

#[test]
fn a_failing_branch_without_detach_fails_the_pipeline() {
    let mut builder = PipelineBuilder::new(counting(48_000));
    let a = builder.branch(BranchOptions::new(1_920));
    let b = builder.branch(BranchOptions::new(1_920));
    let (a_sink, _) = TestSink::new();
    let (mut b_sink, _) = TestSink::new();
    b_sink.fail_after = Some(3);
    let handle = builder
        .start_branches(vec![(a, Box::new(a_sink)), (b, Box::new(b_sink))])
        .unwrap();
    let error = handle.blocking().finished().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Device);
    handle.blocking().wait_exited();
    assert_eq!(handle.state(), PipelineState::Failed);
}

#[test]
fn seeks_reach_every_branch() {
    let mut builder = PipelineBuilder::new(counting(48_000)).with_options(PipelineOptions {
        start_paused: true,
        ..PipelineOptions::default()
    });
    let a = builder.branch(BranchOptions::new(1_920));
    let b = builder.branch(BranchOptions::new(1_920));
    let (a_sink, a_frames) = TestSink::new();
    let (b_sink, b_frames) = TestSink::new();
    let handle = builder
        .start_branches(vec![(a, Box::new(a_sink)), (b, Box::new(b_sink))])
        .unwrap();
    handle.blocking().seek(Duration::from_millis(750)).unwrap();
    handle.resume();
    handle.blocking().finished().unwrap();
    for frames in [a_frames, b_frames] {
        let frames = frames.lock().unwrap();
        assert!(frames.iter().all(|f| f.0 == Epoch(1)));
        assert_eq!(frames.first().map(|f| f.1), Some(36_000));
        assert_eq!(frames.iter().map(|f| f.2).sum::<usize>(), 12_000);
    }
}

#[test]
fn branching_misuse_is_rejected() {
    let mut builder = PipelineBuilder::new(counting(480));
    builder.branch(BranchOptions::new(960));
    builder.push(Gain::new());
    let error = builder.start(NullSink::new(PortKind::Pcm)).unwrap_err();
    assert!(
        error.message.contains("after the trunk was split"),
        "{error}"
    );

    let mut builder = PipelineBuilder::new(counting(480));
    builder.branch(BranchOptions::new(960));
    assert!(builder.start(NullSink::new(PortKind::Pcm)).is_err());

    let mut builder = PipelineBuilder::new(counting(480));
    let a = builder.branch(BranchOptions::new(960));
    builder.branch(BranchOptions::new(960));
    let error = builder
        .start_branches(vec![(a, Box::new(NullSink::new(PortKind::Pcm)))])
        .unwrap_err();
    assert!(
        error.message.contains("every branch needs a sink"),
        "{error}"
    );
}
