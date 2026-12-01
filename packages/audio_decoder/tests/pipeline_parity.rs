#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! The pipeline decode nodes reproduce the legacy decoder's output exactly
//! (spec/audio-pipeline Phase 5.3): every case recorded in `characterization.golden`
//! (fixtures × gapless on/off × a 0.5 s seek) must match, except where a documented
//! defect fix changes it.
//!
//! Opus cases follow `characterization.rs`: they decode natively when
//! `opus-native` is enabled; a libopus-only build does not compare the sample hash
//! (it depends on the linked libopus version); a build with no backend skips Opus.

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use moosicbox_audio_decoder::{
    DecodeOptions, OpusDecodeBackend,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_pipeline::{
    Chain, SeekTarget,
    models::{Epoch, Format, PortKind},
    nodes::{Hasher, NullSink},
};

/// Whether some Opus backend is compiled in.
const OPUS_DECODABLE: bool = cfg!(any(feature = "opus-native", feature = "opus-libopus"));

/// Native when available, since its output does not depend on the build environment.
const OPUS_BACKEND: OpusDecodeBackend = if cfg!(feature = "opus-native") {
    OpusDecodeBackend::Native
} else {
    OpusDecodeBackend::Libopus
};

/// The compared part of a summary line: a libopus sample hash is not pinned.
fn comparable(line: &str) -> &str {
    if line.contains(".opus ") && !cfg!(feature = "opus-native") {
        line.split_once(" hash=").map_or(line, |(head, _)| head)
    } else {
        line
    }
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../audio_pipeline/test_fixtures")
}

fn golden() -> BTreeMap<String, String> {
    std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/characterization.golden"),
    )
    .unwrap()
    .lines()
    .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
    .map(|line| {
        let (key, _) = line.split_once(" rate=").unwrap();
        (key.to_string(), line.to_string())
    })
    .collect()
}

/// The summary line for one case, in the golden file's format.
fn decode(file: &str, gapless: bool, seek: Option<f64>) -> String {
    let mut options = DecodeOptions::default();
    options.decoder.gapless = gapless;
    options.opus_backend = OPUS_BACKEND;
    let mut chain = Chain::new(SymphoniaDemuxer::open(fixtures().join(file)).unwrap());
    chain.push(SymphoniaDecoder::new(options));
    let (hasher, totals) = Hasher::new(PortKind::Pcm);
    let hasher_id = chain.push(hasher);
    let mut segment = chain.into_segment(NullSink::new(PortKind::Pcm)).unwrap();
    if let Some(seconds) = seek {
        segment
            .seek(SeekTarget::Time(Duration::from_secs_f64(seconds)), Epoch(1))
            .unwrap();
    }
    let summary = segment.run_to_end().unwrap();
    let edge = summary
        .description
        .edges
        .iter()
        .find(|edge| edge.from == hasher_id)
        .unwrap();
    let (rate, channels) = match (&edge.format, totals.frames()) {
        (_, 0) => (0, 0),
        (Some(Format::Pcm(spec)), _) => (spec.sample_rate, spec.channels.count()),
        _ => (0, 0),
    };
    let hash = if totals.frames() == 0 {
        0xcbf2_9ce4_8422_2325
    } else {
        totals.hash()
    };
    let seek = seek.map_or_else(|| "none".to_string(), |s| format!("{s:.3}"));
    format!(
        "{file} gapless={gapless} seek={seek} rate={rate} channels={channels} frames={} hash={hash:016x}",
        totals.frames()
    )
}

#[test]
fn pipeline_decoding_matches_the_legacy_decoder() {
    let golden = golden();
    let mut mismatches = vec![];
    let mut checked = 0;
    for (key, expected) in &golden {
        let mut parts = key.split(' ');
        let file = parts.next().unwrap();
        if file.ends_with(".opus") && !OPUS_DECODABLE {
            continue;
        }
        let gapless = parts.next().unwrap() == "gapless=true";
        let seek = parts
            .next()
            .unwrap()
            .strip_prefix("seek=")
            .and_then(|s| s.parse::<f64>().ok());
        let actual = decode(file, gapless, seek);
        checked += 1;
        if comparable(&actual) != comparable(expected) {
            mismatches.push(format!("expected {expected}\n  actual {actual}"));
        }
    }
    assert!(checked >= 36, "only {checked} cases checked");
    assert!(
        mismatches.is_empty(),
        "{} of {checked} cases differ:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}
