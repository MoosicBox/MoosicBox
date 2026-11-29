#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(not(feature = "simulator"))]
//! Multi-segment pipelines on real threads (spec/audio-pipeline Phase 3). The same
//! scenarios run deterministically under the simulator in `pipeline_simulated.rs`.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use bytes::Bytes;
use moosicbox_audio_pipeline::{
    AsyncSource, Chain, Data, Emitter, ErrorKind, FormatInfo, Item, Negotiated, PipelineBuilder,
    PipelineError, PipelineOptions, Processor, Pull, Result, Sink, StreamEvent, TapItem,
    TapOptions, TapPoint, TapPolicy,
    models::{
        ByteFormat, ChannelLayout, Epoch, ExecutorKind, Format, NodeDescriptor, PipelineEvent,
        PipelineState, PortKind, SampleFormat, StreamSpec,
    },
    nodes::{ByteCounter, CaptureSink, Gain, Hasher, MemorySource, NullSink},
    segment::{processor_descriptor, sink_descriptor, source_descriptor},
};
use pretty_assertions::assert_eq;

const RATE: u32 = 48_000;

fn spec() -> StreamSpec {
    StreamSpec::new(RATE, ChannelLayout::Stereo, SampleFormat::F32)
}

/// A source whose sample values equal their frame index, so position errors are visible.
fn counting_source(frames: usize, block: usize) -> MemorySource {
    #[allow(clippy::cast_precision_loss)]
    let plane: Vec<f32> = (0..frames).map(|i| i as f32).collect();
    MemorySource::new(spec(), vec![plane.clone(), plane])
        .unwrap()
        .with_block_frames(block)
}

/// (epoch, first position, first sample, frames) for each block a sink received.
type BlockLog = Arc<Mutex<Vec<(Epoch, u64, f32, usize)>>>;

/// Records each data block's epoch, first position, and first sample.
#[derive(Default, Clone)]
struct Recorded {
    blocks: BlockLog,
}

struct RecordingSink {
    recorded: Recorded,
    delay: Duration,
}

impl Sink for RecordingSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("recording_sink", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        if let Item::Data(Data::Pcm(block)) = item {
            if !self.delay.is_zero() {
                std::thread::sleep(self.delay);
            }
            self.recorded.blocks.lock().unwrap().push((
                block.epoch(),
                block.pts().frames(),
                block.plane(0)[0],
                block.frames(),
            ));
        }
        Ok(())
    }
}

fn recording(delay: Duration) -> (RecordingSink, Recorded) {
    let recorded = Recorded::default();
    (
        RecordingSink {
            recorded: recorded.clone(),
            delay,
        },
        recorded,
    )
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn queued_segments_produce_the_same_audio_as_one_segment() {
    let single = {
        let mut chain = Chain::new(counting_source(20_000, 256));
        chain.push(Gain::new());
        let (hasher, totals) = Hasher::new(PortKind::Pcm);
        chain.push(hasher);
        chain
            .into_segment(NullSink::new(PortKind::Pcm))
            .unwrap()
            .run_to_end()
            .unwrap();
        (totals.hash(), totals.frames())
    };

    let mut builder = PipelineBuilder::new(counting_source(20_000, 256));
    builder.queue(1_024);
    builder.push(Gain::new());
    builder.queue(1_024);
    let (hasher, totals) = Hasher::new(PortKind::Pcm);
    builder.push(hasher);
    let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
    let summary = handle.blocking().finished().unwrap();

    assert_eq!((totals.hash(), totals.frames()), single);
    assert_eq!(handle.state(), PipelineState::Finished);
    let description = summary.description;
    assert_eq!(description.segments.len(), 3);
    assert!(
        description
            .segments
            .iter()
            .all(|segment| segment.executor == ExecutorKind::Thread)
    );
    assert_eq!(description.queues.len(), 2);
    assert_eq!(description.edges.len(), 3);
    assert!(
        description
            .edges
            .iter()
            .all(|edge| edge.format == Some(Format::Pcm(spec())))
    );
    assert_eq!(
        description
            .edges
            .iter()
            .filter(|edge| edge.queue.is_some())
            .count(),
        2
    );
}

#[test]
fn a_slow_sink_bounds_queue_memory() {
    let mut builder = PipelineBuilder::new(counting_source(24_000, 480));
    let queue = builder.queue(2_400);
    builder.push(Gain::new());
    let (sink, recorded) = recording(Duration::from_micros(500));
    let handle = builder.start(sink).unwrap();
    handle.blocking().finished().unwrap();

    let stats = handle.snapshot().queues[&queue];
    assert!(stats.producer_waits > 0, "{stats:?}");
    assert!(
        stats.high_watermark < 2_400 + 480,
        "queue grew past its capacity: {stats:?}"
    );
    let frames: usize = recorded.blocks.lock().unwrap().iter().map(|b| b.3).sum();
    assert_eq!(frames, 24_000);
}

/// Fails on its fourth block.
struct Faulty(usize);

impl Processor for Faulty {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("faulty", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        self.0 += 1;
        if self.0 > 3 {
            return Err(PipelineError::new(ErrorKind::Decode, "corrupt block"));
        }
        out.emit(data)
    }
}

#[test]
fn a_failure_in_any_segment_fails_the_pipeline_with_the_node() {
    let mut builder = PipelineBuilder::new(counting_source(100_000, 256));
    builder.queue(1_024);
    let faulty = builder.push(Faulty(0));
    builder.queue(1_024);
    builder.push(Gain::new());
    let mut events = None;
    let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
    events.get_or_insert_with(|| handle.events_from_start());
    let error = handle.blocking().finished().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Decode);
    assert_eq!(error.node, Some(faulty));
    handle.blocking().wait_exited();
    assert_eq!(handle.state(), PipelineState::Failed);
    let snapshot = handle.snapshot();
    assert!(
        snapshot.nodes[&faulty]
            .stats
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("corrupt block"))
    );
    let events: Vec<PipelineEvent> =
        std::iter::from_fn(|| events.as_mut().unwrap().next_blocking())
            .map(|record| record.event)
            .collect();
    assert!(
        events.iter().any(|event| matches!(
            event,
            PipelineEvent::Failed { node: Some(node), .. } if *node == faulty
        )),
        "{events:?}"
    );
}

#[test]
fn starting_paused_prebuffers_and_resume_plays_everything() {
    let mut builder =
        PipelineBuilder::new(counting_source(9_600, 480)).with_options(PipelineOptions {
            start_paused: true,
            ..PipelineOptions::default()
        });
    let queue = builder.queue(2_400);
    builder.push(Gain::new());
    let (sink, recorded) = recording(Duration::ZERO);
    let handle = builder.start(sink).unwrap();

    assert_eq!(handle.state(), PipelineState::Paused);
    wait_until("the queue to fill", || {
        handle.snapshot().queues[&queue].producer_waits > 0
    });
    assert!(recorded.blocks.lock().unwrap().is_empty());

    handle.resume();
    handle.blocking().finished().unwrap();
    let positions: Vec<u64> = recorded
        .blocks
        .lock()
        .unwrap()
        .iter()
        .map(|b| b.1)
        .collect();
    let expected: Vec<u64> = (0..20).map(|i| i * 480).collect();
    assert_eq!(positions, expected);
}

#[test]
fn stopping_wakes_blocked_segments_and_cancels() {
    let mut builder =
        PipelineBuilder::new(counting_source(1_000_000, 480)).with_options(PipelineOptions {
            start_paused: true,
            ..PipelineOptions::default()
        });
    let queue = builder.queue(960);
    builder.push(Gain::new());
    let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
    wait_until("the producer to block", || {
        handle.snapshot().queues[&queue].producer_waits > 0
    });

    handle.blocking().stop();
    assert_eq!(handle.state(), PipelineState::Cancelled);
    assert!(handle.blocking().finished().unwrap_err().is_cancelled());
    assert_eq!(
        handle.blocking().seek(Duration::ZERO).unwrap_err().kind,
        ErrorKind::Closed
    );
}

#[test]
fn seeking_cuts_over_to_the_new_position_and_lingering_pipelines_restart() {
    let mut builder =
        PipelineBuilder::new(counting_source(48_000, 480)).with_options(PipelineOptions {
            start_paused: true,
            linger: true,
            ..PipelineOptions::default()
        });
    builder.queue(4_800);
    builder.push(Gain::new());
    builder.queue(4_800);
    let (sink, recorded) = recording(Duration::ZERO);
    let handle = builder.start(sink).unwrap();

    let landed = handle.blocking().seek(Duration::from_millis(500)).unwrap();
    assert_eq!(landed.frames(), 24_000);
    handle.resume();
    handle.blocking().finished().unwrap();

    {
        let blocks = recorded.blocks.lock().unwrap();
        assert!(
            blocks.iter().all(|b| b.0 == Epoch(1)),
            "stale data reached the sink"
        );
        assert_eq!(blocks.first().map(|b| (b.1, b.2)), Some((24_000, 24_000.0)));
        let frames: usize = blocks.iter().map(|b| b.3).sum();
        assert_eq!(frames, 24_000);
    }
    assert_eq!(handle.state(), PipelineState::Finished);

    // Lingering: seek back and play again.
    recorded.blocks.lock().unwrap().clear();
    handle.blocking().seek(Duration::ZERO).unwrap();
    handle.blocking().finished().unwrap();
    let blocks = recorded.blocks.lock().unwrap();
    assert!(blocks.iter().all(|b| b.0 == Epoch(2)));
    assert_eq!(blocks.first().map(|b| b.1), Some(0));
    assert_eq!(blocks.iter().map(|b| b.3).sum::<usize>(), 48_000);
}

#[test]
fn events_describe_the_lifecycle() {
    let mut builder = PipelineBuilder::new(counting_source(4_800, 480));
    builder.queue(960);
    builder.push(Gain::new());
    let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
    let mut events = handle.events_from_start();
    handle.blocking().finished().unwrap();
    drop(handle);

    let events: Vec<PipelineEvent> = std::iter::from_fn(|| events.next_blocking())
        .map(|record| record.event)
        .collect();
    assert_eq!(
        events.first(),
        Some(&PipelineEvent::StateChanged {
            from: PipelineState::Ready,
            to: PipelineState::Running
        })
    );
    let negotiated = events
        .iter()
        .filter(|event| matches!(event, PipelineEvent::FormatNegotiated { .. }))
        .count();
    assert_eq!(negotiated, 2, "{events:?}");
    let end = events
        .iter()
        .position(|event| *event == PipelineEvent::EndOfStream)
        .expect("end of stream");
    assert!(events[end..].contains(&PipelineEvent::StateChanged {
        from: PipelineState::Running,
        to: PipelineState::Finished
    }));
}

#[test]
fn an_unread_drop_oldest_tap_never_stalls_the_pipeline() {
    let mut builder =
        PipelineBuilder::new(counting_source(48_000, 480)).with_options(PipelineOptions {
            start_paused: true,
            ..PipelineOptions::default()
        });
    builder.queue(960);
    let gain = builder.push(Gain::new());
    let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
    let tap = handle
        .tap(
            TapPoint::After(gain),
            TapOptions {
                capacity: 4,
                policy: TapPolicy::DropOldest,
            },
        )
        .unwrap();
    handle.resume();
    handle.blocking().finished().unwrap();
    assert!(tap.dropped() > 0);
}

#[test]
fn a_blocking_tap_sees_every_frame() {
    let mut builder =
        PipelineBuilder::new(counting_source(48_000, 480)).with_options(PipelineOptions {
            start_paused: true,
            ..PipelineOptions::default()
        });
    builder.queue(960);
    let gain = builder.push(Gain::new());
    let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
    let mut tap = handle
        .tap(
            TapPoint::After(gain),
            TapOptions {
                capacity: 2,
                policy: TapPolicy::Block,
            },
        )
        .unwrap();
    let reader = std::thread::spawn(move || {
        let mut frames = 0;
        let mut next_pts = 0;
        while let Some(item) = tap.next_blocking() {
            if let TapItem::Pcm(block) = item {
                assert_eq!(block.pts().frames(), next_pts);
                assert!((block.plane(1)[0] - next_pts as f32).abs() < f32::EPSILON);
                next_pts += block.frames() as u64;
                frames += block.frames();
                std::thread::sleep(Duration::from_micros(50));
            }
        }
        frames
    });
    handle.resume();
    handle.blocking().finished().unwrap();
    drop(handle);
    assert_eq!(reader.join().unwrap(), 48_000);
}

#[test]
fn dropping_the_last_handle_stops_the_pipeline() {
    let mut builder =
        PipelineBuilder::new(counting_source(1_000_000, 480)).with_options(PipelineOptions {
            start_paused: true,
            ..PipelineOptions::default()
        });
    builder.queue(960);
    builder.push(Gain::new());
    let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
    let mut events = handle.events();
    let clone = handle.clone();
    drop(handle);
    assert_eq!(
        clone.state(),
        PipelineState::Paused,
        "a clone keeps it alive"
    );
    drop(clone);
    let events: Vec<PipelineEvent> = std::iter::from_fn(|| events.next_blocking())
        .map(|record| record.event)
        .collect();
    assert!(events.contains(&PipelineEvent::StateChanged {
        from: PipelineState::Paused,
        to: PipelineState::Cancelled
    }));
}

/// An async byte source that is not ready on every other poll.
struct FlakyBytes {
    chunks: usize,
    emitted: usize,
    ready: bool,
    started: bool,
}

impl AsyncSource for FlakyBytes {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("flaky_bytes", PortKind::Bytes)
    }

    fn poll_start(&mut self, cx: &mut Context<'_>) -> Poll<Result<FormatInfo>> {
        if !self.started {
            self.started = true;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        Poll::Ready(Ok(FormatInfo::new(Format::Bytes(ByteFormat::default()))))
    }

    fn poll_pull(&mut self, cx: &mut Context<'_>, out: &mut Emitter<'_>) -> Poll<Result<Pull>> {
        self.ready = !self.ready;
        if !self.ready {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        if self.emitted == self.chunks {
            return Poll::Ready(Ok(Pull::End));
        }
        let data = Bytes::from(vec![u8::try_from(self.emitted % 256).unwrap(); 100]);
        let offset = self.emitted as u64 * 100;
        self.emitted += 1;
        Poll::Ready(
            out.emit(Data::Bytes(moosicbox_audio_pipeline::ByteChunk {
                data,
                offset,
                epoch: Epoch::INITIAL,
            }))
            .map(|()| Pull::More),
        )
    }
}

#[test]
fn async_sources_feed_thread_segments() {
    let runtime = switchy_async::runtime::Builder::new()
        .flavor(switchy_async::RuntimeFlavor::MultiThread)
        .build()
        .unwrap();
    let (bytes, frames) = runtime.block_on(async {
        let mut builder = PipelineBuilder::new_async(FlakyBytes {
            chunks: 500,
            emitted: 0,
            ready: false,
            started: false,
        });
        builder.queue(1_000);
        let (counter, totals) = ByteCounter::new(PortKind::Bytes);
        builder.push(counter);
        let (sink, captured) = CaptureSink::new(PortKind::Bytes);
        let handle = builder.start(sink).unwrap();
        let summary = handle.finished().await.unwrap();
        assert_eq!(
            summary.description.segments[0].executor,
            ExecutorKind::Async
        );
        let body = captured.take_bytes();
        assert!(
            body.chunks(100)
                .enumerate()
                .all(|(i, chunk)| chunk.iter().all(|b| usize::from(*b) == i % 256))
        );
        (totals.bytes(), body.len())
    });
    assert_eq!((bytes, frames), (50_000, 50_000));
}

#[test]
fn async_segments_need_a_runtime() {
    let builder = PipelineBuilder::new_async(FlakyBytes {
        chunks: 1,
        emitted: 0,
        ready: false,
        started: false,
    });
    let error = builder.start(NullSink::new(PortKind::Bytes)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
}

#[test]
fn processors_see_discontinuities_after_a_seek() {
    struct Watch(Arc<AtomicU64>);
    impl Processor for Watch {
        fn descriptor(&self) -> NodeDescriptor {
            processor_descriptor("watch", PortKind::Pcm, PortKind::Pcm)
        }
        fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
            Ok(Negotiated::accept(input))
        }
        fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
            out.emit(data)
        }
        fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
            if let StreamEvent::Discontinuity { epoch, .. } = event {
                self.0.store(epoch.0, Ordering::SeqCst);
            }
            out.emit_event(event.clone())
        }
    }

    let seen = Arc::new(AtomicU64::new(0));
    let mut builder =
        PipelineBuilder::new(counting_source(48_000, 480)).with_options(PipelineOptions {
            start_paused: true,
            ..PipelineOptions::default()
        });
    builder.queue(960);
    builder.push(Watch(Arc::clone(&seen)));
    let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
    handle.blocking().seek(Duration::from_millis(100)).unwrap();
    handle.resume();
    handle.blocking().finished().unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}
