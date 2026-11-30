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
    // Reviewed again 2026-11-30: CELT now codes digitally silent frames with
    // the silence flag and decides short blocks with the ported fixed-point
    // libopus transient_analysis (level-relative; it agreed with the pinned
    // C function on 400 of 400 randomized frames). The zero-stuffed 8/12 kHz
    // probe input is transient in nearly every frame, as for pinned C (8 kHz:
    // 100/100 frames both), which moves those streams to short blocks. Every
    // stream, including the 2-minute one, decodes bit-exactly (0 LSB) with
    // pinned C. Probe-input SNR: 8k 39.58->33.91, 35.64->32.60; 12k
    // 34.43->30.48, 29.93->29.02; 16k 33.77->33.72, 28.11->28.19; 24k
    // 29.06->29.12, 24.65->24.64; 48k 22.77, 19.03 and the 2-minute stream
    // 19.06 dB unchanged (pinned C on the same input: 21.83 dB at 8 kHz,
    // 21.85 dB at 12 kHz, 19.01 dB at 48 kHz stereo).
    let cases = [
        (8000, 1, 32320, 0xfe1a_ece4_b3c6_6609, 0x1f0b_b71a_9a0f_94d5),
        (8000, 2, 64640, 0x8c9c_1989_b44e_b19c, 0xad40_ffef_c957_d024),
        (
            12000,
            1,
            48480,
            0xe444_674e_075b_7ac3,
            0x6110_792b_a23d_a59f,
        ),
        (
            12000,
            2,
            96960,
            0x1335_4cb9_c2f5_9ff2,
            0xc763_9328_23f3_ddb2,
        ),
        (
            16000,
            1,
            64640,
            0xad0d_69c3_1dc1_246a,
            0x951b_ec00_2b85_4aff,
        ),
        (
            16000,
            2,
            129_280,
            0x4f04_430e_7860_f5d9,
            0x7a34_bdbb_344a_57d8,
        ),
        (
            24000,
            1,
            96960,
            0x0181_1d55_e121_19da,
            0x04ad_8f13_c6b2_189f,
        ),
        (
            24000,
            2,
            193_920,
            0x231a_9f7f_8a27_6a50,
            0x740e_7cb9_04bc_b953,
        ),
        (
            48000,
            1,
            193_920,
            0x5073_5a9c_56eb_bbfa,
            0xd5cf_0493_a361_ad5e,
        ),
        (
            48000,
            2,
            387_840,
            0x84bf_5b3a_5528_c281,
            0x5b5c_28f6_9296_0822,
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
        // Approved update for libopus's encoder delay (Fs/400 + Fs/250, 104
        // samples here, instead of SILK's 13-sample decoder delay): packets
        // were 0x0713_1fb1_1321_cd57 and PCM 0xb14d_6f89_9afa_3b68. Still 101
        // packets of 160 bytes; pinned C decodes them to the identical 32,320
        // samples; waveform SNR against the input, each aligned at its own
        // lookahead, 34.160 dB before and 34.220 dB after.
        // Approved update for the libopus SILK encoder core (packets were
        // 0xda8e_5d00_92ed_edf1, PCM 0xcc22_a02b_ab88_137b): still 101 packets
        // of 160 bytes; pinned C decodes them to the identical 32,320 samples
        // (largest difference 0); waveform SNR at the 104-sample lookahead
        // 24.244 dB (34.220 dB before; libopus's noise shaping trades waveform
        // SNR for perceptual quality).
        (16_564, 0x0f14_1155_b866_8365),
    );
    check(
        &directory.0,
        "silk-16000-1-100",
        "pcm",
        (64_640, 0xc027_dc5d_f7ef_5725),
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
        (1_464_244, 0x6548_b3bd_2fb5_d76f),
    );
    check(
        &directory.0,
        "celt-48000-2-6000",
        "pcm",
        (23_043_840, 0x9632_58fe_c447_783c),
    );
}
