#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Converters put in front of nodes that require other frames.

mod common;

use std::num::NonZeroU32;

use common::{at, converters, counting, frames_of, luma, spec, times};
use moosicbox_video_pipeline::{
    Chain, Data, Emitter, ErrorKind, Format, FrameConstraint, FrameStreamSpec, Item, Negotiated,
    NodeDescriptor, PortKind, Processor, Pull, Result, Sink, Source, StreamEvent,
    models::{FrameSpec, PixelFormat, Rational},
    nodes::{CaptureSink, Captured, NullSink},
};
use pretty_assertions::assert_eq;

/// A capture sink that takes only frames satisfying a constraint.
struct Picky(CaptureSink, FrameConstraint);

impl Picky {
    fn new(constraint: FrameConstraint) -> (Self, Captured) {
        let (sink, captured) = CaptureSink::new(PortKind::Frames);
        (Self(sink, constraint), captured)
    }
}

fn require(constraint: &FrameConstraint, input: &Format) -> Negotiated {
    match input {
        Format::Frames(stream) if !constraint.allows(&stream.frame) => {
            Negotiated::Requires(constraint.clone())
        }
        _ => Negotiated::accept(input),
    }
}

impl Sink for Picky {
    fn descriptor(&self) -> NodeDescriptor {
        self.0.descriptor()
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        Ok(require(&self.1, input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        self.0.consume(item)
    }
}

/// A processor that takes only frames satisfying a constraint.
struct PickyProcessor(FrameConstraint);

impl Processor for PickyProcessor {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::processor("picky", PortKind::Frames, PortKind::Frames)
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        Ok(require(&self.0, input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        out.emit(data)
    }
}

fn frame_specs(captured: &Captured) -> Vec<FrameSpec> {
    captured
        .data()
        .iter()
        .map(|data| match data {
            Data::Frame(frame) => *frame.spec(),
            Data::Packet(_) => panic!("frames only"),
        })
        .collect()
}

#[test]
fn a_sink_gets_the_frames_it_requires() {
    let wanted = spec(PixelFormat::Nv12, 8, 8);
    let (sink, captured) = Picky::new(FrameConstraint::exactly(&wanted));
    let mut segment = Chain::new(counting(5))
        .with_converters(converters())
        .into_segment(sink)
        .unwrap();
    let summary = segment.run_to_end().unwrap();

    assert_eq!(frame_specs(&captured), [wanted; 5]);
    let data = captured.data();
    assert_eq!(times(&data), [0, 1, 2, 3, 4], "times are kept");
    assert_eq!(data.iter().map(luma).collect::<Vec<_>>(), [0, 1, 2, 3, 4]);

    let inserted: Vec<_> = summary
        .nodes
        .values()
        .filter(|node| node.descriptor.auto)
        .collect();
    assert_eq!(inserted.len(), 1);
    let node = inserted[0];
    assert_eq!(node.descriptor.config["before"], "1");
    assert_eq!(
        node.descriptor.config["steps"],
        "nearest -> Yuv420p 8x8, layout -> Nv12 8x8"
    );
    assert_eq!((node.stats.items_in, node.stats.items_out), (5, 5));
    assert_eq!(node.output, Some(frames_of(wanted).into()));
}

#[test]
fn a_processor_in_the_middle_gets_them_too() {
    let limit = FrameConstraint {
        max_height: NonZeroU32::new(8),
        ..FrameConstraint::default()
    };
    let mut chain = Chain::new(counting(3)).with_converters(converters());
    chain.push(PickyProcessor(limit));
    let (sink, captured) = CaptureSink::new(PortKind::Frames);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    assert_eq!(
        frame_specs(&captured),
        [spec(PixelFormat::Yuv420p, 8, 8); 3]
    );
}

/// Emits one frame of each spec.
struct Shapes(Vec<FrameSpec>, usize);

fn untimed(frame: FrameSpec) -> FrameStreamSpec {
    FrameStreamSpec {
        frame,
        frame_rate: None,
        time_base: Rational::MILLISECONDS,
    }
}

impl Source for Shapes {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::source("shapes", PortKind::Frames)
    }

    fn start(&mut self) -> Result<Format> {
        Ok(untimed(self.0[0]).into())
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        let Some(shape) = self.0.get(self.1) else {
            return Ok(Pull::End);
        };
        self.1 += 1;
        out.emit_event(StreamEvent::Format(untimed(*shape).into()))?;
        let frame = out.pool().black_frame(*shape, at(0))?;
        out.emit(frame)?;
        Ok(Pull::More)
    }
}

#[test]
fn converters_come_and_go_with_the_format() {
    let wanted = spec(PixelFormat::Yuv420p, 16, 16);
    let source = Shapes(
        vec![
            wanted,
            spec(PixelFormat::Yuv420p, 32, 32),
            spec(PixelFormat::Nv12, 16, 16),
            wanted,
        ],
        0,
    );
    let (sink, captured) = Picky::new(FrameConstraint::exactly(&wanted));
    let mut segment = Chain::new(source)
        .with_converters(converters())
        .into_segment(sink)
        .unwrap();
    let mut inserted = vec![];
    while segment.step().unwrap() == Pull::More {
        let nodes = segment.snapshot();
        inserted.push(nodes.values().filter(|node| node.descriptor.auto).count());
    }
    assert_eq!(inserted, [0, 1, 1, 0]);
    assert_eq!(frame_specs(&captured), [wanted; 4]);
}

#[test]
fn a_requirement_nothing_can_meet_is_an_error() {
    let wanted = spec(PixelFormat::Yuv444p, 16, 16);
    let mut chain = Chain::new(counting(1)).with_converters(converters());
    let picky = chain.push(PickyProcessor(FrameConstraint::exactly(&wanted)));
    let error = chain
        .into_segment(NullSink::new(PortKind::Frames))
        .unwrap()
        .run_to_end()
        .unwrap_err();
    assert_eq!(
        (error.kind, error.node),
        (ErrorKind::Negotiation, Some(picky))
    );
    assert!(error.message.contains("no converters"), "{error}");

    let (sink, _) = Picky::new(FrameConstraint::formats([]));
    let error = Chain::new(counting(1))
        .into_segment(sink)
        .unwrap()
        .run_to_end()
        .unwrap_err();
    assert!(error.message.contains("no pixel format"), "{error}");
}

/// Never satisfied, whatever it is given.
struct Stubborn;

impl Sink for Stubborn {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::sink("stubborn", PortKind::Frames)
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        let Format::Frames(stream) = input else {
            panic!("frames only");
        };
        let other = if stream.frame.format == PixelFormat::Nv12 {
            PixelFormat::Yuv420p
        } else {
            PixelFormat::Nv12
        };
        Ok(Negotiated::Requires(FrameConstraint::formats([other])))
    }

    fn consume(&mut self, _: Item) -> Result<()> {
        Ok(())
    }
}

#[test]
fn a_node_that_is_never_satisfied_does_not_loop() {
    let error = Chain::new(counting(1))
        .with_converters(converters())
        .into_segment(Stubborn)
        .unwrap()
        .run_to_end()
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Negotiation);
    assert!(error.message.contains("converted to Nv12"), "{error}");
}
