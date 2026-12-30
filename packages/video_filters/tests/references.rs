//! The filters against the reference outputs of `test_fixtures/generate.sh`. Every test
//! passes without looking when its clips were not generated.

use std::{path::PathBuf, sync::Arc};

use moosicbox_video_filters::{
    ContentDetector, ContentKind, DeinterlaceRate, DetectorOptions, FieldFilter, FieldMode,
    FieldOptions, Frame, FrameMaker, FrameMut, PlaneMut, ScaleKernel, Scaler, Threads,
    TimedPicture, convert,
    models::{ColorInfo, FieldInfo, FieldOrder, FrameSpec, PixelFormat, Rational, Timestamp},
};

const TOP_FIRST: FieldInfo = FieldInfo {
    order: FieldOrder::TopFirst,
    repeat_first_field: false,
};
const NTSC_TICKS: i64 = 3003;

/// The frames of a generated clip, or `None` when there is none.
fn clip(name: &str) -> Option<Vec<Arc<Frame>>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("test_fixtures/generated")
        .join(format!("{name}.y4m"));
    let Ok(bytes) = std::fs::read(&path) else {
        eprintln!("skipped: {} was not generated", path.display());
        return None;
    };
    Some(read_y4m(&bytes))
}

fn line(bytes: &[u8]) -> (&str, &[u8]) {
    let end = bytes.iter().position(|&byte| byte == b'\n').unwrap();
    (
        std::str::from_utf8(&bytes[..end]).unwrap(),
        &bytes[end + 1..],
    )
}

fn read_y4m(bytes: &[u8]) -> Vec<Arc<Frame>> {
    let (header, mut rest) = line(bytes);
    let field = |tag: char| {
        let mut fields = header.split(' ').skip(1);
        fields.find_map(|field| field.strip_prefix(tag)).unwrap()
    };
    let format = match field('C') {
        "444" => PixelFormat::Yuv444p,
        "420p10" => PixelFormat::Yuv420p10,
        other => {
            assert!(other.starts_with("420"), "{other}");
            PixelFormat::Yuv420p
        }
    };
    let size = |tag| field(tag).parse().unwrap();
    let spec = FrameSpec::new(format, size('W'), size('H'))
        .unwrap()
        .with_color(ColorInfo::BT709);
    let mut frames = vec![];
    while !rest.is_empty() {
        let (marker, data) = line(rest);
        assert!(marker.starts_with("FRAME"));
        rest = data;
        let mut frame = Frame::new(spec);
        // Both are tightly packed, so planes copy whole.
        let mut planes = vec![];
        for index in 0..3 {
            let (row, rows) = spec.plane_size(index).unwrap();
            let (plane, after) = rest.split_at((row * rows) as usize);
            planes.push((plane.to_vec(), row as usize));
            rest = after;
        }
        let source = FrameMut::new(
            spec,
            planes.iter_mut().map(|(data, stride)| PlaneMut {
                data,
                stride: *stride,
            }),
        )
        .unwrap();
        frame.as_frame_mut().copy_from(&source.as_frame()).unwrap();
        frames.push(Arc::new(frame));
    }
    frames
}

/// The peak signal-to-noise ratio of a component, in decibels.
fn psnr(a: &Frame, b: &Frame, component: usize) -> f64 {
    assert_eq!(a.spec().format, b.spec().format);
    let (a_samples, b_samples) = (a.component(component), b.component(component));
    assert_eq!(a_samples.len(), b_samples.len());
    let squares = a_samples
        .iter()
        .zip(&b_samples)
        .map(|(&a, &b)| f64::from(a.abs_diff(b)).powi(2))
        .sum::<f64>();
    let count = f64::from(u32::try_from(a_samples.len()).unwrap());
    let peak = f64::from((1_u32 << a.spec().format.bit_depth()) - 1);
    // Identical frames count as 100 dB.
    (10.0 * (peak * peak * count / squares.max(1e-9)).log10()).min(100.0)
}

/// Checks that every frame's luma and chroma reach `floors` decibels.
fn assert_close(what: &str, got: &[Arc<Frame>], expected: &[Arc<Frame>], floors: (f64, f64)) {
    assert_eq!(got.len(), expected.len(), "{what}");
    let worst = |component| {
        let each = got.iter().zip(expected);
        each.map(|(a, b)| psnr(a, b, component))
            .fold(f64::INFINITY, f64::min)
    };
    let (y, u, v) = (worst(0), worst(1), worst(2));
    println!("{what}: at least {y:.1} dB luma, {u:.1} and {v:.1} dB chroma");
    assert!(y >= floors.0, "{what}: luma {y:.1} dB");
    assert!(u.min(v) >= floors.1, "{what}: chroma {u:.1}, {v:.1} dB");
}

fn timed(frames: &[Arc<Frame>], field: FieldInfo) -> Vec<TimedPicture<Arc<Frame>>> {
    let starts = (0_i64..).map(|n| n * NTSC_TICKS);
    let timed = frames
        .iter()
        .zip(starts)
        .map(|(picture, pts)| TimedPicture {
            picture: Arc::clone(picture),
            pts: Timestamp::new(pts, Rational::MPEG_CLOCK),
            ticks: NTSC_TICKS,
            field,
        });
    timed.collect()
}

fn filtered(frames: &[Arc<Frame>], options: FieldOptions) -> Vec<TimedPicture<Arc<Frame>>> {
    let mut filter = FieldFilter::new(options);
    let mut out = vec![];
    for frame in timed(frames, TOP_FIRST) {
        out.extend(filter.push(frame, &mut FrameMaker).unwrap());
    }
    out.extend(filter.finish(&mut FrameMaker).unwrap());
    out
}

fn pictures(frames: Vec<TimedPicture<Arc<Frame>>>) -> Vec<Arc<Frame>> {
    frames.into_iter().map(|frame| frame.picture).collect()
}

#[test]
fn scaling_matches_the_reference() {
    let Some(source) = clip("detail") else { return };
    for (name, kernel) in [
        ("scaled_bicubic", ScaleKernel::Bicubic),
        ("scaled_lanczos", ScaleKernel::Lanczos),
    ] {
        let Some(expected) = clip(name) else { return };
        let scaler = Scaler::new(*source[0].spec(), *expected[0].spec(), kernel).unwrap();
        let got = source.iter().map(|frame| {
            let mut out = Frame::new(*scaler.to());
            scaler
                .scale(
                    &frame.as_frame(),
                    &mut out.as_frame_mut(),
                    Threads::default(),
                )
                .unwrap();
            Arc::new(out)
        });
        // The reference centres chroma between columns; the filter keeps it on the left one.
        assert_close(name, &got.collect::<Vec<_>>(), &expected, (60.0, 42.0));
    }
}

#[test]
fn pixel_formats_match_the_reference() {
    let Some(source) = clip("detail") else { return };
    for (name, floors) in [("ten_bits", (99.0, 99.0)), ("full_chroma", (99.0, 35.0))] {
        let Some(expected) = clip(name) else { return };
        let got = source.iter().map(|frame| {
            let mut out = Frame::new(*expected[0].spec());
            convert(
                &frame.as_frame(),
                &mut out.as_frame_mut(),
                Threads::default(),
            )
            .unwrap();
            Arc::new(out)
        });
        assert_close(name, &got.collect::<Vec<_>>(), &expected, floors);
    }
}

#[test]
fn deinterlacing_matches_the_reference() {
    let (Some(source), Some(expected)) = (clip("interlaced"), clip("bwdif")) else {
        return;
    };
    let options = FieldOptions {
        mode: FieldMode::Deinterlace,
        rate: DeinterlaceRate::Field,
        ..FieldOptions::default()
    };
    let got = pictures(filtered(&source, options));
    assert_eq!(got.len(), expected.len());
    // The reference treats the ends of a stream in its own way.
    let inner = 2..got.len() - 2;
    assert_close(
        "bwdif",
        &got[inner.clone()],
        &expected[inner.clone()],
        (50.0, 45.0),
    );
    if let Some(truth) = clip("instants") {
        assert_close("instants", &got[inner.clone()], &truth[inner], (35.0, 28.0));
    }
}

#[test]
fn film_comes_back_from_its_pulldown() {
    let Some(film) = clip("film") else { return };
    for (name, floors) in [
        ("telecined", (99.0, 99.0)),
        ("telecined_mpeg2", (40.0, 38.0)),
    ] {
        let Some(source) = clip(name) else { return };
        for mode in [FieldMode::InverseTelecine, FieldMode::Auto] {
            let options = FieldOptions {
                mode,
                ..FieldOptions::default()
            };
            let out = filtered(&source, options);
            let end = i64::try_from(source.len()).unwrap() * NTSC_TICKS;
            println!("{name} {mode:?}: {} frames of {}", out.len(), source.len());
            for pair in out.windows(2) {
                assert_eq!(pair[0].pts.ticks() + pair[0].ticks, pair[1].pts.ticks());
                assert!((3753..=3754).contains(&pair[0].ticks), "{:?}", pair[0].pts);
            }
            let last = out.last().unwrap();
            assert_eq!(last.pts.ticks() + last.ticks, end);
            assert_close(name, &pictures(out), &film, floors);
        }
    }
}

#[test]
fn stored_video_is_told_apart() {
    let telecine = ContentKind::Telecine(FieldOrder::TopFirst);
    let interlaced = ContentKind::Interlaced(FieldOrder::TopFirst);
    for (name, expected) in [
        ("film", ContentKind::Progressive),
        ("telecined", telecine),
        ("telecined_mpeg2", telecine),
        ("interlaced", interlaced),
        ("interlaced_mpeg2", interlaced),
    ] {
        let Some(frames) = clip(name) else { return };
        let mut detector = ContentDetector::new(DetectorOptions::default());
        let mut previous: Option<&Arc<Frame>> = None;
        for frame in &frames {
            let before = previous.map(|frame| frame.as_frame());
            detector
                .observe(before.as_ref(), &frame.as_frame(), TOP_FIRST)
                .unwrap();
            previous = Some(frame);
        }
        println!("{name}: {:?}", detector.counts());
        assert_eq!(detector.verdict(), Some(expected), "{name}");
    }
}
