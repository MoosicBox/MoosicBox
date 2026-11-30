//! Configurations libopus accepts and the native encoder formerly rejected:
//! Auto at 8/12/16 kHz, low-rate CELT/hybrid/Auto, short-frame CELT minima and
//! high-rate standalone SILK. Bitrates are clamped, never rejected; Auto
//! follows libopus's SILK/CELT decision, and explicit modes keep their mode.
//!
//! The ordinary tests need no C. The ignored test additionally decodes every
//! stream with the pinned C decoder and compares waveform SNR against the
//! pinned C encoder on the same input and settings; see QUALIFICATION.md.
#![cfg(feature = "hybrid")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(
    clippy::multiple_crate_versions,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use moosicbox_opus_native::encoder::{EncoderControl, EncoderMode};
use moosicbox_opus_native::{
    Bandwidth, Channels, Decoder, Encoder, EncoderConfig, Error, SampleRate,
};
use std::io::Write;
use std::process::{Command, Stdio};

const AUTO: u32 = 0;
const SILK: u32 = 1000;
const HYBRID: u32 = 1001;
const CELT: u32 = 1002;

#[derive(Debug, Clone, Copy)]
struct Case {
    rate: u32,
    channels: usize,
    mode: u32,
    bitrate: u32,
    /// Duration in tenths of a millisecond.
    tenths: usize,
    /// Mode libopus codes (and the native encoder therefore must code).
    toc: u32,
    /// Whether libopus's own packets use that mode too. Explicit SILK above
    /// wideband becomes hybrid in libopus; the native encoder keeps SILK.
    c_same_mode: bool,
}

const fn case(rate: u32, channels: usize, mode: u32, bitrate: u32, ms: usize, toc: u32) -> Case {
    Case {
        rate,
        channels,
        mode,
        bitrate,
        tenths: ms * 10,
        toc,
        c_same_mode: true,
    }
}

/// Every configuration from the qualification failures that motivated this
/// change, plus further newly admitted Auto choices and former minima.
fn cases() -> Vec<Case> {
    let mut cases = vec![
        // Auto at 8 kHz (narrowband speech media in the real-media matrix).
        case(8000, 1, AUTO, 16_000, 20, SILK),
        case(8000, 1, AUTO, 32_000, 20, CELT),
        case(8000, 1, AUTO, 64_000, 20, CELT),
        case(8000, 1, AUTO, 128_000, 20, CELT),
        case(8000, 1, AUTO, 256_000, 20, CELT),
        // Auto at 16 kHz (silence matrix layouts).
        case(16000, 1, AUTO, 16_000, 20, SILK),
        case(16000, 1, AUTO, 32_000, 20, CELT),
        case(16000, 1, AUTO, 128_000, 20, CELT),
        case(16000, 2, AUTO, 32_000, 20, CELT),
        case(16000, 2, AUTO, 64_000, 20, CELT),
        case(16000, 2, AUTO, 128_000, 20, CELT),
        // 16 kbit/s, 20 ms.
        // libopus widens this SILK decision to hybrid; native SILK measures
        // better than native hybrid at this rate, so Auto keeps SILK.
        Case {
            c_same_mode: false,
            ..case(48000, 1, AUTO, 16_000, 20, SILK)
        },
        case(48000, 1, HYBRID, 16_000, 20, HYBRID),
        case(48000, 1, CELT, 16_000, 20, CELT),
        case(8000, 1, CELT, 16_000, 20, CELT),
        case(16000, 1, CELT, 16_000, 20, CELT),
        // Standalone SILK at 256 kbit/s is clamped to 128 kbit/s.
        case(8000, 1, SILK, 256_000, 20, SILK),
        Case {
            c_same_mode: false,
            ..case(48000, 2, SILK, 256_000, 20, SILK)
        },
        // Further Auto choices and former minima.
        case(12000, 1, AUTO, 16_000, 20, SILK),
        case(24000, 2, AUTO, 24_000, 20, CELT),
        case(48000, 1, AUTO, 24_000, 10, CELT),
        case(48000, 1, CELT, 32_000, 5, CELT),
        case(48000, 2, CELT, 64_000, 5, CELT),
        case(48000, 2, HYBRID, 24_000, 10, HYBRID),
        case(24000, 1, HYBRID, 20_000, 20, HYBRID),
    ];
    cases.push(Case {
        tenths: 25,
        ..case(48000, 1, AUTO, 64_000, 0, CELT)
    });
    cases
}

const fn layout(channels: usize) -> Channels {
    if channels == 1 {
        Channels::Mono
    } else {
        Channels::Stereo
    }
}

fn config(case: Case) -> EncoderConfig {
    EncoderConfig {
        sample_rate: SampleRate::from_hz(case.rate).unwrap(),
        channels: layout(case.channels),
        bitrate: case.bitrate,
        frame_size: case.rate as usize * case.tenths / 10_000,
    }
}

fn encoder(case: Case) -> Encoder {
    let config = config(case);
    match case.mode {
        AUTO => Encoder::new_auto(config),
        SILK => Encoder::new_silk(config),
        HYBRID => Encoder::new_hybrid(config),
        _ => Encoder::new(config),
    }
    .unwrap_or_else(|error| panic!("{case:?} rejected: {error}"))
}

/// Deterministic voiced speech-like input: a gliding pitch with decaying
/// harmonics and a syllabic envelope, plus a breath-noise floor. Quantized
/// to the same 16-bit PCM for both encoders.
fn speech(rate: u32, channels: usize, seconds: f64) -> Vec<i16> {
    let count = (f64::from(rate) * seconds) as usize;
    let mut random = 0x2457_u32;
    let mut phase = 0.0_f64;
    let mut pcm = Vec::with_capacity(count * channels);
    for n in 0..count {
        let t = n as f64 / f64::from(rate);
        let pitch = 6.0f64.mul_add((std::f64::consts::TAU * 1.3 * t).sin(), 140.0);
        phase += std::f64::consts::TAU * pitch / f64::from(rate);
        let syllable = (std::f64::consts::TAU * 3.0 * t).sin().abs();
        let mut voiced = 0.0;
        let mut harmonic = 1.0;
        while harmonic * pitch < f64::from(rate) / 2.2 && harmonic < 24.0 {
            voiced += (phase * harmonic).sin() * 0.9_f64.powf(harmonic) / harmonic.sqrt();
            harmonic += 1.0;
        }
        for channel in 0..channels {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = f64::from((random >> 16) as i16) / 32768.0;
            let gain = if channel == 0 { 1.0 } else { 0.8 };
            let value = 0.004f64.mul_add(noise, 0.18 * syllable * voiced * gain);
            pcm.push((value * 32768.0).round().clamp(-32768.0, 32767.0) as i16);
        }
    }
    pcm
}

fn encode(case: Case, input: &[i16]) -> (Vec<Vec<u8>>, usize) {
    let mut encoder = encoder(case);
    let frame = config(case).frame_size * case.channels;
    let lookahead = encoder.lookahead();
    let mut packets = Vec::new();
    for chunk in input.chunks(frame) {
        let mut pcm: Vec<f32> = chunk.iter().map(|&x| f32::from(x) / 32768.0).collect();
        pcm.resize(frame, 0.0);
        packets.push(encoder.encode(&pcm).unwrap());
    }
    packets.extend(encoder.finish().unwrap());
    (packets, lookahead)
}

const fn toc_mode(packet: &[u8]) -> u32 {
    match packet[0] >> 3 {
        0..=11 => SILK,
        12..=15 => HYBRID,
        _ => CELT,
    }
}

fn native_decode(case: Case, packets: &[Vec<u8>]) -> Vec<i16> {
    let size = config(case).frame_size;
    let mut decoder = Decoder::new(
        SampleRate::from_hz(case.rate).unwrap(),
        layout(case.channels),
    )
    .unwrap();
    let mut output = Vec::new();
    for packet in packets {
        let mut pcm = vec![0; size * case.channels];
        assert_eq!(
            decoder.decode(Some(packet), &mut pcm, false).unwrap(),
            size,
            "{case:?}"
        );
        output.extend(pcm);
    }
    output
}

fn snr(source: &[i16], decoded: &[i16], delay: usize, channels: usize) -> f64 {
    let aligned = &decoded[delay * channels..delay * channels + source.len()];
    let energy: f64 = source.iter().map(|&x| f64::from(x).powi(2)).sum();
    let error: f64 = source
        .iter()
        .zip(aligned)
        .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
        .sum();
    10.0 * (energy.max(1.0) / error.max(1.0)).log10()
}

#[test]
fn formerly_rejected_configurations_construct_and_choose_libopus_modes() {
    for case in cases() {
        let input = speech(case.rate, case.channels, 0.3);
        let (packets, _) = encode(case, &input);
        assert!(packets.len() >= 15, "{case:?}");
        for packet in &packets {
            assert_eq!(toc_mode(packet), case.toc, "{case:?}");
            assert!(
                packet.len() * 8 * 10_000 <= case.bitrate.max(500) as usize * case.tenths
                    || case.mode == SILK,
                "{case:?} packet exceeds its CBR budget"
            );
        }
        let decoded = native_decode(case, &packets);
        assert!(decoded.iter().any(|&x| x != 0), "{case:?}");
    }
}

#[test]
fn auto_outside_the_adaptive_envelope_reports_auto_and_keeps_its_mode() {
    for (rate, frame_size, bitrate, mode) in [
        (SampleRate::Hz8000, 160, 16_000, EncoderMode::Silk),
        (SampleRate::Hz12000, 240, 16_000, EncoderMode::Silk),
        (SampleRate::Hz16000, 320, 16_000, EncoderMode::Silk),
        (SampleRate::Hz16000, 320, 64_000, EncoderMode::Celt),
        (SampleRate::Hz48000, 960, 16_000, EncoderMode::Silk),
        (SampleRate::Hz48000, 960, 7_000, EncoderMode::Celt),
        (SampleRate::Hz48000, 960, 24_000, EncoderMode::Celt),
        (SampleRate::Hz48000, 120, 128_000, EncoderMode::Celt),
        (SampleRate::Hz16000, 960, 16_000, EncoderMode::Silk),
    ] {
        let mut encoder = Encoder::new_auto(EncoderConfig {
            sample_rate: rate,
            channels: Channels::Mono,
            bitrate,
            frame_size,
        })
        .unwrap();
        assert_ne!(
            encoder.encode(&vec![0.0; frame_size]).unwrap(),
            Vec::<u8>::new()
        );
        assert_eq!(encoder.active_mode(), mode, "{rate:?} {bitrate}");
        assert_eq!(encoder.control().mode, EncoderMode::Auto);
        assert_eq!(encoder.bitrate(), bitrate);
        let before = encoder.control();
        assert!(
            encoder
                .set_control(EncoderControl {
                    bitrate: 64_000,
                    bandwidth: Bandwidth::Fullband,
                    mode: EncoderMode::Celt,
                })
                .is_err()
        );
        assert_eq!(encoder.control(), before);
    }
    // The adaptive envelope keeps its established construction.
    let encoder = Encoder::new_auto(EncoderConfig::default()).unwrap();
    assert_eq!(encoder.lookahead(), 384);
    assert_eq!(encoder.active_mode(), EncoderMode::Celt);
}

#[test]
fn libopus_bad_arguments_remain_typed_errors() {
    let base = EncoderConfig::default();
    for frame_size in [0, 100, 479, 961, 1440, 6000] {
        let config = EncoderConfig { frame_size, ..base };
        for result in [
            Encoder::new(config),
            Encoder::new_silk(config),
            Encoder::new_hybrid(config),
            Encoder::new_auto(config),
        ] {
            assert!(
                matches!(result, Err(Error::InvalidArgument(_))),
                "{frame_size}"
            );
        }
    }
    let zero = EncoderConfig { bitrate: 0, ..base };
    for result in [
        Encoder::new(zero),
        Encoder::new_silk(zero),
        Encoder::new_hybrid(zero),
        Encoder::new_auto(zero),
    ] {
        assert!(matches!(result, Err(Error::InvalidArgument(_))));
    }
    // Legal Opus requests that an explicit native mode cannot code are
    // unsupported, not invalid, and never silently change mode (libopus
    // would code CELT or SILK instead): CELT above 20 ms, SILK below 10 or
    // above 60 ms, hybrid outside 24/48 kHz and 10/20 ms.
    for frame_size in [120, 240] {
        assert!(matches!(
            Encoder::new_silk(EncoderConfig { frame_size, ..base }),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            Encoder::new_hybrid(EncoderConfig { frame_size, ..base }),
            Err(Error::Unsupported(_))
        ));
    }
    assert!(matches!(
        Encoder::new_hybrid(EncoderConfig {
            sample_rate: SampleRate::Hz16000,
            frame_size: 320,
            ..base
        }),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        Encoder::new(EncoderConfig {
            frame_size: 1920,
            ..base
        }),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        Encoder::new_silk(EncoderConfig {
            frame_size: 3840,
            ..base
        }),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn packets_without_room_for_celt_are_toc_only_like_libopus() {
    // 6 kbit/s at 2.5 ms is 1.875 bytes per packet: libopus emits PLC frames.
    for channels in [Channels::Mono, Channels::Stereo] {
        let mut encoder = Encoder::new(EncoderConfig {
            channels,
            frame_size: 120,
            bitrate: 6_000,
            ..EncoderConfig::default()
        })
        .unwrap();
        let count = if channels == Channels::Mono { 1 } else { 2 };
        let packet = encoder.encode(&vec![0.25; 120 * count]).unwrap();
        assert_eq!(packet.len(), 1);
        // Narrowband CELT, 2.5 ms, code 0.
        assert_eq!(packet[0] & !4, 0x80);
        assert_eq!(packet[0] & 4 != 0, channels == Channels::Stereo);
        let mut decoder = Decoder::new(SampleRate::Hz48000, channels).unwrap();
        let mut pcm = vec![0; 120 * count];
        assert_eq!(decoder.decode(Some(&packet), &mut pcm, false).unwrap(), 120);
    }
}

#[test]
fn input_rate_limits_celt_bandwidth() {
    for (rate, frame_size, base) in [
        (SampleRate::Hz8000, 160, 0x80),
        (SampleRate::Hz12000, 240, 0xa0),
        (SampleRate::Hz16000, 320, 0xa0),
        (SampleRate::Hz24000, 480, 0xc0),
        (SampleRate::Hz48000, 960, 0xe0),
    ] {
        let mut encoder = Encoder::new(EncoderConfig {
            sample_rate: rate,
            channels: Channels::Mono,
            bitrate: 64_000,
            frame_size,
        })
        .unwrap();
        let packet = encoder.encode(&vec![0.0; frame_size]).unwrap();
        assert_eq!(packet[0], base | (3 << 3), "{rate:?}");
    }
}

fn reference(case: Case, input: &[i16], packets: &[Vec<u8>]) -> (Vec<i16>, Vec<i16>, Vec<u8>) {
    let executable = std::env::var_os("MOOSICBOX_OPUS_REFERENCE_ORACLE")
        .expect("explicit portable oracle required; see libopus/README.md");
    let mut stdin = Vec::new();
    stdin.extend_from_slice(&u32::try_from(input.len()).unwrap().to_le_bytes());
    for sample in input {
        stdin.extend_from_slice(&sample.to_le_bytes());
    }
    for packet in packets {
        stdin.extend_from_slice(&u32::try_from(packet.len()).unwrap().to_le_bytes());
        stdin.extend_from_slice(packet);
    }
    let mut child = Command::new("python3")
        .arg("-B")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/encoder_envelope_oracle.py"
        ))
        .args(
            [
                case.rate,
                case.channels as u32,
                case.mode,
                case.bitrate,
                config(case).frame_size as u32,
            ]
            .map(|value| value.to_string()),
        )
        .env("MOOSICBOX_OPUS_REFERENCE_ORACLE", executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&stdin).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{case:?}");
    let mut bytes = output.stdout.as_slice();
    let mut section = |width: usize| {
        let count = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
        let data = bytes[4..4 + count * width].to_vec();
        bytes = &bytes[4 + count * width..];
        data
    };
    let pcm = |data: Vec<u8>| {
        data.as_chunks::<2>()
            .0
            .iter()
            .map(|s| i16::from_le_bytes(*s))
            .collect::<Vec<_>>()
    };
    let native = pcm(section(2));
    let c = pcm(section(2));
    let tocs = section(1);
    (native, c, tocs)
}

#[test]
#[ignore = "requires explicit MOOSICBOX_OPUS_REFERENCE_ORACLE"]
fn formerly_rejected_configurations_against_pinned_c() {
    let mut below = Vec::new();
    for case in cases() {
        let input = speech(case.rate, case.channels, 2.0);
        let (packets, lookahead) = encode(case, &input);
        let (decoded, c_decoded, c_tocs) = reference(case, &input, &packets);
        let native = native_decode(case, &packets);
        assert_eq!(native.len(), decoded.len(), "{case:?}");
        let parity = native
            .iter()
            .zip(&decoded)
            .map(|(&a, &b)| (i32::from(a) - i32::from(b)).abs())
            .max()
            .unwrap();
        assert!(parity <= 2, "{case:?} native/C decoder parity {parity}");
        for packet in &packets {
            assert_eq!(toc_mode(packet), case.toc, "{case:?}");
        }
        if case.c_same_mode {
            assert!(
                c_tocs.iter().all(|&toc| toc_mode(&[toc]) == case.toc),
                "{case:?} libopus chose another mode"
            );
        }
        // OPUS_GET_LOOKAHEAD for the audio application: Fs/400 + Fs/250.
        let c_delay = (case.rate / 400 + case.rate / 250) as usize;
        let native_snr = snr(&input, &decoded, lookahead, case.channels);
        let c_snr = snr(&input, &c_decoded, c_delay, case.channels);
        println!(
            "ENVELOPE rate={} channels={} mode={} bitrate={} ms={} native_snr={native_snr:.2} c_snr={c_snr:.2} parity={parity}",
            case.rate,
            case.channels,
            case.mode,
            case.bitrate,
            case.tenths as f64 / 10.0
        );
        // The repository waveform gate, unless libopus itself is below it.
        assert!(
            native_snr > 3.0 || native_snr >= c_snr,
            "{case:?} native {native_snr:.2} dB, C {c_snr:.2} dB"
        );
        if native_snr < c_snr {
            below.push((case, native_snr, c_snr));
        }
    }
    // Reported, not hidden: native low-rate SILK/hybrid/CELT waveform quality
    // is not yet at libopus's level everywhere.
    for (case, native, c) in &below {
        println!("BELOW_C {case:?} native={native:.2} c={c:.2}");
    }
}
