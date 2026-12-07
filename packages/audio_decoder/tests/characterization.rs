#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Decode characterization (spec/audio-pipeline Phase 0.2, Phase 5.3 parity).
//!
//! Decodes every fixture in `packages/audio_pipeline/test_fixtures/` through the pipeline
//! decode nodes (`SymphoniaDemuxer -> SymphoniaDecoder`), with gapless trimming on and
//! off and after a 0.5 s seek, and compares a summary (sample rate, channels, frame
//! count, FNV-1a hash of the interleaved f32 sample bits) against
//! `tests/characterization.golden`.
//!
//! The golden summaries were recorded from the legacy decode loop before it was removed;
//! the pipeline reproduces every one of them bit for bit. A line may change only with a
//! documented defect fix (K24 below is the known one still open). The Opus 0.5 s seek
//! line changed with one: spec/youtube Phase 9 decodes an Opus seek from 80 ms of
//! pre-roll, so the audio after it matches the full decode (it was up to 0.07 off).
//!
//! Opus decodes with the native Rust decoder, whose output is pinned bit-exactly; a build
//! without the `opus` feature skips the Opus cases.
//!
//! Regenerate the golden file (only when fixtures or symphonia change, and with
//! `--all-features` so Opus cases are included):
//!
//! ```sh
//! UPDATE_GOLDEN=1 cargo test -p moosicbox_audio_decoder --all-features --test characterization
//! ```

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_pipeline::{
    Chain, SeekTarget,
    models::{Epoch, Format, PortKind},
    nodes::{Hasher, NullSink},
};

/// Whether the Opus cases can be decoded.
const OPUS_DECODABLE: bool = cfg!(feature = "opus");

/// The FNV-1a offset basis: the hash of no samples.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Summary {
    rate: u32,
    channels: u16,
    frames: u64,
    hash: u64,
}

impl Summary {
    fn line(&self, key: &str) -> String {
        format!(
            "{key} rate={} channels={} frames={} hash={:016x}",
            self.rate, self.channels, self.frames, self.hash
        )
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

/// Decodes `case` through the pipeline. A case that decodes nothing (a seek the
/// container cannot honour lands at its end) summarizes as rate 0, channels 0.
fn decode(case: &Case) -> Summary {
    let mut options = DecodeOptions::default();
    options.decoder.gapless = case.gapless;
    let mut chain = Chain::new(SymphoniaDemuxer::open(fixtures_dir().join(case.file)).unwrap());
    chain.push(SymphoniaDecoder::new(options));
    let (hasher, totals) = Hasher::new(PortKind::Pcm);
    let hasher_id = chain.push(hasher);
    let mut segment = chain.into_segment(NullSink::new(PortKind::Pcm)).unwrap();
    if let Some(seconds) = case.seek {
        segment
            .seek(SeekTarget::Time(Duration::from_secs_f64(seconds)), Epoch(1))
            .unwrap();
    }
    let summary = segment.run_to_end().unwrap();
    let frames = totals.frames();
    if frames == 0 {
        return Summary {
            rate: 0,
            channels: 0,
            frames,
            hash: FNV_OFFSET,
        };
    }
    let edge = summary
        .description
        .edges
        .iter()
        .find(|edge| edge.from == hasher_id)
        .unwrap();
    let Some(Format::Pcm(spec)) = &edge.format else {
        panic!("{}: the decoder output is not PCM", case.key());
    };
    Summary {
        rate: spec.sample_rate,
        channels: spec.channels.count(),
        frames,
        hash: totals.hash(),
    }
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
fn pipeline_decode_matches_golden_summaries() {
    let update = std::env::var("UPDATE_GOLDEN").is_ok_and(|v| v == "1");
    let mut golden = read_golden();
    let mut mismatches = vec![];
    let cases = cases();
    let expected_cases = if OPUS_DECODABLE { 39 } else { 36 };
    assert_eq!(cases.len(), expected_cases);

    for case in cases {
        let key = case.key();
        let line = decode(&case).line(&key);
        if update {
            golden.insert(key, line);
        } else {
            match golden.get(&key) {
                Some(expected) if *expected == line => {}
                Some(expected) => mismatches.push(format!("expected {expected}\n  actual {line}")),
                None => mismatches.push(format!("missing golden entry for {line}")),
            }
        }
    }

    if update {
        let mut out = String::from(
            "# Decode characterization (spec/audio-pipeline Phase 0.2), recorded from the legacy\n\
             # decoder and reproduced by the pipeline decode nodes.\n\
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
    assert_eq!(decode(&case).frames, 88_200);
}
