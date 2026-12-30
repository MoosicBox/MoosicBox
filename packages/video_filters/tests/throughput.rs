//! How fast the filters are. Run with
//! `cargo test --release -p moosicbox_video_filters --test throughput -- --ignored --nocapture`.

use std::time::Instant as Clock;

use moosicbox_video_filters::{
    Field, FieldWindow, Frame, Instant, ScaleKernel, Scaler, Threads, combing, convert,
    deinterlace,
    models::{ColorInfo, FrameSpec, PixelFormat},
};

const ROUNDS: u32 = 60;

fn noise(spec: FrameSpec, seed: usize) -> Frame {
    Frame::from_fn(spec, |c, x, y| {
        u16::try_from(((x + seed) * 31 + y * 17 + x * y / 9 + c * 40) % 256).unwrap()
    })
}

fn report(what: &str, mut work: impl FnMut(Threads)) {
    for (name, threads) in [("one thread", Threads::ONE), ("all", Threads::available())] {
        let start = Clock::now();
        for _ in 0..ROUNDS {
            work(threads);
        }
        let rate = f64::from(ROUNDS) / start.elapsed().as_secs_f64();
        println!("{what:32} {name:10} {rate:8.0} frames/s");
    }
}

#[test]
#[ignore = "a measurement, not a check"]
fn throughput() {
    for (width, height) in [(720, 480), (1920, 1080)] {
        let spec = FrameSpec::new(PixelFormat::Yuv420p, width, height)
            .unwrap()
            .with_color(ColorInfo::BT709);
        let [a, b, c] = [0, 5, 10].map(|seed| noise(spec, seed));

        let mut upload = Frame::new(spec.with_format(PixelFormat::Nv12));
        report(&format!("{height} to NV12"), |threads| {
            convert(&b.as_frame(), &mut upload.as_frame_mut(), threads).unwrap();
        });

        let to = FrameSpec::new(PixelFormat::Yuv420p, 640, 360).unwrap();
        for kernel in [ScaleKernel::Bicubic, ScaleKernel::Lanczos] {
            let scaler = Scaler::new(spec, to, kernel).unwrap();
            let mut out = Frame::new(to);
            report(&format!("{height} to 360, {kernel:?}"), |threads| {
                scaler
                    .scale(&b.as_frame(), &mut out.as_frame_mut(), threads)
                    .unwrap();
            });
        }

        let window = FieldWindow {
            previous: Some(a.as_frame()),
            current: b.as_frame(),
            next: Some(c.as_frame()),
        };
        let mut out = Frame::new(spec);
        report(&format!("{height} deinterlace"), |threads| {
            let out = &mut out.as_frame_mut();
            deinterlace(&window, Field::Top, Instant::First, out, threads).unwrap();
        });
        report(&format!("{height} combing"), |threads| {
            combing(Field::Top, &a.as_frame(), &b.as_frame(), threads).unwrap();
        });
    }
}
