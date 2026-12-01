//! Cross-platform determinism: packet and PCM hashes for representative
//! streams in every encoder mode, decoded natively.
//!
//! The input is generated with integer arithmetic only (no libm), so every
//! platform encodes identical PCM. The pinned hashes were recorded on
//! linux-x64; CI runs this on each platform shard, so any platform-dependent
//! arithmetic in the encoder or decoder (floating-point library functions,
//! fused multiply-add, summation order, pointer width) fails here.
#![cfg(all(feature = "silk", feature = "celt", feature = "hybrid"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use moosicbox_opus_native::{
    Bandwidth, Channels, Decoder, Encoder, EncoderConfig, EncoderControl, EncoderMode, SampleRate,
};

/// 64-bit FNV-1a.
struct Fnv(u64);

impl Fnv {
    const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// Interleaved 16-bit input, integer arithmetic only: two triangle-wave
/// partials, a square sub-partial, LCG noise and a syllable-like envelope,
/// with a short digital silence.
fn input(rate: u32, channels: usize, samples: usize) -> Vec<i16> {
    let mut seed = 0x1234_5678_u32;
    let mut out = Vec::with_capacity(samples * channels);
    let triangle = |phase: u32| -> i32 {
        // phase in [0, 2^16): triangle wave in [-16384, 16384].
        let p = i32::try_from(phase & 0xffff).unwrap();
        if p < 32768 { p - 16384 } else { 49152 - p }
    };
    let rate = u64::from(rate);
    for n in 0..samples as u64 {
        let envelope = i32::try_from((n * 3 * 65536 / rate) % 65536).unwrap();
        let envelope = if envelope < 32768 {
            envelope
        } else {
            65535 - envelope
        };
        let silent = (n * 1000 / rate) % 700 > 640;
        for channel in 0..channels as u64 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = i32::try_from(seed >> 22).unwrap() - 512;
            let f1 = 220 + 110 * channel;
            let phase1 = u32::try_from((n * f1 * 65536 / rate) & 0xffff).unwrap();
            let phase2 = u32::try_from((n * 1375 * 65536 / rate) & 0xffff).unwrap();
            let square = if (n * 3500 * 2 / rate) % 2 == 0 {
                2000
            } else {
                -2000
            };
            let tone = triangle(phase1) + triangle(phase2) / 3 + square;
            let value = if silent {
                0
            } else {
                ((tone * envelope) >> 15) + noise * 4
            };
            out.push(i16::try_from(value.clamp(-32768, 32767)).unwrap());
        }
    }
    out
}

/// Encode `frames` frames, decode them natively at the encode rate, and
/// return (packet hash, PCM hash).
fn stream(
    mode: EncoderMode,
    rate: u32,
    channels: usize,
    milliseconds: usize,
    bitrate: u32,
    frames: usize,
) -> (u64, u64) {
    let frame = rate as usize * milliseconds / 1000;
    let sample_rate = SampleRate::from_hz(rate).unwrap();
    let layout = if channels == 1 {
        Channels::Mono
    } else {
        Channels::Stereo
    };
    let config = EncoderConfig {
        sample_rate,
        channels: layout,
        bitrate,
        frame_size: frame,
    };
    let mut encoder = match mode {
        EncoderMode::Celt => Encoder::new(config),
        EncoderMode::Silk => Encoder::new_silk(config),
        EncoderMode::Hybrid => Encoder::new_hybrid(config),
        EncoderMode::Auto => Encoder::new_auto(config),
    }
    .unwrap();
    let pcm: Vec<f32> = input(rate, channels, frames * frame)
        .into_iter()
        .map(|x| f32::from(x) / 32768.0)
        .collect();
    let mut decoder = Decoder::new(sample_rate, layout).unwrap();
    let (mut packet_hash, mut pcm_hash) = (Fnv::new(), Fnv::new());
    let mut output = vec![0_i16; 5760 * channels];
    for (index, block) in pcm.chunks_exact(frame * channels).enumerate() {
        if mode == EncoderMode::Auto && index % 8 == 7 {
            // Runtime mode, bandwidth and bitrate switches.
            let (mode, bandwidth, bitrate) = [
                (EncoderMode::Silk, Bandwidth::Wideband, 16_000),
                (EncoderMode::Hybrid, Bandwidth::Fullband, 40_000),
                (EncoderMode::Celt, Bandwidth::Fullband, 96_000),
                (EncoderMode::Auto, Bandwidth::Fullband, 24_000),
            ][index / 8 % 4];
            let _ = encoder.set_control(EncoderControl {
                bitrate: bitrate * u32::try_from(channels).unwrap(),
                bandwidth,
                mode,
            });
        }
        let packet = encoder.encode(block).unwrap();
        packet_hash.write(&u32::try_from(packet.len()).unwrap().to_le_bytes());
        packet_hash.write(&packet);
        let count = decoder.decode(Some(&packet), &mut output, false).unwrap();
        for sample in &output[..count * channels] {
            pcm_hash.write(&sample.to_le_bytes());
        }
    }
    (packet_hash.0, pcm_hash.0)
}

/// (mode, rate, channels, ms, bitrate, frames, packet hash, PCM hash)
type Case = (EncoderMode, u32, usize, usize, u32, usize, u64, u64);

const CASES: &[Case] = &[
    (
        EncoderMode::Celt,
        48000,
        2,
        20,
        96_000,
        40,
        0x549d_765b_54a2_f4b6,
        0xce17_6f45_7ddb_a16e,
    ),
    (
        EncoderMode::Celt,
        24000,
        1,
        10,
        48_000,
        60,
        0xb468_5551_493f_8f23,
        0x8bfe_2ed9_e0a7_b811,
    ),
    (
        EncoderMode::Celt,
        16000,
        1,
        5,
        32_000,
        80,
        0xd7c5_24a9_7f95_99d1,
        0x4746_c1e1_88c7_4aaa,
    ),
    (
        EncoderMode::Hybrid,
        48000,
        2,
        20,
        48_000,
        40,
        0x8789_acf3_798f_f4b5,
        0x78bd_101c_a958_0c1a,
    ),
    (
        EncoderMode::Hybrid,
        24000,
        1,
        10,
        32_000,
        60,
        0x3417_b47d_38ea_9f3e,
        0x61f9_65ed_9e96_4207,
    ),
    (
        EncoderMode::Auto,
        48000,
        2,
        20,
        64_000,
        64,
        0x2930_9811_1bd2_0ee5,
        0xa593_dfca_7366_024b,
    ),
    (
        EncoderMode::Auto,
        16000,
        1,
        20,
        24_000,
        64,
        0xc37b_8918_47d7_b038,
        0xc596_71db_e6cc_84bf,
    ),
    (
        EncoderMode::Silk,
        16000,
        2,
        20,
        32_000,
        40,
        0x8fef_9dcd_d0b3_3dbd,
        0x4026_0ad0_415a_02ae,
    ),
    (
        EncoderMode::Silk,
        8000,
        1,
        40,
        12_000,
        20,
        0xf135_35a9_24f6_93d6,
        0x3be7_b085_dc5b_7692,
    ),
    (
        EncoderMode::Silk,
        24000,
        1,
        20,
        24_000,
        40,
        0xfeb4_8314_d79a_82bb,
        0x8771_47df_b03a_19d1,
    ),
    (
        EncoderMode::Silk,
        48000,
        2,
        20,
        40_000,
        8,
        0xa274_6116_2793_6167,
        0x5279_da58_866f_9618,
    ),
    // 10 ms stereo below the stereo threshold (a narrowed-regime departure).
    (
        EncoderMode::Silk,
        24000,
        2,
        10,
        16_000,
        8,
        0xb517_ae90_8dff_8b55,
        0xb291_92ce_fa4c_6299,
    ),
];

#[test]
fn encoder_and_decoder_output_is_identical_on_every_platform() {
    let mut failures = Vec::new();
    for &(mode, rate, channels, ms, bitrate, frames, packets, pcm) in CASES {
        let actual = stream(mode, rate, channels, ms, bitrate, frames);
        if actual != (packets, pcm) {
            failures.push(format!(
                "({mode:?}, {rate}, {channels}, {ms}, {bitrate}, {frames}, {:#018x}, {:#018x})",
                actual.0, actual.1
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
