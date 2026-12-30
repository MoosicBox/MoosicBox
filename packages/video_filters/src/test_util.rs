//! Synthetic film and video for the tests.

use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat};

use crate::{
    fields::{Field, weave},
    frame::Frame,
    rows::Threads,
};

pub const WIDTH: u32 = 128;
pub const HEIGHT: u32 = 96;

/// Film frame (or instant) `n`: soft bars that move sideways, over a vertical ramp.
pub fn film(format: PixelFormat, n: usize) -> Frame {
    let step = 1 << (format.bit_depth() - 8);
    let spec = FrameSpec::new(format, WIDTH, HEIGHT).unwrap();
    Frame::from_fn(spec, |c, x, y| {
        let x = if c == 0 { x } else { x * 2 };
        let phase = (x + 7 * n) % 32;
        let bar = if phase < 16 { phase } else { 32 - phase };
        u16::try_from((30 + bar * 10 + y / 4) * step).unwrap()
    })
}

/// A frame with field `first` of `a` and the other field of `b`.
pub fn woven(first: Field, a: &Frame, b: &Frame) -> Frame {
    let mut out = Frame::new(*a.spec());
    weave(
        first,
        &a.as_frame(),
        &b.as_frame(),
        &mut out.as_frame_mut(),
        Threads::ONE,
    )
    .unwrap();
    out
}

/// The film frames whose fields video frame `n` of a 3:2 pulldown shows, first field first:
/// A A, B B, B C, C D, D D.
pub const fn pulldown(n: usize) -> (usize, usize) {
    let film = n / 5 * 4;
    match n % 5 {
        0 => (film, film),
        1 => (film + 1, film + 1),
        2 => (film + 1, film + 2),
        3 => (film + 2, film + 3),
        _ => (film + 3, film + 3),
    }
}

/// Frame `n` of film after 3:2 pulldown.
pub fn telecined(format: PixelFormat, n: usize, first: Field) -> Frame {
    let (a, b) = pulldown(n);
    woven(first, &film(format, a), &film(format, b))
}

/// Frame `n` of true interlaced video of the same scene.
pub fn interlaced(format: PixelFormat, n: usize, first: Field) -> Frame {
    woven(first, &film(format, n * 2), &film(format, n * 2 + 1))
}
