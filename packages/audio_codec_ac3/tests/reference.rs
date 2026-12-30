#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Streams of an independent encoder, decoded and compared with an independent decoder.
//!
//! The streams come from two scripts, and tests are skipped where theirs was not run:
//! `packages/video_pipeline/test_fixtures/generate.sh` and this crate's
//! `test_fixtures/generate.sh`. Every decoder fills bands without bits with noise of its own,
//! so audio is compared by its signal-to-noise ratio.
//!
//! `AC3_FIXTURES` can name another directory of `NAME.ac3` streams with `NAME.f32le`
//! references (decoded without dynamic range control); their ratios are printed.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

use moosicbox_audio_codec_ac3::{Ac3Decoder, Ac3Header, Ac3Options, Downmix};
use moosicbox_audio_pipeline::nodes::{AudioPacketDecoder, DecodedAudio};

/// The least ratio in dB. The noise of two decoders in the same bands is about 50 dB below
/// these streams' tones, and less at low bit rates.
const LEAST: f64 = 30.0;

/// Every `.ac3` file in `directory`, sorted.
fn streams(directory: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension() == Some(OsStr::new("ac3")))
        .collect();
    found.sort();
    found
}

/// Decodes all of `stream`, one plane per channel.
fn decode(stream: &[u8], downmix: Option<Downmix>) -> Vec<Vec<f32>> {
    let mut decoder = Ac3Decoder::new(Ac3Options {
        dynamic_range_control: 0.0,
        downmix,
    });
    let mut planes: Vec<Vec<f32>> = vec![];
    let mut rest = stream;
    while !rest.is_empty() {
        let (packet, after) = rest.split_at(Ac3Header::parse(rest).unwrap().frame_size);
        rest = after;
        let mut audio = DecodedAudio::new();
        decoder.decode(packet, &mut audio).unwrap();
        planes.resize(audio.planes().len(), vec![]);
        for (plane, samples) in planes.iter_mut().zip(audio.planes()) {
            plane.extend_from_slice(samples);
        }
    }
    planes
}

/// The signal-to-noise ratio of `stream`'s worst channel against the reference with
/// `extension`, in dB.
///
/// ffmpeg mixes the two channels of a stereo down-mix into one with 3 dB less attenuation than
/// it takes to never clip, which the standard asks for (clause 6.8.2).
fn compare(stream: &Path, extension: &str, downmix: Option<Downmix>) -> f64 {
    let planes = decode(&fs::read(stream).unwrap(), downmix);
    let reference = fs::read(stream.with_extension(extension)).unwrap();
    let gain = match downmix {
        Some(Downmix::Mono) => std::f32::consts::FRAC_1_SQRT_2,
        _ => 1.0,
    };
    let reference: Vec<f32> = reference
        .as_chunks()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes) * gain)
        .collect();
    let channels = planes.len();
    assert_eq!(
        reference.len(),
        channels * planes[0].len(),
        "{}",
        stream.display()
    );
    let ratio = |(channel, plane): (usize, &Vec<f32>)| {
        let (mut signal, mut noise) = (0.0, 0.0);
        for (sample, frame) in plane.iter().zip(reference.chunks_exact(channels)) {
            signal += f64::from(frame[channel]).powi(2);
            noise += f64::from(frame[channel] - sample).powi(2);
        }
        10.0 * (signal / noise).log10()
    };
    planes
        .iter()
        .enumerate()
        .map(ratio)
        .fold(f64::INFINITY, f64::min)
}

#[test]
fn every_layout_and_rate_matches_an_independent_decoder() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/generated");
    if !directory.exists() {
        eprintln!("skipped: run test_fixtures/generate.sh");
        return;
    }
    let streams = streams(&directory);
    assert!(streams.len() >= 14, "{} streams", streams.len());
    for stream in streams {
        let channels = decode(&fs::read(&stream).unwrap(), None).len();
        let check = |extension, downmix| {
            let ratio = compare(&stream, extension, downmix);
            println!("{} ({extension}): {ratio:.1} dB", stream.display());
            assert!(ratio > LEAST, "{} ({extension}): {ratio}", stream.display());
        };
        check("f32le", None);
        if channels > 2 {
            check("stereo.f32le", Some(Downmix::Stereo));
        }
        if channels > 1 {
            check("mono.f32le", Some(Downmix::Mono));
        }
    }
}

#[test]
fn the_video_pipelines_fixtures_match() {
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../video_pipeline/test_fixtures/generated");
    if !directory.exists() {
        eprintln!("skipped: run packages/video_pipeline/test_fixtures/generate.sh");
        return;
    }
    for name in ["ac3_2_0.ac3", "ac3_5_1.ac3"] {
        let ratio = compare(&directory.join(name), "f32le", None);
        assert!(ratio > LEAST, "{name}: {ratio}");
    }
}

#[test]
fn other_streams_are_measured() {
    let Some(directory) = std::env::var_os("AC3_FIXTURES") else {
        eprintln!("skipped: AC3_FIXTURES names no directory");
        return;
    };
    for stream in streams(Path::new(&directory)) {
        println!(
            "{}: {:.1} dB",
            stream.display(),
            compare(&stream, "f32le", None)
        );
    }
}
