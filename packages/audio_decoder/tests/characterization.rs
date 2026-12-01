#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Characterization of the legacy decode path (spec/audio-pipeline Phase 0.2).
//!
//! Decodes every fixture in `packages/audio_pipeline/test_fixtures/` through
//! [`decode_file_path_str_with_options`] and compares a summary (sample rate,
//! channels, frame count, FNV-1a hash of the f32 sample bits) against
//! `tests/characterization.golden`. The new pipeline's decode nodes must match
//! these summaries (Phase 5 parity), except where a documented defect fix changes
//! them.
//!
//! Opus cases decode with the native backend when `opus-native` is enabled. Its
//! output is pure Rust and pinned bit-exactly. The libopus backend links whatever
//! libopus the build environment supplies (system library via pkg-config, or the
//! copy bundled with `audiopus_sys`), and different libopus versions produce
//! different float output, so a libopus-only build checks rate, channel count and
//! frame count but not the sample hash. A build with neither backend skips Opus.
//!
//! Regenerate the golden file (only when fixtures or symphonia change, and with
//! `--all-features` so Opus cases are included and decoded natively):
//!
//! ```sh
//! UPDATE_GOLDEN=1 cargo test -p moosicbox_audio_decoder --all-features --test characterization
//! ```

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use moosicbox_audio_decoder::{
    AudioDecode, AudioDecodeError, AudioDecodeHandler, DecodeOptions, OpusDecodeBackend,
    decode_file_path_str_with_options,
};
use symphonia::core::{
    audio::{Audio, AudioBuffer, AudioSpec},
    formats::Track,
    packet::Packet,
};

/// Whether some Opus backend is compiled in.
const OPUS_DECODABLE: bool = cfg!(any(feature = "opus-native", feature = "opus-libopus"));

/// The Opus backend the cases decode with: native when available, since its
/// output does not depend on the build environment.
const OPUS_BACKEND: OpusDecodeBackend = if cfg!(feature = "opus-native") {
    OpusDecodeBackend::Native
} else {
    OpusDecodeBackend::Libopus
};

/// The part of a summary line that is compared: libopus output varies with the
/// linked libopus version, so its sample hash is not pinned.
fn comparable(line: &str) -> &str {
    if line.contains(".opus ") && !cfg!(feature = "opus-native") {
        line.split_once(" hash=").map_or(line, |(head, _)| head)
    } else {
        line
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Summary {
    rate: u32,
    channels: usize,
    frames: u64,
    hash: u64,
}

impl Default for Summary {
    fn default() -> Self {
        Self {
            rate: 0,
            channels: 0,
            frames: 0,
            hash: FNV_OFFSET,
        }
    }
}

impl Summary {
    fn line(&self, key: &str) -> String {
        format!(
            "{key} rate={} channels={} frames={} hash={:016x}",
            self.rate, self.channels, self.frames, self.hash
        )
    }
}

struct HashOutput {
    summary: Arc<Mutex<Summary>>,
}

impl AudioDecode for HashOutput {
    fn decoded(
        &mut self,
        decoded: AudioBuffer<f32>,
        _packet: &Packet,
        _track: &Track,
    ) -> Result<(), AudioDecodeError> {
        let mut summary = self.summary.lock().unwrap();
        let channels = decoded.spec().channels().count();
        summary.rate = decoded.spec().rate();
        summary.channels = channels;
        let frames = decoded.frames();
        summary.frames += frames as u64;
        // Hash in interleaved order so the hash is independent of block sizes.
        let planes: Vec<&[f32]> = (0..channels)
            .map(|c| decoded.plane(c).expect("valid channel"))
            .collect();
        let mut hash = summary.hash;
        for frame in 0..frames {
            for plane in &planes {
                for byte in plane[frame].to_bits().to_le_bytes() {
                    hash ^= u64::from(byte);
                    hash = hash.wrapping_mul(FNV_PRIME);
                }
            }
        }
        summary.hash = hash;
        drop(summary);
        Ok(())
    }
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../audio_pipeline/test_fixtures")
}

fn golden_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/characterization.golden")
}

struct Case {
    file: &'static str,
    gapless: bool,
    seek: Option<f64>,
}

impl Case {
    fn key(&self) -> String {
        let seek = self
            .seek
            .map_or_else(|| "none".to_string(), |s| format!("{s:.3}"));
        format!("{} gapless={} seek={seek}", self.file, self.gapless)
    }
}

fn cases() -> Vec<Case> {
    let mut files = vec![
        "sine_s16_44100_stereo.flac",
        "chirp_s24_96000_stereo.flac",
        "sine_s16_48000_mono.flac",
        "sine_44100_stereo_cbr320.mp3",
        "sine_44100_stereo_vbr.mp3",
        "sine_44100_stereo.m4a",
        "sine_44100_stereo.aac",
        "sine_s16_48000_5_1.wav",
        "chirp_s16_44100_stereo.wav",
        "gapless_same_a_44100.flac",
        "gapless_same_b_44100.flac",
        "gapless_rate_b_48000.flac",
    ];
    if OPUS_DECODABLE {
        files.push("sine_48000_stereo.opus");
    }

    let mut cases = vec![];
    for file in files {
        for gapless in [true, false] {
            cases.push(Case {
                file,
                gapless,
                seek: None,
            });
        }
        cases.push(Case {
            file,
            gapless: true,
            seek: Some(0.5),
        });
    }
    cases
}

fn decode(case: &Case) -> Result<(i32, Summary), String> {
    let summary = Arc::new(Mutex::new(Summary::default()));
    let output_summary = summary.clone();
    let mut handler =
        AudioDecodeHandler::new().with_output(Box::new(move |_spec: AudioSpec, _duration| {
            Ok(Box::new(HashOutput {
                summary: output_summary.clone(),
            }))
        }));

    let mut options = DecodeOptions::default();
    options.decoder.gapless = case.gapless;
    options.opus_backend = OPUS_BACKEND;

    let path = fixtures_dir().join(case.file);
    let code = decode_file_path_str_with_options(
        path.to_str().unwrap(),
        &mut handler,
        options,
        None,
        case.seek,
    )
    .map_err(|e| format!("{e:?}"))?;

    let summary = summary.lock().unwrap().clone();
    Ok((code, summary))
}

fn read_golden() -> BTreeMap<String, String> {
    std::fs::read_to_string(golden_path())
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| {
            let (key, _) = line.split_once(" rate=").expect("valid golden line");
            (key.to_string(), line.to_string())
        })
        .collect()
}

#[test]
fn legacy_decode_matches_golden_summaries() {
    let update = std::env::var("UPDATE_GOLDEN").is_ok_and(|v| v == "1");
    let mut golden = read_golden();
    let mut mismatches = vec![];

    for case in cases() {
        let key = case.key();
        let line = match decode(&case) {
            Ok((code, summary)) => {
                assert_eq!(code, 0, "{key}: unexpected decode return code");
                summary.line(&key)
            }
            Err(err) => format!("{key} rate=0 channels=0 frames=0 hash=error:{err}"),
        };

        if update {
            golden.insert(key, line);
        } else {
            match golden.get(&key) {
                Some(expected) if comparable(expected) == comparable(&line) => {}
                Some(expected) => mismatches.push(format!("expected {expected}\n  actual {line}")),
                None => mismatches.push(format!("missing golden entry for {line}")),
            }
        }
    }

    if update {
        let mut out = String::from(
            "# Legacy decode characterization (spec/audio-pipeline Phase 0.2).\n\
             # Generated by tests/characterization.rs with UPDATE_GOLDEN=1 and --all-features.\n",
        );
        for line in golden.values() {
            out.push_str(line);
            out.push('\n');
        }
        std::fs::write(golden_path(), out).unwrap();
        return;
    }

    assert!(
        mismatches.is_empty(),
        "characterization mismatches:\n{}",
        mismatches.join("\n")
    );
}

/// K24 (spec/audio-pipeline): gapless decoding of AAC in MP4 must trim the encoder
/// delay and padding declared by the container (edit list / iTunSMPB), yielding exactly
/// the 2.0 s of source audio. ADTS carries no gapless metadata, so it is not covered.
#[test]
#[ignore = "K24: gapless AAC (m4a) is not trimmed: 90112 frames instead of 88200"]
fn k24_gapless_aac_m4a_is_trimmed_to_source_length() {
    let case = Case {
        file: "sine_44100_stereo.m4a",
        gapless: true,
        seek: None,
    };
    let (_, summary) = decode(&case).unwrap();
    assert_eq!(summary.frames, 88_200);
}
