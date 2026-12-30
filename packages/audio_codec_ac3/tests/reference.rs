#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Streams of an independent encoder, decoded and compared with an independent decoder.
//!
//! The streams come from two scripts, and tests are skipped where theirs was not run:
//! `packages/video_pipeline/test_fixtures/generate.sh` and this crate's
//! `test_fixtures/generate.sh`. Every decoder fills bands without bits with noise of its own,
//! so audio is compared by its signal-to-noise ratio. Commercial encoders leave much more to
//! that noise, and to spectral extension, which adds its own; [`FATE`] says how much.
//!
//! `AC3_FIXTURES` can name another directory of `NAME.ac3` or `NAME.eac3` streams with `NAME.f32le`
//! references (decoded without dynamic range control); their ratios are printed.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

use moosicbox_audio_codec_ac3::{Ac3Decoder, Ac3Header, Ac3Options, Downmix, Substream};
use moosicbox_audio_pipeline::nodes::{AudioPacketDecoder, DecodedAudio};

/// The least ratio in dB where bands without bits are noise. The difference is as large as two
/// independent noises, to 0.6 dB: 33 dB below the tones at the lowest rates.
const LEAST: f64 = 32.0;

/// The least ratio in dB at rates that give every band bits, which leaves both decoders' single
/// precision.
const LEAST_WITHOUT_NOISE: f64 = 100.0;

/// The same after a down-mix: the standard gives the levels with three digits, like 0.707, and
/// the other decoder has them exact.
const LEAST_MIXED_WITHOUT_NOISE: f64 = 80.0;

/// The E-AC-3 streams of FFmpeg's FATE suite: channels, and the least ratio in dB over all of
/// them together, which is the measured one rounded down. All of it is noise: without this
/// decoder's own, the difference falls to the other's. That one's noise is 5 dB louder with a
/// hybrid transform, and there also where the stream asks for none. The last but one is at
/// -100 dB of full scale, so noise is most of it.
const FATE: [(&str, usize, f64); 6] = [
    ("coupling_aht", 6, 62.0),
    ("csi_miami_5.1_256_spx_small", 6, 31.0),
    ("csi_miami_stereo_128_spx_small", 2, 34.0),
    ("matrix2_commentary1_stereo_192_small", 2, 41.0),
    ("serenity_english_5.1_1536_small", 6, 13.0),
    ("the_great_wall_7.1", 8, 46.0),
];

/// Every `.ac3` and `.eac3` file in `directory`, sorted.
fn streams(directory: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let extension = path.extension();
            [Some(OsStr::new("ac3")), Some(OsStr::new("eac3"))].contains(&extension)
        })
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
        // A syncframe, with all that depend on it.
        let mut size = 0;
        while let Some(next) = rest.get(size..).filter(|next| !next.is_empty()) {
            let header = Ac3Header::parse(next).unwrap();
            if size > 0 && matches!(header.substream, Substream::Independent(_)) {
                break;
            }
            size += header.frame_size;
        }
        let (packet, after) = rest.split_at(size);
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

/// The powers of a channel of the reference, of its difference to the decoded one, and of the
/// decoded one.
type Powers = (f64, f64, f64);

/// Compares every channel of `stream` with the reference with `extension`.
///
/// ffmpeg mixes the two channels of a stereo down-mix into one with 3 dB less attenuation than
/// it takes to never clip, which the standard asks for (clause 6.8.2).
fn powers(stream: &Path, extension: &str, downmix: Option<Downmix>) -> Vec<Powers> {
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
    let compare = |(channel, plane): (usize, &Vec<f32>)| {
        let (mut signal, mut noise, mut decoded) = (0.0, 0.0, 0.0);
        for (sample, frame) in plane.iter().zip(reference.chunks_exact(channels)) {
            signal += f64::from(frame[channel]).powi(2);
            noise += f64::from(frame[channel] - sample).powi(2);
            decoded += f64::from(*sample).powi(2);
        }
        (signal, noise, decoded)
    };
    planes.iter().enumerate().map(compare).collect()
}

fn decibels(ratio: f64) -> f64 {
    10.0 * ratio.log10()
}

/// The signal-to-noise ratio of `stream`'s worst channel against the reference with
/// `extension`, in dB.
fn compare(stream: &Path, extension: &str, downmix: Option<Downmix>) -> f64 {
    powers(stream, extension, downmix)
        .iter()
        .map(|(signal, noise, _)| decibels(signal / noise))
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
    assert!(streams.len() >= 28, "{} streams", streams.len());
    for stream in streams {
        let channels = decode(&fs::read(&stream).unwrap(), None).len();
        let name = stream.file_stem().unwrap().to_str().unwrap();
        let noise = !name.ends_with("_3072") && !name.ends_with("_6144");
        let check = |extension, downmix| {
            let ratio = compare(&stream, extension, downmix);
            println!("{} ({extension}): {ratio:.1} dB", stream.display());
            let least = match (noise, downmix) {
                (true, _) => LEAST,
                (false, None) => LEAST_WITHOUT_NOISE,
                (false, Some(_)) => LEAST_MIXED_WITHOUT_NOISE,
            };
            assert!(ratio > least, "{} ({extension}): {ratio}", stream.display());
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
fn commercial_enhanced_streams_match_an_independent_decoder() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/generated/fate");
    if !directory.exists() {
        eprintln!("skipped: run test_fixtures/generate.sh");
        return;
    }
    for (name, channels, least) in FATE {
        let stream = directory.join(format!("{name}.eac3"));
        let powers = powers(&stream, "f32le", None);
        assert_eq!(powers.len(), channels, "{name}");
        let sum = |part: fn(&Powers) -> f64| powers.iter().map(part).sum::<f64>();
        let ratio = decibels(sum(|powers| powers.0) / sum(|powers| powers.1));
        println!("{name}: {ratio:.1} dB");
        assert!(ratio > least, "{name}: {ratio}");
        // Whatever is noise has the right level, in every channel that can be heard. The other
        // decoder's louder noise makes up to 0.35 dB where the stream is next to silent.
        let loudest = powers.iter().map(|powers| powers.0).fold(0.0, f64::max);
        for (channel, (signal, _, decoded)) in powers.iter().enumerate() {
            if *signal > loudest * 1e-6 {
                let level = decibels(decoded / signal);
                assert!(level.abs() < 0.4, "{name}, channel {channel}: {level} dB");
            }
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
