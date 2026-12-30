//! Decoded frames against those of an independent decoder.
//!
//! The streams and references come from two scripts, and tests are skipped where theirs was not
//! run: `packages/video_pipeline/test_fixtures/generate.sh` makes the pipeline's fixtures, and
//! this crate's `test_fixtures/generate.sh` more encoded streams and the ISO conformance
//! streams.

use std::{
    fs,
    path::{Path, PathBuf},
};

use moosicbox_video_codec_mpeg2::{
    DecodedFrame, DecoderOptions, ElementaryStreamParser, Mpeg2Decoder,
};

/// How far a frame may be from its reference. Transforms may round a sample differently within
/// IEEE 1180's limits, and predictions from such samples carry that on.
#[derive(Clone, Copy)]
struct Tolerance {
    /// The largest difference of any sample.
    peak: u8,
    /// The least PSNR of a frame in dB.
    psnr: f64,
}

/// For this crate's references, from ffmpeg's floating-point transform: all but a few samples
/// in ten thousand are equal.
const PRECISE: Tolerance = Tolerance {
    peak: 2,
    psnr: 70.0,
};

/// For the pipeline's references, from ffmpeg's less exact integer transform; the limits its
/// README gives.
const INTEGER: Tolerance = Tolerance {
    peak: 3,
    psnr: 55.0,
};

/// Every stream with a reference in `directory`, sorted.
fn fixtures(directory: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut found = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext == "m2v" || ext == "m1v")
        })
        .map(|path| (path.with_extension("yuv"), path))
        .filter(|(reference, _)| reference.exists())
        .map(|(reference, stream)| (stream, reference))
        .collect::<Vec<_>>();
    found.sort();
    found
}

/// Decodes `stream` frame by frame.
fn decode(stream: &Path) -> impl Iterator<Item = Result<DecodedFrame, String>> {
    let mut parser = ElementaryStreamParser::new();
    let mut error = match fs::read(stream) {
        Ok(data) => {
            parser.push(&data, None);
            None
        }
        Err(error) => Some(error.to_string()),
    };
    parser.finish();
    // Streams are compared side by side, so each uses few threads.
    let mut decoder = Mpeg2Decoder::with_options(DecoderOptions {
        threads: 2,
        ..DecoderOptions::default()
    });
    let mut flushed = false;
    std::iter::from_fn(move || {
        loop {
            if let Some(error) = error.take() {
                return Some(Err(error));
            }
            if let Some(frame) = decoder.receive() {
                return Some(if frame.damaged_macroblocks == 0 {
                    Ok(frame)
                } else {
                    Err("a frame is damaged".into())
                });
            }
            if let Some(unit) = parser.next_unit() {
                error = decoder
                    .send(&unit.data, unit.pts)
                    .err()
                    .map(|error| error.to_string());
            } else if flushed {
                return None;
            } else {
                decoder.flush();
                flushed = true;
            }
        }
    })
}

/// Compares the frames of `stream` with all that `reference` holds, and returns their number.
fn compare(stream: &Path, reference: &Path, tolerance: Tolerance) -> Result<usize, String> {
    let reference = fs::read(reference).map_err(|error| error.to_string())?;
    let mut rest = reference.as_slice();
    let mut frames = decode(stream);
    let mut index = 0;
    while !rest.is_empty() {
        let frame = frames
            .next()
            .ok_or_else(|| format!("only {index} frames"))??
            .to_packed();
        let (want, others) = rest
            .split_at_checked(frame.len())
            .ok_or("the reference has another frame size")?;
        rest = others;
        check(&frame, want, tolerance).map_err(|error| format!("frame {index}: {error}"))?;
        index += 1;
    }
    Ok(index)
}

fn check(frame: &[u8], reference: &[u8], tolerance: Tolerance) -> Result<(), String> {
    let mut peak = 0;
    let mut squares = 0_u64;
    for (&got, &want) in frame.iter().zip(reference) {
        let error = got.abs_diff(want);
        peak = peak.max(error);
        squares += u64::from(error).pow(2);
    }
    #[allow(clippy::cast_precision_loss)] // a statistic
    let mean = squares as f64 / frame.len() as f64;
    let psnr = 10.0 * (255.0 * 255.0 / mean).log10();
    if peak > tolerance.peak || psnr < tolerance.psnr {
        return Err(format!("peak error {peak}, PSNR {psnr:.1} dB"));
    }
    Ok(())
}

/// Checks the pipeline's fixture `name`: its frames, and what `.frames` lists of each.
fn check_pipeline_fixture(name: &str) {
    let generated =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../video_pipeline/test_fixtures/generated");
    if !generated.is_dir() {
        eprintln!("skipped: run packages/video_pipeline/test_fixtures/generate.sh");
        return;
    }
    let stream = generated.join(name).with_extension("m2v");
    let list = fs::read_to_string(stream.with_extension("frames")).unwrap();
    // Index, type, interlaced, top_field_first, repeat_first_field, and the checksum's columns.
    let want = list
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            line.split(' ')
                .skip(1)
                .take(4)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>();
    // Absent with `--no-raw`; the checksums do not help, as transforms round differently.
    let samples = fs::read(stream.with_extension("yuv")).ok();
    if samples.is_none() {
        eprintln!("samples not compared: generated with --no-raw");
    }
    let mut got = Vec::new();
    for (index, frame) in decode(&stream).enumerate() {
        let frame = frame.unwrap();
        assert_eq!(frame.field.is_interlaced(), !frame.progressive_frame);
        got.push(format!(
            "{:?} {} {} {}",
            frame.picture_type,
            u8::from(frame.field.is_interlaced()),
            u8::from(frame.top_field_first),
            u8::from(frame.field.repeat_first_field),
        ));
        if let Some(samples) = &samples {
            let frame = frame.to_packed();
            let want = &samples[index * frame.len()..][..frame.len()];
            assert_eq!(check(&frame, want, INTEGER), Ok(()), "frame {index}");
        }
    }
    assert_eq!(got, want);
}

#[test]
fn soft_telecine() {
    check_pipeline_fixture("mpeg2_480i_ntsc_telecine");
}

#[test]
fn hard_telecine() {
    check_pipeline_fixture("mpeg2_480i_ntsc_telecine_hard");
}

#[test]
fn interlaced_ntsc() {
    check_pipeline_fixture("mpeg2_480i_ntsc_interlaced");
}

#[test]
fn interlaced_pal() {
    check_pipeline_fixture("mpeg2_576i_pal_interlaced");
}

#[test]
fn dual_prime() {
    check_pipeline_fixture("mpeg2_480i_ntsc_dualprime");
}

/// Compares every fourth fixture of this crate from `first` on. The shards are tests of their own so that they
/// run side by side.
fn compare_shard(first: usize) {
    let generated = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/generated");
    let found = fixtures(&generated);
    let mut compared = 0;
    let mut failures = Vec::new();
    for (stream, reference) in found.iter().skip(first).step_by(4) {
        compared += 1;
        if let Err(error) = compare(stream, reference, PRECISE) {
            failures.push(format!("{}: {error}", stream.display()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    if compared == 0 {
        eprintln!("skipped: no fixtures; run test_fixtures/generate.sh");
    } else {
        eprintln!("{compared} streams match");
    }
}

#[test]
fn frames_match_the_references_1_of_4() {
    compare_shard(0);
}

#[test]
fn frames_match_the_references_2_of_4() {
    compare_shard(1);
}

#[test]
fn frames_match_the_references_3_of_4() {
    compare_shard(2);
}

#[test]
fn frames_match_the_references_4_of_4() {
    compare_shard(3);
}
