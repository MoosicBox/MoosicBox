#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Single-segment runtime behavior (spec/audio-pipeline Phase 2).

use std::{
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::Duration,
};

use moosicbox_audio_pipeline::{
    Chain, Data, Emitter, ErrorKind, FormatConstraint, FormatInfo, Item, Negotiated, PipelineError,
    Processor, Pull, Result, SeekTarget, Source, StreamEvent, TapView,
    models::{
        ByteFormat, ChannelLayout, Format, MediaPos, NodeDescriptor, NodeId, PortKind,
        SampleFormat, StreamSpec,
    },
    node::pcm_spec,
    nodes::{
        ByteCounter, CaptureSink, Gain, Hasher, MemoryByteSource, MemorySource, NullSink, Signal,
        ToneSource,
    },
    segment::processor_descriptor,
};
use pretty_assertions::assert_eq;

fn spec(rate: u32) -> StreamSpec {
    StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::S16)
}

fn ramp_source(frames: usize, block_frames: usize) -> MemorySource {
    #[allow(clippy::cast_precision_loss)]
    let left: Vec<f32> = (0..frames).map(|i| i as f32 / frames as f32).collect();
    let right: Vec<f32> = left.iter().map(|x| -x).collect();
    MemorySource::new(spec(44_100), vec![left, right])
        .unwrap()
        .with_block_frames(block_frames)
}

/// Logs what it sees, then forwards it.
struct Recorder {
    name: &'static str,
    log: Arc<Mutex<Vec<String>>>,
}

impl Processor for Recorder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor(self.name, PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:format", self.name));
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:data:{}", self.name, data.frames()));
        out.emit(data)
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        let name = match event {
            StreamEvent::Track(_) => "track",
            StreamEvent::Discontinuity { .. } => "discontinuity",
            StreamEvent::EndOfStream => "eos",
            StreamEvent::Retract { .. } => "retract",
            StreamEvent::Format(_) => "format-event",
        };
        self.log
            .lock()
            .unwrap()
            .push(format!("{}:{name}", self.name));
        out.emit_event(event.clone())
    }
}

#[test]
fn events_and_data_reach_every_node_in_order() {
    let log = Arc::new(Mutex::new(vec![]));
    let mut chain = Chain::new(ramp_source(10, 4));
    for name in ["a", "b"] {
        chain.push(Recorder {
            name,
            log: Arc::clone(&log),
        });
    }
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();

    let log = log.lock().unwrap().clone();
    assert_eq!(
        log,
        [
            "a:format", "b:format", "a:track", "b:track", "a:data:4", "b:data:4", "a:data:4",
            "b:data:4", "a:data:2", "b:data:2", "a:eos", "b:eos",
        ]
    );
    let kinds: Vec<&str> = captured
        .take()
        .iter()
        .map(|item| match item {
            Item::Event(StreamEvent::Format(_)) => "format",
            Item::Event(StreamEvent::Track(_)) => "track",
            Item::Event(StreamEvent::EndOfStream) => "eos",
            Item::Event(StreamEvent::Retract { .. }) => "retract",
            Item::Event(StreamEvent::Discontinuity { .. }) => "discontinuity",
            Item::Data(_) => "data",
        })
        .collect();
    assert_eq!(kinds, ["format", "track", "data", "data", "data", "eos"]);
}

#[test]
fn samples_pass_through_unchanged_with_positions() {
    let mut chain = Chain::new(ramp_source(10, 4));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.push(Gain::new());
    chain.into_segment(sink).unwrap().run_to_end().unwrap();

    let mut positions = vec![];
    let mut left = vec![];
    for item in captured.take() {
        if let Item::Data(Data::Pcm(block)) = item {
            positions.push(block.pts().frames());
            left.extend_from_slice(block.plane(0));
        }
    }
    assert_eq!(positions, [0, 4, 8]);
    #[allow(clippy::cast_precision_loss)]
    let expected: Vec<f32> = (0..10).map(|i| i as f32 / 10.0).collect();
    assert_eq!(left, expected);
}

/// Requires 48 kHz input.
struct Picky;

impl Processor for Picky {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("picky", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        // Accepts only a rate nothing can convert to: no rate is allowed at all.
        Ok(if spec.sample_rate == 48_000 {
            Negotiated::accept(input)
        } else {
            Negotiated::Requires(FormatConstraint {
                sample_rates: Some(std::collections::BTreeSet::new()),
                channels: None,
            })
        })
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        out.emit(data)
    }
}

#[test]
fn unsatisfiable_format_requirements_name_the_node() {
    let mut chain = Chain::new(ramp_source(10, 4));
    chain.push(Gain::new());
    let picky = chain.push(Picky);
    let error = chain
        .into_segment(NullSink::new(PortKind::Pcm))
        .unwrap()
        .run_to_end()
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Negotiation);
    assert_eq!(error.node, Some(picky));
    assert!(error.message.contains("picky"), "{error}");
}

/// Fails or panics on its `n`th data item.
struct Faulty {
    after: usize,
    seen: usize,
    panic: bool,
}

impl Processor for Faulty {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("faulty", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        self.seen += 1;
        if self.seen > self.after {
            assert!(!self.panic, "faulty node exploded");
            return Err(PipelineError::new(ErrorKind::Decode, "bad data"));
        }
        out.emit(data)
    }
}

#[test]
fn downstream_errors_are_attributed_to_the_failing_node_not_the_emitter() {
    let mut chain = Chain::new(ramp_source(100, 10));
    chain.push(Gain::new());
    let faulty = chain.push(Faulty {
        after: 3,
        seen: 0,
        panic: false,
    });
    chain.push(Gain::new());
    let mut segment = chain.into_segment(NullSink::new(PortKind::Pcm)).unwrap();
    let error = segment.run_to_end().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Decode);
    assert_eq!(error.node, Some(faulty));
    let snapshot = segment.snapshot();
    assert_eq!(snapshot[&faulty].stats.items_in, 4);
    assert!(
        snapshot[&faulty]
            .stats
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("bad data"))
    );
    assert!(segment.is_finished(), "a failed segment does not run again");
    assert_eq!(segment.step().unwrap(), Pull::End);
}

#[test]
fn a_panicking_node_fails_the_segment_with_its_id() {
    let mut chain = Chain::new(ramp_source(100, 10));
    let faulty = chain.push(Faulty {
        after: 2,
        seen: 0,
        panic: true,
    });
    chain.push(Gain::new());
    let error = chain
        .into_segment(NullSink::new(PortKind::Pcm))
        .unwrap()
        .run_to_end()
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Internal);
    assert_eq!(error.node, Some(faulty));
    assert!(error.message.contains("faulty node exploded"), "{error}");
}

#[test]
fn miswired_chains_are_rejected_at_build_time() {
    let mut chain = Chain::new(MemoryByteSource::new(
        bytes::Bytes::from_static(b"abc"),
        ByteFormat::default(),
    ));
    chain.push(Gain::new());
    let error = chain
        .into_segment(NullSink::new(PortKind::Pcm))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Internal);
    assert!(error.message.contains("outputs Bytes"), "{error}");
}

#[test]
fn inline_taps_see_every_item_on_their_edge() {
    let mut chain = Chain::new(ramp_source(10, 4));
    let gain = chain.push(Gain::new());
    let seen = Arc::new(Mutex::new(vec![]));
    let tap_seen = Arc::clone(&seen);
    chain
        .tap_after(gain, move |view| {
            tap_seen.lock().unwrap().push(match view {
                TapView::Data(data) => format!("data:{}", data.frames()),
                TapView::Event(StreamEvent::Format(_)) => "format".to_string(),
                TapView::Event(StreamEvent::Track(_)) => "track".to_string(),
                TapView::Event(StreamEvent::EndOfStream) => "eos".to_string(),
                TapView::Event(StreamEvent::Retract { .. }) => "retract".to_string(),
                TapView::Event(StreamEvent::Discontinuity { .. }) => "discontinuity".to_string(),
            });
        })
        .unwrap();
    assert!(chain.tap_after(NodeId(99), |_| {}).is_err());
    chain
        .into_segment(NullSink::new(PortKind::Pcm))
        .unwrap()
        .run_to_end()
        .unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        ["format", "track", "data:4", "data:4", "data:2", "eos"]
    );
}

#[test]
fn stats_and_description_reflect_the_run() {
    let mut chain = Chain::new(ramp_source(10, 4));
    let gain = chain.push(Gain::new());
    let mut segment = chain.into_segment(NullSink::new(PortKind::Pcm)).unwrap();
    let summary = segment.run_to_end().unwrap();

    let source = &summary.nodes[&NodeId(0)].stats;
    assert_eq!((source.items_out, source.frames_out), (3, 10));
    let gain_stats = &summary.nodes[&gain].stats;
    assert_eq!(
        (
            gain_stats.items_in,
            gain_stats.items_out,
            gain_stats.frames_out
        ),
        (3, 3, 10)
    );
    let sink = &summary.nodes[&NodeId(2)].stats;
    assert_eq!((sink.items_in, sink.frames_in), (3, 10));

    let description = summary.description;
    assert_eq!(description.nodes.len(), 3);
    assert_eq!(description.edges.len(), 2);
    for edge in &description.edges {
        assert_eq!(edge.format, Some(Format::Pcm(spec(44_100))));
    }
    assert_eq!(description.segments[0].nodes, [NodeId(0), gain, NodeId(2)]);
}

#[test]
fn steady_state_processing_reuses_pooled_blocks() {
    let source = ToneSource::new(
        spec(48_000),
        Signal::Sine {
            frequency: 440.0,
            amplitude: 0.5,
        },
        48_000 * 10,
    )
    .unwrap();
    let mut chain = Chain::new(source);
    chain.push(Gain::new());
    let mut segment = chain.into_segment(NullSink::new(PortKind::Pcm)).unwrap();
    segment.run_to_end().unwrap();
    // 469 blocks flow through; each is dropped by the sink before the next is taken.
    assert_eq!(segment.pool().allocations(), 1);
    assert!(segment.pool().reuses() >= 468);
}

#[test]
fn gain_changes_ramp_continuously_across_blocks() {
    let frames = 48_000;
    let source = MemorySource::new(spec(48_000), vec![vec![1.0; frames], vec![1.0; frames]])
        .unwrap()
        .with_block_frames(64);
    let mut chain = Chain::new(source);
    let gain = Gain::new();
    let volume = gain.volume();
    chain.push(gain);
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    volume.set(0.0);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();

    let left: Vec<f32> = captured
        .take_interleaved()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|frame| frame[0])
        .collect();
    // 10 ms at 48 kHz = 480 frames, spanning 8 blocks of 64.
    let max_step = 1.0 / 480.0 + 1e-6;
    for pair in left.windows(2) {
        assert!((pair[0] - pair[1]).abs() <= max_step, "{pair:?}");
    }
    assert!((left[0] - (1.0 - 1.0 / 480.0)).abs() < 1e-6);
    assert!(left[479].abs() < 1e-6);
    assert!(left[480..].iter().all(|x| *x == 0.0));
}

#[test]
fn hashes_do_not_depend_on_block_size() {
    let hash = |block_frames| {
        let mut chain = Chain::new(ramp_source(1000, block_frames));
        let (hasher, totals) = Hasher::new(PortKind::Pcm);
        chain.push(hasher);
        chain
            .into_segment(NullSink::new(PortKind::Pcm))
            .unwrap()
            .run_to_end()
            .unwrap();
        (totals.hash(), totals.frames())
    };
    assert_eq!(hash(7), hash(1000));
    assert_eq!(hash(1).1, 1000);
}

#[test]
fn byte_sources_stream_and_count() {
    let data = bytes::Bytes::from((0..=255u8).collect::<Vec<_>>());
    let source = MemoryByteSource::new(data.clone(), ByteFormat::default()).with_chunk_len(100);
    let mut chain = Chain::new(source);
    let (counter, totals) = ByteCounter::new(PortKind::Bytes);
    chain.push(counter);
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    assert_eq!((totals.bytes(), totals.items()), (256, 3));
    assert_eq!(captured.take_bytes(), data.to_vec());
}

#[test]
fn memory_sources_seek_by_time_and_position() {
    let rate = NonZeroU32::new(44_100).unwrap();
    let mut source = ramp_source(44_100, 1024);
    assert_eq!(
        source
            .seek(SeekTarget::Time(Duration::from_millis(500)))
            .unwrap(),
        MediaPos::new(22_050, rate)
    );
    let at_48k = MediaPos::new(24_000, NonZeroU32::new(48_000).unwrap());
    assert_eq!(
        source.seek(SeekTarget::Position(at_48k)).unwrap(),
        MediaPos::new(22_050, rate)
    );
    assert!(source.seek(SeekTarget::Byte(0)).is_err());

    let mut chain = Chain::new(source);
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.push(Gain::new());
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let first = captured.take().into_iter().find_map(|item| match item {
        Item::Data(Data::Pcm(block)) => Some(block),
        _ => None,
    });
    let first = first.unwrap();
    assert_eq!(first.pts(), MediaPos::new(22_050, rate));
    // Epochs belong to the pipeline, not the source: a standalone segment stays at the
    // initial epoch whatever the source did.
    assert_eq!(
        first.epoch(),
        moosicbox_audio_pipeline::models::Epoch::INITIAL
    );
}

/// Emits two items per input (fan-out within a node).
struct Splitter;

impl Processor for Splitter {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("splitter", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Pcm(block) = data else {
            return out.emit(data);
        };
        let half = block.frames() / 2;
        let mut head = out.pool().block(*block.spec(), half, block.pts());
        for (channel, plane) in head.planes_mut().enumerate() {
            plane.copy_from_slice(&block.plane(channel)[..half]);
        }
        let mut tail = block;
        tail.trim_start(half);
        out.emit(Data::Pcm(head))?;
        out.emit(Data::Pcm(tail))
    }
}

#[test]
fn nodes_may_emit_several_items_per_input() {
    let mut chain = Chain::new(ramp_source(8, 8));
    chain.push(Splitter);
    let (counter, totals) = ByteCounter::new(PortKind::Pcm);
    chain.push(counter);
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    assert_eq!((totals.items(), totals.frames()), (2, 8));
    let left: Vec<f32> = captured
        .take_interleaved()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|f| f[0])
        .collect();
    #[allow(clippy::cast_precision_loss)]
    let expected: Vec<f32> = (0..8).map(|i| i as f32 / 8.0).collect();
    assert_eq!(left, expected);
}

/// Spends a fixed real time per item.
#[cfg(not(feature = "simulator"))]
struct Slow(Duration, Arc<std::sync::atomic::AtomicU64>);

#[cfg(not(feature = "simulator"))]
impl Processor for Slow {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("slow", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        std::thread::sleep(self.0);
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        out.emit(data)
    }
}

// Measures real elapsed time; the simulator's clock only moves when the scheduler moves it.
#[cfg(not(feature = "simulator"))]
#[test]
fn busy_time_excludes_downstream_work() {
    // One step in 16 is timed and weighted, so busy time is an estimate over many blocks.
    let mut chain = Chain::new(ramp_source(320, 10));
    let calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let fast = chain.push(Gain::new());
    let slow = chain.push(Slow(Duration::from_millis(1), Arc::clone(&calls)));
    let summary = chain
        .into_segment(NullSink::new(PortKind::Pcm))
        .unwrap()
        .run_to_end()
        .unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 32);
    let slow_busy = summary.nodes[&slow].stats.busy_nanos;
    let fast_busy = summary.nodes[&fast].stats.busy_nanos;
    // 32 blocks of at least 1 ms; the samples stand for every block.
    assert!(slow_busy >= 16_000_000, "{slow_busy}");
    assert!(
        fast_busy < 5_000_000,
        "gain was billed for the slow node's time: {fast_busy}"
    );
}
