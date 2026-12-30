//! The filters as nodes of a pipeline.

use std::{any::Any, num::NonZeroU32};

use moosicbox_video_filters::{
    CropRect, DeinterlaceRate, Field, FieldMode, FieldOptions, Frame, OverlayColor, OverlayMode,
    ScaleKernel, Scaler, SubtitleBitmap, SubtitlePicture, Threads,
    models::{
        ColorInfo, ColorRange, FieldInfo, FieldOrder, FrameSpec, PixelFormat, Rational, Timestamp,
    },
    nodes::{
        CropNode, DeinterlaceNode, FormatNode, ScaleNode, SubtitleNode, converters, view, view_mut,
    },
    weave,
};
use moosicbox_video_pipeline::{
    Chain, Data, DeviceFrame, ErrorKind, Format, FrameConstraint, FramePool, FrameStreamSpec, Item,
    Negotiated, NodeDescriptor, PooledPlanes, PortKind, Processor, Result, Sink, StreamEvent,
    VideoFrame,
    models::Epoch,
    nodes::{CaptureSink, Captured, MemorySource},
};
use pretty_assertions::assert_eq;
use switchy_thread::sync::Arc;

const NTSC_TICKS: i64 = 3003;

fn spec(format: PixelFormat, width: u32, height: u32) -> FrameSpec {
    FrameSpec::new(format, width, height)
        .unwrap()
        .with_color(ColorInfo::BT709)
}

fn at(ticks: i64) -> Timestamp {
    Timestamp::new(ticks, Rational::MPEG_CLOCK)
}

fn ntsc() -> Rational {
    Rational::new(30_000, 1_001).unwrap()
}

/// Soft bars moving sideways, as they are at instant `t`.
fn scene(spec: FrameSpec, t: usize) -> Frame {
    Frame::from_fn(spec, |c, x, y| {
        let x = if c == 0 { x } else { x * 2 };
        let phase = (x + 7 * t) % 32;
        let bar = if phase < 16 { phase } else { 32 - phase };
        u16::try_from(30 + bar * 10 + y / 4).unwrap()
    })
}

fn pooled(picture: &Frame, pts: i64) -> VideoFrame {
    let mut frame = FramePool::default()
        .frame(*picture.spec(), at(pts))
        .unwrap();
    view_mut(&mut frame)
        .unwrap()
        .copy_from(&picture.as_frame())
        .unwrap();
    frame
}

/// The picture of a captured frame.
fn picture(frame: &VideoFrame) -> Frame {
    let mut picture = Frame::new(*frame.spec());
    picture
        .as_frame_mut()
        .copy_from(&view(frame).unwrap())
        .unwrap();
    picture
}

fn frames(captured: &Captured) -> Vec<VideoFrame> {
    let data = captured.data().into_iter();
    data.map(|data| match data {
        Data::Frame(frame) => frame,
        Data::Packet(_) => panic!("frames only"),
    })
    .collect()
}

fn stream(frame: FrameSpec, frame_rate: Option<Rational>) -> FrameStreamSpec {
    FrameStreamSpec {
        frame,
        frame_rate,
        time_base: Rational::MPEG_CLOCK,
    }
}

fn formats(captured: &Captured) -> Vec<FrameStreamSpec> {
    let events = captured.events().into_iter();
    events
        .filter_map(|event| match event {
            StreamEvent::Format(Format::Frames(stream)) => Some(stream),
            _ => None,
        })
        .collect()
}

/// Runs `input` through `node`.
fn through(
    node: impl Processor,
    stream: FrameStreamSpec,
    input: Vec<VideoFrame>,
) -> Result<Captured> {
    let mut chain = Chain::new(MemorySource::new(stream.into(), input)?);
    chain.push(node);
    let (sink, captured) = CaptureSink::new(PortKind::Frames);
    chain.into_segment(sink)?.run_to_end()?;
    Ok(captured)
}

/// A capture sink that takes only frames satisfying a constraint.
struct Picky(CaptureSink, FrameConstraint);

impl Sink for Picky {
    fn descriptor(&self) -> NodeDescriptor {
        self.0.descriptor()
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        Ok(match input {
            Format::Frames(stream) if !self.1.allows(&stream.frame) => {
                Negotiated::Requires(self.1.clone())
            }
            _ => Negotiated::accept(input),
        })
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        self.0.consume(item)
    }
}

/// Runs a scene through the converters to a sink that requires `constraint`, and gives what
/// arrived with the conversions made.
fn required(from: FrameSpec, constraint: FrameConstraint) -> (VideoFrame, String) {
    let source = MemorySource::new(stream(from, None).into(), [pooled(&scene(from, 0), 90)]);
    let (sink, captured) = CaptureSink::new(PortKind::Frames);
    let summary = Chain::new(source.unwrap())
        .with_converters(converters(Threads::ONE).into())
        .into_segment(Picky(sink, constraint))
        .unwrap()
        .run_to_end()
        .unwrap();
    let steps = summary
        .nodes
        .values()
        .find(|node| node.descriptor.auto)
        .map_or_else(String::new, |node| node.descriptor.config["steps"].clone());
    (frames(&captured).remove(0), steps)
}

#[test]
fn negotiation_converts_between_all_pixel_formats_in_one_step() {
    for from in PixelFormat::ALL {
        for to in PixelFormat::ALL {
            let from = spec(from, 32, 16);
            let (frame, steps) = required(from, FrameConstraint::formats([to]));
            assert_eq!(*frame.spec(), from.with_format(to));
            assert_eq!(frame.pts(), at(90));
            let expected = if from.format == to {
                String::new()
            } else {
                format!("pixel_format -> {to:?} 32x16")
            };
            assert_eq!(steps, expected);
        }
    }
}

#[test]
fn negotiation_scales_then_converts() {
    let from = spec(PixelFormat::Yuv420p, 64, 32);
    let wanted = spec(PixelFormat::Nv12, 32, 16);
    let (frame, steps) = required(from, FrameConstraint::exactly(&wanted));
    assert_eq!(steps, "scale -> Yuv420p 32x16, pixel_format -> Nv12 32x16");

    let mut expected = Frame::new(wanted.with_format(PixelFormat::Yuv420p));
    Scaler::new(from, *expected.spec(), ScaleKernel::Bicubic)
        .unwrap()
        .scale(
            &scene(from, 0).as_frame(),
            &mut expected.as_frame_mut(),
            Threads::ONE,
        )
        .unwrap();
    for component in 0..3 {
        assert_eq!(
            picture(&frame).component(component),
            expected.component(component)
        );
    }
}

#[test]
fn a_dvd_is_scaled_to_square_pixels() {
    let wide = Rational::new(32, 27).unwrap();
    let dvd = FrameSpec::new(PixelFormat::Yuv420p, 720, 480)
        .unwrap()
        .with_sample_aspect(wide);
    let input = || vec![pooled(&scene(dvd, 0), 7)];
    for (height, expected) in [(1080, (854, 480)), (360, (640, 360))] {
        let node = ScaleNode::to_height(NonZeroU32::new(height).unwrap());
        let captured = through(node, stream(dvd, Some(ntsc())), input()).unwrap();
        let format = formats(&captured)[0];
        assert_eq!(format.frame_rate, Some(ntsc()));
        assert_eq!(
            (format.frame.width.get(), format.frame.height.get()),
            expected
        );
        assert_eq!(format.frame.sample_aspect, Rational::ONE);
        assert_eq!(format.frame.color, ColorInfo::NTSC);
        let frame = &frames(&captured)[0];
        assert_eq!((*frame.spec(), frame.pts()), (format.frame, at(7)));
    }
}

#[test]
fn a_frame_that_fits_is_passed_with_its_colours_named() {
    let unnamed = FrameSpec::new(PixelFormat::Yuv420p, 64, 32).unwrap();
    let input = pooled(&scene(unnamed, 0), 0);
    let node = ScaleNode::new(NonZeroU32::new(64), None).with_kernel(ScaleKernel::Lanczos);
    let captured = through(node, stream(unnamed, None), vec![input.clone()]).unwrap();
    let frame = &frames(&captured)[0];
    assert_eq!(frame.spec().color, ColorInfo::NTSC);
    // The same memory, not a copy of it.
    assert_eq!(
        frame.plane(0).unwrap().data.as_ptr(),
        input.plane(0).unwrap().data.as_ptr()
    );
}

#[test]
fn frames_are_converted_to_a_format_and_range() {
    let from = spec(PixelFormat::Yuv420p, 32, 16);
    let node = FormatNode::new(PixelFormat::P010).with_range(ColorRange::Full);
    let white = Frame::from_fn(from, |c, _, _| if c == 0 { 235 } else { 128 });
    let captured = through(node, stream(from, None), vec![pooled(&white, 0)]).unwrap();
    let frame = picture(&frames(&captured)[0]);
    assert_eq!(formats(&captured)[0].frame, *frame.spec());
    assert_eq!(frame.spec().color.range, ColorRange::Full);
    assert_eq!(frame.component(0), [1023; 32 * 16]);
    assert_eq!(frame.component(1), [512; 16 * 8]);
}

#[test]
fn frames_are_cropped_and_a_rectangle_outside_is_refused() {
    let from = spec(PixelFormat::Yuv420p, 32, 16);
    let rect = CropRect {
        x: 4,
        y: 2,
        width: 24,
        height: 12,
    };
    let input = || vec![pooled(&scene(from, 0), 0)];
    let captured = through(CropNode::new(rect), stream(from, None), input()).unwrap();
    let cropped = picture(&frames(&captured)[0]);
    let whole = scene(from, 0).component(0);
    assert_eq!(cropped.component(0)[..24], whole[2 * 32 + 4..][..24]);

    let outside = CropNode::new(CropRect { x: 16, ..rect });
    let error = through(outside, stream(from, None), input()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
}

/// `count` frames of film after 3:2 pulldown, without durations.
fn telecined(from: FrameSpec, count: usize) -> Vec<VideoFrame> {
    let frames = (0..count).map(|n| {
        let film = n / 5 * 4;
        let (first, second) = match n % 5 {
            0 => (film, film),
            1 => (film + 1, film + 1),
            2 => (film + 1, film + 2),
            3 => (film + 2, film + 3),
            _ => (film + 3, film + 3),
        };
        let mut woven = Frame::new(from);
        weave(
            Field::Top,
            &scene(from, first).as_frame(),
            &scene(from, second).as_frame(),
            &mut woven.as_frame_mut(),
            Threads::ONE,
        )
        .unwrap();
        let mut frame = pooled(&woven, i64::try_from(n).unwrap() * NTSC_TICKS);
        frame.set_field(FieldInfo {
            order: FieldOrder::TopFirst,
            repeat_first_field: false,
        });
        frame
    });
    frames.collect()
}

fn telecine_options() -> FieldOptions {
    FieldOptions {
        mode: FieldMode::InverseTelecine,
        trust_flags: false,
        ..FieldOptions::default()
    }
}

#[test]
fn film_comes_out_of_its_pulldown() {
    let from = spec(PixelFormat::Yuv420p, 128, 96);
    // With the frame rate known, and with only the frames' times to go by.
    for rate in [Some(ntsc()), None] {
        let node = DeinterlaceNode::new(telecine_options());
        let captured = through(node, stream(from, rate), telecined(from, 10)).unwrap();
        assert_eq!(
            formats(&captured)[0].frame_rate,
            rate.and(Rational::new(24_000, 1_001))
        );
        let out = frames(&captured);
        assert_eq!(out.len(), 8);
        let mut next = at(0);
        for (n, frame) in out.iter().enumerate() {
            assert!(picture(frame) == scene(from, n), "film frame {n}");
            assert_eq!(frame.field(), FieldInfo::PROGRESSIVE);
            assert_eq!(frame.pts(), next);
            next = next.checked_add(frame.duration().unwrap()).unwrap();
        }
        assert_eq!(next, at(10 * NTSC_TICKS));
        assert_eq!(captured.events().last(), Some(&StreamEvent::EndOfStream));
    }
}

#[test]
fn deinterlacing_can_double_the_frame_rate() {
    let from = spec(PixelFormat::Yuv420p, 128, 96);
    let options = FieldOptions {
        mode: FieldMode::Deinterlace,
        rate: DeinterlaceRate::Field,
        trust_flags: false,
        ..FieldOptions::default()
    };
    let input = telecined(from, 4);
    let node = DeinterlaceNode::new(options);
    let captured = through(node, stream(from, Some(ntsc())), input).unwrap();
    assert_eq!(
        formats(&captured)[0].frame_rate,
        Rational::new(60_000, 1_001)
    );
    let times = frames(&captured);
    let times = times.iter().map(|frame| frame.pts().ticks());
    assert_eq!(
        times.collect::<Vec<_>>(),
        [0, 1501, 3003, 4504, 6006, 7507, 9009, 10510]
    );
}

#[test]
fn a_seek_drops_the_frames_held_for_matching() {
    let from = spec(PixelFormat::Yuv420p, 128, 96);
    let source = MemorySource::new(stream(from, Some(ntsc())).into(), telecined(from, 15));
    let mut chain = Chain::new(source.unwrap());
    chain.push(DeinterlaceNode::new(telecine_options()));
    let (sink, captured) = CaptureSink::new(PortKind::Frames);
    let mut segment = chain.into_segment(sink).unwrap();
    for _ in 0..4 {
        segment.step().unwrap();
    }
    segment.seek(at(10 * NTSC_TICKS)).unwrap();
    segment.run_to_end().unwrap();
    let out = frames(&captured);
    assert_eq!(out.len(), 4);
    for (n, frame) in out.iter().enumerate() {
        assert_eq!(frame.epoch(), Epoch(1));
        assert!(picture(frame) == scene(from, 8 + n), "film frame {n}");
    }
}

fn subtitle(start: i64, forced: bool) -> SubtitlePicture {
    SubtitlePicture {
        start: at(start),
        end: None,
        canvas_width: 32,
        canvas_height: 16,
        bitmaps: vec![SubtitleBitmap {
            x: 8,
            y: 4,
            width: 4,
            height: 4,
            indices: vec![0; 16],
            palette: vec![OverlayColor {
                y: 235,
                u: 128,
                v: 128,
                alpha: 255,
            }],
            forced,
        }],
    }
}

/// The luma in the middle of the subtitle, per frame.
fn subtitle_luma(captured: &Captured) -> Vec<u16> {
    let frames = frames(captured);
    let luma = frames.iter().map(|f| picture(f).component(0)[5 * 32 + 9]);
    luma.collect()
}

#[test]
fn subtitles_are_drawn_without_touching_shared_frames() {
    let from = spec(PixelFormat::Yuv420p, 32, 16);
    let grey = Frame::from_fn(from, |_, _, _| 100);
    let input = (0..4).map(|n| pooled(&grey, n * 10)).collect::<Vec<_>>();
    for (mode, expected) in [
        (OverlayMode::All, [100, 235, 235, 235]),
        (OverlayMode::ForcedOnly, [100, 100, 100, 235]),
    ] {
        let (node, feed) = SubtitleNode::new(mode);
        feed.push(Epoch::INITIAL, subtitle(10, false)).unwrap();
        feed.push(Epoch::INITIAL, subtitle(30, true)).unwrap();
        let captured = through(node, stream(from, None), input.clone()).unwrap();
        assert_eq!(subtitle_luma(&captured), expected);
        assert!(input.iter().all(|frame| picture(frame) == grey));
    }
}

#[test]
fn subtitles_stay_in_their_epoch() {
    let from = spec(PixelFormat::Yuv420p, 32, 16);
    let grey = Frame::from_fn(from, |_, _, _| 100);
    let input = (0..4).map(|n| pooled(&grey, n * 10));
    let source = MemorySource::new(stream(from, None).into(), input).unwrap();
    let mut chain = Chain::new(source);
    let (node, feed) = SubtitleNode::new(OverlayMode::All);
    chain.push(node);
    let (sink, captured) = CaptureSink::new(PortKind::Frames);
    let mut segment = chain.into_segment(sink).unwrap();
    feed.push(Epoch(0), subtitle(0, false)).unwrap();
    // Read after a seek that the frames have not caught up with.
    feed.push(Epoch(1), subtitle(20, false)).unwrap();
    for _ in 0..3 {
        segment.step().unwrap();
    }
    segment.seek(at(10)).unwrap();
    segment.run_to_end().unwrap();
    assert_eq!(subtitle_luma(&captured), [235, 235, 235, 100, 235, 235]);

    let mut wrong = subtitle(0, false);
    wrong.canvas_width = 4;
    assert!(feed.push(Epoch(1), wrong).is_err());
}

/// A frame in "device" memory whose samples are all 80.
#[derive(Debug)]
struct Flat;

impl DeviceFrame for Flat {
    fn backend(&self) -> &'static str {
        "flat"
    }

    fn download(&self, _: &FrameSpec, planes: &mut PooledPlanes) -> Result<()> {
        for plane in planes.planes_mut().into_iter().flatten() {
            plane.data.fill(80);
        }
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn device_frames_are_downloaded() {
    let from = spec(PixelFormat::Nv12, 64, 32);
    let device = VideoFrame::from_device(from, Arc::new(Flat), at(5));
    assert!(view(&device).is_err());

    let scale = ScaleNode::to_height(NonZeroU32::new(16).unwrap());
    let captured = through(scale, stream(from, None), vec![device.clone()]).unwrap();
    let frame = &frames(&captured)[0];
    assert_eq!(picture(frame).component(0), [80; 32 * 16]);
    assert_eq!(frame.pts(), at(5));

    let deinterlace = DeinterlaceNode::new(FieldOptions::default());
    let captured = through(deinterlace, stream(from, None), vec![device]).unwrap();
    assert_eq!(picture(&frames(&captured)[0]).component(2), [80; 32 * 16]);
}
