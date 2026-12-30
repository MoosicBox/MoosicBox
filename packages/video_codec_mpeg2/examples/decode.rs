//! Decodes an MPEG-1/2 video elementary stream, and says how fast.
//!
//! ```sh
//! cargo run --release -p moosicbox_video_codec_mpeg2 --example decode -- in.m2v [out.yuv]
//! ```
//!
//! `THREADS` sets the number of slice threads.

use std::{
    error::Error,
    fs::File,
    io::{BufWriter, Write},
};

use moosicbox_video_codec_mpeg2::{DecoderOptions, ElementaryStreamParser, Mpeg2Decoder};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let input = args
        .next()
        .ok_or("usage: decode <input.m2v> [output.yuv]")?;
    let mut output = args
        .next()
        .map(File::create)
        .transpose()?
        .map(BufWriter::new);

    let mut parser = ElementaryStreamParser::new();
    parser.push(&std::fs::read(input)?, None);
    parser.finish();

    let mut options = DecoderOptions::default();
    if let Ok(threads) = std::env::var("THREADS") {
        options.threads = threads.parse()?;
    }
    let mut decoder = Mpeg2Decoder::with_options(options);
    let mut frames = 0_u32;
    let mut shown = 0.0;
    let started = switchy_time::instant_now();
    loop {
        let unit = parser.next_unit();
        match &unit {
            Some(unit) => {
                if let Err(error) = decoder.send(&unit.data, unit.pts) {
                    eprintln!("{error}");
                }
            }
            None => decoder.flush(),
        }
        while let Some(frame) = decoder.receive() {
            frames += 1;
            shown += frame.duration.as_secs_f64();
            if let Some(output) = &mut output {
                output.write_all(&frame.to_packed())?;
            }
        }
        if unit.is_none() {
            break;
        }
    }
    let elapsed = started.elapsed().as_secs_f64();

    println!("{:?}", decoder.sequence());
    println!("{:?}", decoder.stats());
    println!(
        "{frames} frames in {elapsed:.3} s with {} threads: {:.0} frames/s, {:.1}x real time",
        options.threads,
        f64::from(frames) / elapsed,
        shown / elapsed,
    );
    Ok(())
}
