#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Chains run on the caller's thread: delivery, counters, errors, and seeks.

mod common;

use common::{Each, SinkFn, at, counting, failing_at, frames_of, luma, small, spec, times};
use moosicbox_video_pipeline::{
    Chain, Data, Emitter, ErrorKind, Format, FramePool, NodeDescriptor, PortKind, Pull, Result,
    Source, StreamEvent, VideoFrame,
    models::{Epoch, NodeId, PixelFormat},
    nodes::{CaptureSink, MemorySource, NullSink},
};
use pretty_assertions::assert_eq;

#[test]
fn frames_flow_through_processors_to_the_sink() {
    let mut chain = Chain::new(counting(10));
    let brighter = chain.push(Each(|frame: &mut VideoFrame| {
        for plane in frame.planes_mut().into_iter().flatten().take(1) {
            plane.data.iter_mut().for_each(|sample| *sample += 100);
        }
        Ok(())
    }));
    let (sink, captured) = CaptureSink::new(PortKind::Frames);
    let mut segment = chain.into_segment(sink).unwrap();
    let summary = segment.run_to_end().unwrap();

    let data = captured.data();
    assert_eq!(times(&data), (0..10).collect::<Vec<_>>());
    assert_eq!(
        data.iter().map(luma).collect::<Vec<_>>(),
        (100..110).collect::<Vec<_>>()
    );
    assert_eq!(
        captured.events(),
        [
            StreamEvent::Format(small().into()),
            StreamEvent::EndOfStream
        ]
    );
    let node = &summary.nodes[&brighter];
    assert_eq!((node.stats.items_in, node.stats.items_out), (10, 10));
    assert_eq!(node.output, Some(small().into()));
    assert_eq!(summary.nodes.len(), 3);
    assert!(segment.is_finished());
}

#[test]
fn steady_state_allocates_nothing() {
    let pool = FramePool::default();
    let copies = pool.clone();
    let mut chain = Chain::new(counting(50)).with_pool(pool.clone());
    chain.push(Each(move |frame: &mut VideoFrame| {
        *frame = copies.frame(*frame.spec(), frame.pts())?;
        Ok(())
    }));
    chain
        .into_segment(NullSink::new(PortKind::Frames))
        .unwrap()
        .run_to_end()
        .unwrap();
    assert_eq!((pool.allocations(), pool.reuses()), (1, 49));
}

#[test]
fn errors_name_the_node_they_come_from() {
    let mut chain = Chain::new(counting(10));
    chain.push(Each(|_: &mut VideoFrame| Ok(())));
    let broken = chain.push(failing_at(3, ErrorKind::Filter));
    chain.push(Each(|_: &mut VideoFrame| Ok(())));
    let mut segment = chain.into_segment(NullSink::new(PortKind::Frames)).unwrap();
    let error = segment.run_to_end().unwrap_err();
    assert_eq!((error.kind, error.node), (ErrorKind::Filter, Some(broken)));
    let stats = &segment.snapshot()[&broken].stats;
    assert_eq!((stats.items_in, stats.items_out), (4, 3));
    assert!(stats.last_error.as_ref().unwrap().contains("it broke"));
    assert_eq!(segment.step().unwrap(), Pull::End, "it is over");
}

#[test]
fn a_panicking_node_is_an_error_not_a_crash() {
    let mut chain = Chain::new(counting(3));
    let broken = chain.push(Each(|_: &mut VideoFrame| -> Result<()> {
        panic!("index out of range")
    }));
    let error = chain
        .into_segment(NullSink::new(PortKind::Frames))
        .unwrap()
        .run_to_end()
        .unwrap_err();
    assert_eq!(
        (error.kind, error.node),
        (ErrorKind::Internal, Some(broken))
    );
    assert!(error.message.contains("index out of range"), "{error}");
}

#[test]
fn chains_that_do_not_fit_are_refused() {
    let error = Chain::new(counting(1))
        .into_segment(NullSink::new(PortKind::Packets))
        .unwrap_err();
    assert!(error.message.contains("memory_source outputs"), "{error}");

    let mut chain = Chain::new(counting(1));
    chain.queue(4);
    let error = chain
        .into_segment(NullSink::new(PortKind::Frames))
        .unwrap_err();
    assert!(error.message.contains("Chain::start"), "{error}");
}

#[test]
fn seeking_starts_a_new_epoch_even_after_the_end() {
    let (sink, captured) = CaptureSink::new(PortKind::Frames);
    let mut segment = Chain::new(counting(10)).into_segment(sink).unwrap();
    for _ in 0..3 {
        segment.step().unwrap();
    }
    assert_eq!(segment.seek(at(8)).unwrap(), at(8));
    segment.run_to_end().unwrap();
    segment.seek(at(9)).unwrap();
    segment.run_to_end().unwrap();
    let data: Vec<_> = captured
        .data()
        .iter()
        .map(|data| (data.epoch().0, data.pts().ticks()))
        .collect();
    assert_eq!(data, [(0, 0), (0, 1), (0, 2), (1, 8), (1, 9), (2, 9)]);
    assert_eq!(
        captured.events()[1],
        StreamEvent::Discontinuity {
            epoch: Epoch(1),
            at: Some(at(8))
        }
    );
}

/// Emits what its function does.
struct SourceFn<F>(Format, F);

impl<F: FnMut(&mut Emitter<'_>) -> Result<Pull> + Send + 'static> Source for SourceFn<F> {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::source("source_fn", PortKind::Frames)
    }

    fn start(&mut self) -> Result<Format> {
        Ok(self.0.clone())
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        (self.1)(out)
    }
}

#[test]
fn frames_must_be_as_announced() {
    let wide = frames_of(spec(PixelFormat::Yuv420p, 32, 16));
    let source = SourceFn(small().into(), move |out: &mut Emitter<'_>| {
        let frame = out.pool().black_frame(wide.frame, at(0))?;
        out.emit(frame)?;
        Ok(Pull::End)
    });
    let mut segment = Chain::new(source)
        .into_segment(NullSink::new(PortKind::Frames))
        .unwrap();
    let error = segment.run_to_end().unwrap_err();
    assert_eq!(
        (error.kind, error.node),
        (ErrorKind::Internal, Some(NodeId(0)))
    );
}

#[test]
fn a_format_change_reaches_every_node_and_a_repeated_one_none() {
    let wide = frames_of(spec(PixelFormat::Yuv420p, 32, 16));
    let mut step = 0;
    let source = SourceFn(small().into(), move |out: &mut Emitter<'_>| {
        step += 1;
        let stream = if step < 3 { small() } else { wide };
        out.emit_event(StreamEvent::Format(stream.into()))?;
        let frame = out.pool().black_frame(stream.frame, at(step))?;
        out.emit(frame)?;
        Ok(if step == 4 { Pull::End } else { Pull::More })
    });
    let seen = switchy_thread::sync::Arc::new(switchy_thread::sync::Mutex::new(vec![]));
    let log = seen.clone();
    let mut chain = Chain::new(source);
    chain.push(Each(|_: &mut VideoFrame| Ok(())));
    let sink = SinkFn(move |item: &moosicbox_video_pipeline::Item| {
        log.lock().unwrap().push(match item {
            moosicbox_video_pipeline::Item::Data(Data::Frame(frame)) => {
                frame.spec().width.to_string()
            }
            moosicbox_video_pipeline::Item::Event(StreamEvent::Format(Format::Frames(f))) => {
                format!("format {}", f.frame.width)
            }
            _ => "end".to_string(),
        });
    });
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        ["format 16", "16", "16", "format 32", "32", "32", "end"]
    );
}

#[test]
fn a_source_holds_only_what_it_announces() {
    assert!(MemorySource::new(common::stream().into(), counting_frames()).is_err());
}

fn counting_frames() -> Vec<VideoFrame> {
    vec![
        FramePool::default()
            .black_frame(small().frame, at(0))
            .unwrap(),
    ]
}
