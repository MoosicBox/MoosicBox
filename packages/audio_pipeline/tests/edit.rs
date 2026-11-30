#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Live graph editing (spec/audio-pipeline Phase 4.3).

use std::sync::atomic::{AtomicU64, Ordering};

use moosicbox_audio_pipeline::{
    Chain, Data, EditOptions, Emitter, ErrorKind, FormatConstraint, FormatInfo, Negotiated,
    PipelineBuilder, Processor, Pull, Result, Segment,
    models::{
        ChannelLayout, NodeDescriptor, NodeId, PipelineDescription, PortKind, SampleFormat,
        StreamSpec,
    },
    nodes::{CaptureHandle, CaptureSink, Gain, MemorySource},
    segment::processor_descriptor,
};
use pretty_assertions::assert_eq;
use switchy_thread::sync::Arc;

const RATE: u32 = 48_000;
/// 5 ms at 48 kHz: the default crossfade.
const FADE: usize = 240;

/// Multiplies by a constant at once (so crossfades are exactly measurable).
struct Scale {
    factor: f32,
    removed: Arc<AtomicU64>,
}

impl Scale {
    fn new(factor: f32) -> (Self, Arc<AtomicU64>) {
        let removed = Arc::new(AtomicU64::new(0));
        (
            Self {
                factor,
                removed: Arc::clone(&removed),
            },
            removed,
        )
    }
}

impl Processor for Scale {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("scale", PortKind::Pcm, PortKind::Pcm)
            .with_config("factor", &self.factor)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(mut block) = data else {
            return out.emit(data);
        };
        for sample in block.samples_mut() {
            *sample *= self.factor;
        }
        out.emit(Data::Pcm(block))
    }

    fn on_remove(&mut self) {
        self.removed.fetch_add(1, Ordering::SeqCst);
    }
}

fn ones(frames: usize, block: usize) -> MemorySource {
    MemorySource::new(
        StreamSpec::new(RATE, ChannelLayout::Stereo, SampleFormat::F32),
        vec![vec![1.0; frames], vec![1.0; frames]],
    )
    .unwrap()
    .with_block_frames(block)
}

/// A chain of `ones` → gain → capture, plus the gain's id.
fn segment(frames: usize, block: usize) -> (Segment, NodeId, CaptureHandle) {
    let mut chain = Chain::new(ones(frames, block));
    let gain = chain.push(Gain::new());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    (chain.into_segment(sink).unwrap(), gain, captured)
}

fn left(captured: &CaptureHandle) -> Vec<f32> {
    captured
        .take_interleaved()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|frame| frame[0])
        .collect()
}

fn steps(segment: &mut Segment, count: usize) {
    for _ in 0..count {
        assert_eq!(segment.step().unwrap(), Pull::More);
    }
}

fn run_out(segment: &mut Segment) {
    while segment.step().unwrap() == Pull::More {}
}

/// The description's edges form one path from the source to the sink, in node order.
fn assert_connected(description: &PipelineDescription) {
    let mut edges = description.edges.clone();
    let mut at = NodeId(0);
    let mut visited = vec![at];
    while let Some(index) = edges.iter().position(|edge| edge.from == at) {
        let edge = edges.remove(index);
        at = edge.to;
        visited.push(at);
    }
    assert!(edges.is_empty(), "dangling edges: {edges:?}");
    let real_nodes = description
        .nodes
        .iter()
        .filter(|(_, descriptor)| !descriptor.auto)
        .count();
    assert_eq!(
        visited.len(),
        real_nodes,
        "path {visited:?} vs {description:?}"
    );
}

/// Largest change between consecutive samples.
fn max_step(samples: &[f32]) -> f32 {
    samples
        .windows(2)
        .map(|pair| (pair[0] - pair[1]).abs())
        .fold(0.0, f32::max)
}

#[test]
fn inserting_crossfades_the_new_node_in() {
    let (mut segment, gain, captured) = segment(9_600, 480);
    steps(&mut segment, 4);
    let (scale, _) = Scale::new(0.5);
    let id = segment
        .insert_after(gain, Box::new(scale), EditOptions::default())
        .unwrap();
    run_out(&mut segment);

    let left = left(&captured);
    assert_eq!(left.len(), 9_600, "no frames lost or added");
    assert!(left[..1_920].iter().all(|s| *s == 1.0));
    assert!(left[1_920 + FADE..].iter().all(|s| (*s - 0.5).abs() < 1e-6));
    assert!(max_step(&left) <= 0.5 / FADE as f32 + 1e-6, "clicked");
    let description = segment.describe();
    assert!(description.nodes.contains_key(&id));
    assert_connected(&description);
}

#[test]
fn removing_crossfades_the_node_out_and_calls_on_remove() {
    let mut chain = Chain::new(ones(9_600, 480));
    let (scale, removed) = Scale::new(0.5);
    let scale = chain.push(scale);
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    steps(&mut segment, 4);
    segment.remove(scale, EditOptions::default()).unwrap();
    run_out(&mut segment);

    let left = left(&captured);
    assert_eq!(left.len(), 9_600);
    assert!(left[..1_920].iter().all(|s| (*s - 0.5).abs() < 1e-6));
    assert!(left[1_920 + FADE..].iter().all(|s| *s == 1.0));
    assert!(max_step(&left) <= 0.5 / FADE as f32 + 1e-6, "clicked");
    assert_eq!(removed.load(Ordering::SeqCst), 1);
    let description = segment.describe();
    assert!(!description.nodes.contains_key(&scale));
    assert_connected(&description);
}

#[test]
fn replacing_crossfades_between_old_and_new() {
    let mut chain = Chain::new(ones(9_600, 480));
    let (half, removed) = Scale::new(0.5);
    let half = chain.push(half);
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    steps(&mut segment, 4);
    let (quarter, _) = Scale::new(0.25);
    let quarter = segment
        .replace(half, Box::new(quarter), EditOptions::default())
        .unwrap();
    run_out(&mut segment);

    let left = left(&captured);
    assert!(left[..1_920].iter().all(|s| (*s - 0.5).abs() < 1e-6));
    assert!(
        left[1_920 + FADE..]
            .iter()
            .all(|s| (*s - 0.25).abs() < 1e-6)
    );
    assert!(max_step(&left) <= 0.25 / FADE as f32 + 1e-6, "clicked");
    assert_eq!(
        removed.load(Ordering::SeqCst),
        1,
        "the old node was released"
    );
    let description = segment.describe();
    assert!(description.nodes.contains_key(&quarter));
    assert!(!description.nodes.contains_key(&half));
    assert_connected(&description);
}

#[test]
fn bypassing_and_re_enabling_crossfade_both_ways() {
    let mut chain = Chain::new(ones(14_400, 480));
    let (half, _) = Scale::new(0.5);
    let half = chain.push(half);
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    steps(&mut segment, 4);
    segment.bypass(half, true, EditOptions::default()).unwrap();
    steps(&mut segment, 10);
    segment.bypass(half, false, EditOptions::default()).unwrap();
    run_out(&mut segment);

    let left = left(&captured);
    assert_eq!(left.len(), 14_400);
    assert!(left[..1_920].iter().all(|s| (*s - 0.5).abs() < 1e-6));
    assert!(left[1_920 + FADE..6_720].iter().all(|s| *s == 1.0));
    assert!(left[6_720 + FADE..].iter().all(|s| (*s - 0.5).abs() < 1e-6));
    assert!(max_step(&left) <= 0.5 / FADE as f32 + 1e-6, "clicked");
    assert!(!segment.snapshot()[&half].bypassed);
}

#[test]
fn a_zero_crossfade_switches_at_once() {
    let (mut segment, gain, captured) = segment(4_800, 480);
    steps(&mut segment, 2);
    let (scale, _) = Scale::new(0.5);
    segment
        .insert_after(
            gain,
            Box::new(scale),
            EditOptions {
                crossfade: std::time::Duration::ZERO,
            },
        )
        .unwrap();
    run_out(&mut segment);
    let left = left(&captured);
    assert!(left[..960].iter().all(|s| *s == 1.0));
    assert!(left[960..].iter().all(|s| (*s - 0.5).abs() < 1e-6));
}

/// Rejects everything.
struct Refuser;

impl Processor for Refuser {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("refuser", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, _input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::Requires(FormatConstraint {
            sample_rates: Some(std::collections::BTreeSet::new()),
            channels: None,
        }))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        out.emit(data)
    }
}

#[test]
fn a_failed_insert_rolls_back_and_playback_continues() {
    let (mut segment, gain, captured) = segment(4_800, 480);
    steps(&mut segment, 2);
    let before = segment.describe();
    let error = segment
        .insert_after(gain, Box::new(Refuser), EditOptions::default())
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Negotiation);
    assert_eq!(segment.describe().nodes, before.nodes);
    assert_connected(&segment.describe());
    run_out(&mut segment);
    assert_eq!(left(&captured).len(), 4_800);
}

#[test]
fn edits_reject_invalid_targets() {
    let (mut segment, gain, _) = segment(4_800, 480);
    steps(&mut segment, 1);
    let source = NodeId(0);
    let sink = NodeId(2);
    let (scale, _) = Scale::new(1.0);
    assert!(
        segment
            .insert_before(source, Box::new(scale), EditOptions::default())
            .is_err()
    );
    let (scale, _) = Scale::new(1.0);
    assert!(
        segment
            .insert_after(sink, Box::new(scale), EditOptions::default())
            .is_err()
    );
    assert!(segment.remove(sink, EditOptions::default()).is_err());
    assert!(segment.remove(NodeId(99), EditOptions::default()).is_err());
    assert!(
        segment
            .bypass(source, true, EditOptions::default())
            .is_err()
    );
    segment.remove(gain, EditOptions::default()).unwrap();
}

#[cfg(feature = "resample")]
mod conversion {
    use moosicbox_audio_pipeline::{Item, node::pcm_spec};
    use pretty_assertions::assert_eq;

    use super::*;

    /// Requires 44.1 kHz.
    struct Wants44k;

    impl Processor for Wants44k {
        fn descriptor(&self) -> NodeDescriptor {
            processor_descriptor("wants_44k", PortKind::Pcm, PortKind::Pcm)
        }

        fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
            Ok(if pcm_spec(input)?.sample_rate == 44_100 {
                Negotiated::accept(input)
            } else {
                Negotiated::Requires(FormatConstraint {
                    sample_rates: Some([44_100].into()),
                    channels: None,
                })
            })
        }

        fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
            out.emit(data)
        }
    }

    #[test]
    fn inserting_a_node_that_needs_another_rate_gets_a_converter() {
        let (mut segment, gain, captured) = segment(48_000, 480);
        steps(&mut segment, 10);
        segment
            .insert_after(gain, Box::new(Wants44k), EditOptions::default())
            .unwrap();
        run_out(&mut segment);
        let description = segment.describe();
        assert_eq!(
            description.nodes.values().filter(|d| d.auto).count(),
            1,
            "{:?}",
            description.nodes
        );
        let frames: usize = captured
            .take()
            .iter()
            .filter_map(|item| match item {
                Item::Data(Data::Pcm(block)) => Some(block.frames()),
                _ => None,
            })
            .sum();
        // 4800 frames at 48 kHz, then the rest converted to 44.1 kHz.
        assert_eq!(frames, 4_800 + (43_200 * 44_100 + 24_000) / 48_000);
    }
}

#[test]
fn pipeline_edits_reach_the_segment_running_the_node() {
    let mut builder = PipelineBuilder::new(ones(48_000, 480)).with_options(
        moosicbox_audio_pipeline::PipelineOptions {
            start_paused: true,
            ..Default::default()
        },
    );
    builder.queue(1_920);
    let first = builder.push(Gain::new());
    builder.queue(1_920);
    let last = builder.push(Gain::new());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let handle = builder.start(sink).unwrap();

    let blocking = handle.blocking();
    // Before the first processor of a queue-fed segment, and after the last processor of a
    // segment with an outbound queue: both stay inside their segments.
    let (a, _) = Scale::new(0.5);
    let a = blocking.insert_before(first, a).unwrap();
    let (b, _) = Scale::new(0.5);
    let b = blocking.insert_after(first, b).unwrap();
    let (c, _) = Scale::new(1.0);
    let c = blocking.insert_after(last, c).unwrap();
    blocking.bypass(c, true).unwrap();
    blocking.remove(last).unwrap();
    handle.resume();
    let summary = blocking.finished().unwrap();

    // Blocks a segment processed before its edit arrived keep the old graph (1.0); after
    // the crossfades every block is 0.5 × 0.5.
    let left = left(&captured);
    assert_eq!(left.len(), 48_000, "no frames lost or duplicated");
    assert!(
        left.iter().all(|s| (0.25 - 1e-6..=1.0).contains(s)),
        "out of range"
    );
    assert!(left[24_000..].iter().all(|s| (*s - 0.25).abs() < 1e-6));
    // Both inserts may land on the same block (the segment is interrupted for each while
    // waiting on its paused consumer), overlapping their fades: (1 - t/2)^2 is steepest at
    // its start, one full step per fade length, and still continuous.
    assert!(max_step(&left) <= 1.0 / FADE as f32 + 1e-6, "clicked");
    let description = summary.description;
    assert_connected(&description);
    let segment_of = |node: NodeId| {
        description
            .segments
            .iter()
            .position(|segment| segment.nodes.contains(&node))
    };
    assert_eq!(segment_of(a), segment_of(first));
    assert_eq!(segment_of(b), segment_of(first));
    assert_eq!(segment_of(c), Some(2));
    assert_eq!(
        description
            .edges
            .iter()
            .filter(|e| e.queue.is_some())
            .count(),
        2,
        "the queues are intact"
    );
    assert!(summary.nodes[&c].bypassed);
    assert!(!description.nodes.contains_key(&last));
}

/// A segment blocked on a full queue (its consumer paused) still takes edits: the wait for
/// room is interrupted, the block it holds is kept, and the edit applies at once.
#[cfg(not(feature = "simulator"))]
#[test]
fn a_segment_waiting_for_room_downstream_takes_edits() {
    let mut builder = PipelineBuilder::new(ones(48_000, 480)).with_options(
        moosicbox_audio_pipeline::PipelineOptions {
            start_paused: true,
            ..Default::default()
        },
    );
    builder.queue(1_920);
    let gain = builder.push(Gain::new());
    builder.queue(1_920);
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let handle = builder.start(sink).unwrap();

    // Wait until the middle segment is blocked pushing into the full queue before the
    // paused sink.
    let blocked = || {
        let snapshot = handle.snapshot();
        let queue = snapshot.queues.values().last().unwrap();
        queue.producer_waits > 0 && queue.len >= queue.capacity
    };
    for _ in 0..500 {
        if blocked() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(blocked(), "the middle segment never filled its queue");

    let (scale, _) = Scale::new(0.5);
    let blocking = handle.blocking();
    blocking
        .insert_after(gain, scale)
        .expect("the edit applied while the segment waited for room");
    handle.resume();
    blocking.finished().unwrap();
    let left = left(&captured);
    assert_eq!(
        left.len(),
        48_000,
        "the held block was neither lost nor duplicated"
    );
    assert!(left[24_000..].iter().all(|s| (*s - 0.5).abs() < 1e-6));
}
