//! Common-platform native regression baselines from the deterministic qualification probe.
//!
//! Native baselines intentionally reviewed on 2026-10-24 after stereo allocation,
//! SILK prediction and framing fixes. Source+probe SHA-256:
//! fc2c214180eff4536a4cacce4eaf14c8df934d7b8502713f22d47daa15b8a678.
//! Capture executable SHA-256:
//! 8c3f5c8e96e1a01459cfe314fa09747403d7191823ab42460cbc6829ff494f7e.
//! All 55 recorded files matched the independently reviewed 74c8831e capture:
//! 13 streams/7213 packets decoded to bit-exact native=C PCM with actual TOCs
//! and durations checked, SNR 19.028..34.160 dB and no clipping. Corpus outcomes
//! classify corrupt inputs, not valid-stream conformance (155 C/native rejects differ).
//! These are native regression baselines, NOT C-generated encoding goldens or
//! perceptual quality certification. Tests never regenerate expectations.
//! All platforms compare the same length-delimited packets and little-endian PCM.
#![cfg(feature = "celt")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[path = "../examples/qualification_probe.rs"]
mod probe;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "moosicbox-opus-regression-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn check(directory: &Path, name: &str, extension: &str, expected: (usize, u64)) {
    assert_eq!(
        probe::fingerprint(&directory.join(format!("{name}.{extension}"))).unwrap(),
        expected,
        "native regression baseline changed: {name}.{extension}; investigate, do not regenerate to hide failures"
    );
}

#[test]
fn deterministic_malformed_corpus_has_common_packet_structure() {
    let directory = Directory::new();
    probe::malformed(&directory.0).unwrap();
    check(
        &directory.0,
        "corpus",
        "packets",
        (475_181, 0x7a23_9f98_6a5e_57e2),
    );
}

// Decoder acceptance and errors depend on which codec implementations are enabled.
#[cfg(all(feature = "silk", feature = "celt"))]
#[test]
fn deterministic_malformed_corpus_has_common_expected_outcomes() {
    let directory = Directory::new();
    probe::malformed(&directory.0).unwrap();
    check(
        &directory.0,
        "corpus",
        "outcomes",
        // Approved 2026-10-24: 128 one-byte-constituent records now follow
        // upstream PLC/DTX. Independent C replacement of precisely those
        // records reproduces this complete fingerprint (+298 bytes).
        (19_809, 0x07bc_8c07_bd43_40e1),
    );
}

#[test]
fn celt_all_rates_and_channels_match_common_packet_and_pcm_baselines() {
    // Reviewed 2026-11-29: CELT bandwidth now follows libopus's input-rate cap
    // (narrowband at 8 kHz, wideband at 12/16 kHz, super-wideband at 24 kHz)
    // instead of fullband-coding the empty upsampled spectrum. Only the 8-24 kHz
    // streams changed; 48 kHz is byte-identical. Every changed stream decodes
    // bit-exactly (0 LSB) with the pinned C decoder, and its probe-input SNR
    // rose: 8k mono 26.30->39.39, stereo 25.83->35.69; 12k 27.21->33.70,
    // 26.10->29.40; 16k 25.90->32.93, 24.36->28.08; 24k 25.83->28.72,
    // 23.67->24.66 dB.
    // Reviewed again 2026-11-29: the plain CELT constructor now zero-stuffs
    // 8-24 kHz input and clears MDCT bins above the input Nyquist rate, as
    // libopus does, instead of coding a 25-tap interpolator's passband droop
    // and images. Again only the 8-24 kHz streams changed (48 kHz, SILK and
    // hybrid fingerprints are byte-identical); every changed stream decodes
    // bit-exactly (0 LSB) with pinned C. Probe-input SNR: 8k 39.39->39.58,
    // 35.69->35.64; 12k 33.70->34.43, 29.40->29.93; 16k 32.93->33.77,
    // 28.08->28.11; 24k 28.72->29.06, 24.66->24.65 dB.
    let cases = [
        (8000, 1, 32320, 0xb952_cfa6_04b9_02f3, 0x7258_affd_6a49_7979),
        (8000, 2, 64640, 0x98a5_74ec_5fa4_2edc, 0x8943_43f3_20c8_2d2b),
        (
            12000,
            1,
            48480,
            0xb389_9102_01b1_1bbc,
            0x0b74_b4f3_4b34_a37c,
        ),
        (
            12000,
            2,
            96960,
            0xe8fe_3f68_71cf_3f4f,
            0x2ae3_4185_14e0_e9ae,
        ),
        (
            16000,
            1,
            64640,
            0xf9fd_a893_378f_be55,
            0x5a85_ce0d_aed5_5e3b,
        ),
        (
            16000,
            2,
            129_280,
            0xf276_3e99_88e7_2b49,
            0x6d26_c557_0f9e_8676,
        ),
        (
            24000,
            1,
            96960,
            0x8efa_61ee_90ca_f2dc,
            0x92a8_0586_335d_ea9b,
        ),
        (
            24000,
            2,
            193_920,
            0x2e8f_a3fd_ba63_b281,
            0xd56e_4afd_35e5_b9dc,
        ),
        (
            48000,
            1,
            193_920,
            0x50dc_fdc3_330f_61ae,
            0x60fa_b675_3951_bccf,
        ),
        (
            48000,
            2,
            387_840,
            0x505a_12b0_71e5_28b0,
            0x01b0_e6ec_1755_bf83,
        ),
    ];
    let directory = Directory::new();
    for (rate, channels, pcm_bytes, packets, pcm) in cases {
        probe::stream(&directory.0, "celt", rate, channels, 100).unwrap();
        let name = format!("celt-{rate}-{channels}-100");
        check(&directory.0, &name, "packets", (24644, packets));
        check(&directory.0, &name, "pcm", (pcm_bytes, pcm));
    }
}

#[test]
#[cfg(feature = "silk")]
fn silk_stream_matches_common_native_regression_baseline() {
    let directory = Directory::new();
    probe::stream(&directory.0, "silk", 16000, 1, 100).unwrap();
    check(
        &directory.0,
        "silk-16000-1-100",
        "packets",
        // Approved flush-only correction: packets 0..100 are unchanged; the
        // final zero-input packet now uses synthesis-aware silence LPC scoring.
        // Debug/release agree and the complete stream decodes exactly as pinned C.
        // Updated for libopus CBR padding of SILK packets (was 15,925 bytes,
        // 0x8a06_e315_1837_b9c8): all 101 packets are now libopus's 160-byte
        // CBR size (codes 0 and 3), the PCM fingerprint below is unchanged and
        // pinned C decodes the padded stream to the identical 32,320 samples.
        (16_564, 0x0713_1fb1_1321_cd57),
    );
    check(
        &directory.0,
        "silk-16000-1-100",
        "pcm",
        (64_640, 0xb14d_6f89_9afa_3b68),
    );
}

#[test]
#[cfg(feature = "hybrid")]
fn hybrid_stream_matches_common_native_regression_baseline() {
    let directory = Directory::new();
    probe::stream(&directory.0, "hybrid", 48000, 2, 100).unwrap();
    check(
        &directory.0,
        "hybrid-48000-2-100",
        "packets",
        (48884, 0xa940_1071_980a_272d),
    );
    check(
        &directory.0,
        "hybrid-48000-2-100",
        "pcm",
        (387_840, 0xc6dd_981a_260f_7c78),
    );
}

#[test]
fn two_minute_stream_matches_common_native_packet_and_pcm_baselines() {
    let directory = Directory::new();
    probe::stream(&directory.0, "celt", 48000, 2, 6000).unwrap();
    check(
        &directory.0,
        "celt-48000-2-6000",
        "packets",
        (1_464_244, 0xc334_dd59_c773_5444),
    );
    check(
        &directory.0,
        "celt-48000-2-6000",
        "pcm",
        (23_043_840, 0xc13e_ea0e_1885_2a25),
    );
}
