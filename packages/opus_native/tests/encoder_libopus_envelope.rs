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
        // 16 kbit/s, 20 ms: libopus widens this SILK decision to hybrid,
        // and so does Auto, which codes as libopus does.
        case(48000, 1, AUTO, 16_000, 20, HYBRID),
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
        packets.push(
            encoder
                .encode(&pcm)
                .unwrap_or_else(|error| panic!("{case:?} packet {}: {error}", packets.len())),
        );
    }
    packets.extend(
        encoder
            .finish()
            .unwrap_or_else(|error| panic!("{case:?} finish: {error}")),
    );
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

/// `OPUS_GET_LOOKAHEAD` of the pinned C reference encoder for `case` (see
/// `encoder_envelope_oracle.py`): Fs/400 at the restricted-low-delay
/// application used for explicit CELT, which the native encoder codes exactly
/// as libopus does there; Fs/400 + Fs/250 at the audio application otherwise.
const fn c_lookahead(case: Case) -> usize {
    if case.mode == CELT {
        (case.rate / 400) as usize
    } else {
        (case.rate / 400 + case.rate / 250) as usize
    }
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
                packet.len() == cbr_bytes(case.bitrate.max(500), case.tenths)
                    || toc_mode(packet) == SILK,
                "{case:?} packet is not libopus's CBR size"
            );
        }
        let decoded = native_decode(case, &packets);
        assert!(decoded.iter().any(|&x| x != 0), "{case:?}");
    }
}

#[test]
fn auto_reports_auto_and_follows_libopus_modes() {
    for (rate, frame_size, bitrate, mode) in [
        (SampleRate::Hz8000, 160, 16_000, EncoderMode::Silk),
        (SampleRate::Hz12000, 240, 16_000, EncoderMode::Silk),
        (SampleRate::Hz16000, 320, 16_000, EncoderMode::Silk),
        (SampleRate::Hz16000, 320, 64_000, EncoderMode::Celt),
        // libopus widens SILK to hybrid at 24/48 kHz where the bandwidth
        // allows it.
        (SampleRate::Hz48000, 960, 16_000, EncoderMode::Hybrid),
        // libopus codes 7 kbit/s as SILK; below the 6 kbit/s native SILK
        // floor (and libopus's 15-byte SILK minimum) both code CELT.
        (SampleRate::Hz48000, 960, 7_200, EncoderMode::Silk),
        (SampleRate::Hz48000, 960, 5_200, EncoderMode::Celt),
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
        // Like libopus's controls, runtime controls apply at any rate and
        // frame duration.
        let request = EncoderControl {
            bitrate: 64_000,
            bandwidth: Bandwidth::Fullband,
            mode: EncoderMode::Celt,
        };
        encoder.set_control(request).unwrap();
        assert_eq!(encoder.control().mode, EncoderMode::Celt);
        encoder.encode(&vec![0.0; frame_size]).unwrap();
        encoder.encode(&vec![0.0; frame_size]).unwrap();
        assert_eq!(
            encoder.active_mode(),
            EncoderMode::Celt,
            "{rate:?} {bitrate}"
        );
    }
    // libopus's lookahead at 48 kHz (Fs/400 + delay_compensation).
    let encoder = Encoder::new_auto(EncoderConfig::default()).unwrap();
    assert_eq!(encoder.lookahead(), 312);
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
    // would code CELT or SILK instead): SILK below 10 ms, hybrid below 10 ms
    // or at 8/12/16 kHz.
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
    // Every legal duration is otherwise accepted, as in libopus.
    for frame_size in [1920, 2880, 3840, 4800, 5760] {
        let config = EncoderConfig { frame_size, ..base };
        assert!(Encoder::new(config).is_ok());
        assert!(Encoder::new_silk(config).is_ok());
        assert!(Encoder::new_hybrid(config).is_ok());
        assert!(Encoder::new_auto(config).is_ok());
    }
}

#[test]
fn packets_without_room_for_celt_are_toc_only_like_libopus() {
    // 6 kbit/s at 2.5 ms is 1.875 bytes per packet: libopus emits PLC frames,
    // and CBR pads the TOC to the two-byte packet (code 3, one empty frame).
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
        assert_eq!(packet.len(), 2);
        // libopus's TOC: fullband CELT, 2.5 ms, code 3 with one frame and no
        // padding.
        assert_eq!(packet[0] & !4, 0xe3);
        assert_eq!(packet[1], 1);
        assert_eq!(packet[0] & 4 != 0, channels == Channels::Stereo);
        let mut decoder = Decoder::new(SampleRate::Hz48000, channels).unwrap();
        let mut pcm = vec![0; 120 * count];
        assert_eq!(decoder.decode(Some(&packet), &mut pcm, false).unwrap(), 120);
    }
}

/// Below libopus's stereo threshold (equivalent rate at most 16,281 for a
/// stream that starts stereo) CELT and hybrid code stereo input as a mono
/// stream of the downmix, as libopus does; above it they keep stereo.
#[test]
fn low_rate_stereo_codes_a_mono_downmix_like_libopus() {
    for (mode, bitrate, ms, mono) in [
        (HYBRID, 15_200, 20, true),
        (HYBRID, 17_600, 20, true),
        (HYBRID, 18_000, 20, false),
        (HYBRID, 15_000, 40, true),
        (HYBRID, 24_000, 10, false),
        (HYBRID, 15_200, 10, true),
        (HYBRID, 22_000, 10, true),
        (CELT, 1_000, 20, true),
        (CELT, 6_000, 20, true),
        (CELT, 17_600, 20, true),
        (CELT, 18_000, 20, false),
        (CELT, 3_000, 80, true),
        (CELT, 24_000, 10, false),
    ] {
        let case = timed(48000, 2, mode, bitrate, ms, mode);
        let input = speech(case.rate, 2, 0.3);
        let (packets, _) = encode(case, &input);
        for packet in &packets {
            assert_eq!(packet[0] & 4 == 0, mono, "{case:?}");
        }
        let encoder = encoder(case);
        assert_eq!(encoder.config().channels, Channels::Stereo, "{case:?}");
        let decoded = native_decode(case, &packets);
        if mono {
            // Both output channels carry the decoded downmix.
            assert!(decoded.as_chunks::<2>().0.iter().all(|[l, r]| l == r));
        }
        assert!(decoded.iter().any(|&x| x != 0), "{case:?}");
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

/// libopus's CBR packet size for a clamped request: the nearest byte.
const fn cbr_bytes(bitrate: u32, tenths: usize) -> usize {
    let rate12 = 120_000 / tenths;
    let bytes = (12 * bitrate as usize / 8 + rate12 / 2) / rate12;
    if bytes == 0 { 1 } else { bytes }
}

/// Pinned-C results for one stream.
struct Reference {
    /// C-decoded native packets.
    native: Vec<i16>,
    /// C-encoded, C-decoded input.
    c: Vec<i16>,
    tocs: Vec<u8>,
    /// C packet lengths.
    lengths: Vec<u32>,
    /// C packet frame counts.
    counts: Vec<u8>,
}

fn reference(case: Case, input: &[i16], packets: &[Vec<u8>]) -> (Vec<i16>, Vec<i16>, Vec<u8>) {
    let reference = reference_full(case, input, packets);
    (reference.native, reference.c, reference.tocs)
}

fn reference_full(case: Case, input: &[i16], packets: &[Vec<u8>]) -> Reference {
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
    let lengths = section(4)
        .as_chunks::<4>()
        .0
        .iter()
        .map(|s| u32::from_le_bytes(*s))
        .collect();
    let counts = section(1);
    Reference {
        native,
        c,
        tocs,
        lengths,
        counts,
    }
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
        let c_delay = c_lookahead(case);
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

/// Frames in a packet, from its TOC code (and code 3 frame-count byte).
fn frame_count(packet: &[u8]) -> usize {
    match packet[0] & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => usize::from(packet[1] & 63),
    }
}

/// Constituent frame duration in tenths of a millisecond, from the TOC.
const fn frame_tenths(toc: u8) -> usize {
    let config = (toc >> 3) as usize;
    match config {
        0..=11 => [100, 200, 400, 600][config & 3],
        12..=15 => [100, 200][config & 1],
        _ => [25, 50, 100, 200][config & 3],
    }
}

/// libopus's effective CBR bitrate for a packet size.
const fn cbr_bitrate(bytes: usize, tenths: usize) -> u32 {
    (bytes * (120_000 / tenths) * 8 / 12) as u32
}

const fn timed(rate: u32, channels: usize, mode: u32, bitrate: u32, ms: usize, toc: u32) -> Case {
    case(rate, channels, mode, bitrate, ms, toc)
}

/// Packets of 40..=120 ms: libopus splits CELT and hybrid into 20 ms frames
/// with code 1/3 framing; native SILK also uses 20 ms frames.
fn multiframe_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for ms in [40, 60, 80, 100, 120] {
        cases.extend([
            timed(48000, 1, CELT, 64_000, ms, CELT),
            timed(48000, 2, CELT, 128_000, ms, CELT),
            timed(16000, 1, CELT, 32_000, ms, CELT),
            timed(48000, 1, HYBRID, 32_000, ms, HYBRID),
            timed(48000, 2, HYBRID, 64_000, ms, HYBRID),
            timed(24000, 1, HYBRID, 24_000, ms, HYBRID),
            timed(48000, 2, AUTO, 128_000, ms, CELT),
            timed(16000, 1, AUTO, 16_000, ms, SILK),
            timed(16000, 1, SILK, 16_000, ms, SILK),
            timed(48000, 2, SILK, 32_000, ms, SILK),
        ]);
    }
    cases
}

fn decoded_duration(case: Case, packets: &[Vec<u8>], audible_expected: bool) {
    let size = config(case).frame_size;
    let mut decoder = Decoder::new(
        SampleRate::from_hz(case.rate).unwrap(),
        layout(case.channels),
    )
    .unwrap();
    let mut audible = false;
    for packet in packets {
        let mut pcm = vec![0; size * case.channels];
        assert_eq!(
            decoder.decode(Some(packet), &mut pcm, false).unwrap(),
            size,
            "{case:?}"
        );
        audible |= pcm.iter().any(|&x| x != 0);
    }
    assert_eq!(audible, audible_expected, "{case:?}");
}

#[test]
fn multiframe_packets_have_libopus_frame_counts_and_cbr_sizes() {
    for case in multiframe_cases() {
        let encoder = encoder(case);
        let expected = cbr_bytes(case.bitrate, case.tenths);
        if case.toc != SILK || case.bitrate <= 128_000 {
            assert_eq!(
                encoder.bitrate(),
                cbr_bitrate(expected, case.tenths),
                "{case:?}"
            );
        }
        let input = speech(case.rate, case.channels, 0.3);
        let (packets, _) = encode(case, &input);
        for packet in &packets {
            assert_eq!(toc_mode(packet), case.toc, "{case:?}");
            // Native SILK (the libopus core, at every input rate) frames
            // packets as libopus does: one SILK packet up to 60 ms, 80 ms as
            // 2 x 40, 100 ms as 5 x 20 and 120 ms as 2 x 60. Every other
            // constituent frame is 20 ms.
            let constituent = if case.toc == SILK {
                match case.tenths {
                    400 | 800 => 400,
                    600 | 1200 => 600,
                    _ => 200,
                }
            } else {
                200
            };
            assert_eq!(frame_count(packet), case.tenths / constituent, "{case:?}");
            assert_eq!(
                frame_tenths(packet[0]),
                constituent,
                "{case:?} constituent frames"
            );
            // libopus pads CBR packets of every mode with code 3; a single
            // SILK frame that fills the packet exactly needs no padding.
            assert_eq!(packet.len(), expected, "{case:?}");
            if case.tenths / constituent > 1 || packet[0] & 3 != 0 {
                assert_eq!(packet[0] & 3, 3, "{case:?}");
            }
        }
        decoded_duration(case, &packets, true);
    }
}

#[test]
fn cbr_packets_round_to_the_nearest_byte_like_libopus() {
    // Sizes confirmed against pinned libopus (see the ignored test below).
    for (case, bytes) in [
        (timed(48000, 1, CELT, 24_100, 0, CELT), 8),
        (timed(48000, 1, CELT, 16_200, 20, CELT), 41),
        (timed(48000, 1, CELT, 16_100, 20, CELT), 40),
        (timed(48000, 2, CELT, 33_000, 10, CELT), 41),
        (timed(48000, 1, HYBRID, 40_300, 20, HYBRID), 101),
        (timed(48000, 2, HYBRID, 33_000, 10, HYBRID), 41),
        (timed(48000, 1, CELT, 64_000, 60, CELT), 480),
        (timed(48000, 1, CELT, 64_100, 60, CELT), 481),
        (timed(48000, 1, CELT, 3_000, 80, CELT), 30),
        (timed(48000, 1, CELT, 2_000, 40, CELT), 10),
        (timed(48000, 1, CELT, 1_000, 60, CELT), 8),
    ] {
        let case = if case.tenths == 0 {
            Case { tenths: 25, ..case }
        } else {
            case
        };
        assert_eq!(cbr_bytes(case.bitrate, case.tenths), bytes, "{case:?}");
        let input = speech(case.rate, case.channels, 0.3);
        let (packets, _) = encode(case, &input);
        for packet in &packets {
            assert_eq!(packet.len(), bytes, "{case:?}");
        }
        // The 2 and 1 kbit/s requests are TOC-only (libopus PLC) packets.
        decoded_duration(case, &packets, case.bitrate > 2_000);
    }
    // Too small to code: TOC-only frames padded to the CBR size, with
    // libopus's code 1 (40 ms) and code 3 (60 ms and longer) framing.
    for (ms, bitrate, bytes, frames) in [(40, 2_000, 10, 2), (60, 1_000, 8, 3), (120, 2_000, 30, 6)]
    {
        let case = timed(48000, 1, CELT, bitrate, ms, CELT);
        let packet = encoder(case).encode(&vec![0.1; 48 * ms]).unwrap();
        assert_eq!(packet.len(), bytes, "{case:?}");
        assert_eq!(frame_count(&packet), frames, "{case:?}");
        // libopus's TOC: its initial fullband hybrid mode, 20 ms frames.
        assert_eq!(packet[0], 0x7b, "{case:?}");
        assert_eq!(packet[1] & 0x40, 0x40, "{case:?} padded");
        assert_eq!(packet.last(), Some(&0), "{case:?} zero padding");
    }
}

#[test]
fn bitrate_caps_and_floors_follow_libopus() {
    // CELT and hybrid accept up to 300 kbit/s per channel. A frame holds at
    // most 1,275 bytes after its TOC; libopus pads the rest of the packet.
    for mode in [CELT, HYBRID] {
        let case = timed(48000, 2, mode, 1_000_000, 20, mode);
        assert_eq!(encoder(case).bitrate(), 600_000, "{case:?}");
        let (packets, _) = encode(case, &speech(48000, 2, 0.2));
        for packet in &packets {
            assert_eq!(packet.len(), 1500, "{case:?}");
            assert_eq!(packet[0] & 3, 3, "{case:?}");
            assert_eq!(packet[1], 0x41, "{case:?} one padded frame");
            assert_eq!(toc_mode(packet), mode, "{case:?}");
        }
        decoded_duration(case, &packets, true);
        let case = timed(48000, 1, mode, 400_000, 10, mode);
        assert_eq!(encoder(case).bitrate(), 300_000, "{case:?}");
        let (packets, _) = encode(case, &speech(48000, 1, 0.2));
        assert!(packets.iter().all(|packet| packet.len() == 375), "{case:?}");
        decoded_duration(case, &packets, true);
    }
    // 40 ms stereo at 600 kbit/s: two maximal frames padded to 3,000 bytes.
    let case = timed(48000, 2, CELT, 600_000, 40, CELT);
    let (packets, _) = encode(case, &speech(48000, 2, 0.2));
    for packet in &packets {
        assert_eq!(packet.len(), 3000);
        assert_eq!(packet[1] & 0x3f, 2);
    }
    // libopus codes forced hybrid as SILK below a 15 kbit/s packet rate
    // (integer frame rate times CBR bits); the native floor is that packet.
    // Stereo input there is a mono stream, as in libopus, with the same
    // floor. 10 ms stereo streams have libopus's CBR size (the former
    // native 30-byte floor came from the native SILK search).
    for (ms, bytes) in [
        (10, 19),
        (20, 38),
        (40, 75),
        (60, 118),
        (80, 157),
        (120, 235),
    ] {
        for channels in [1, 2] {
            let case = timed(48000, channels, HYBRID, 1, ms, HYBRID);
            assert_eq!(
                encoder(case).bitrate(),
                cbr_bitrate(bytes, ms * 10),
                "{case:?}"
            );
            let (packets, _) = encode(case, &speech(48000, channels, 0.3));
            for packet in &packets {
                assert_eq!(packet.len(), bytes, "{case:?}");
                assert_eq!(toc_mode(packet), HYBRID, "{case:?}");
            }
            decoded_duration(case, &packets, true);
        }
    }
    for (bitrate, bytes) in [(22_400, 28), (22_800, 29)] {
        let case = timed(48000, 2, HYBRID, bitrate, 10, HYBRID);
        assert_eq!(encoder(case).bitrate(), cbr_bitrate(bytes, 100), "{case:?}");
        let (packets, _) = encode(case, &speech(48000, 2, 0.3));
        assert!(
            packets.iter().all(|packet| packet.len() == bytes),
            "{case:?}"
        );
    }
    // Native SILK floors: libopus's 5 kbit/s per channel from 20 ms (the
    // nearest CBR byte is 5.2 kbit/s at 20 ms); 10 ms needs 7.2/10.4 kbit/s.
    for (ms, mono, stereo) in [
        (10, 7_200, 10_400),
        (20, 5_200, 10_000),
        (60, 5_066, 10_000),
    ] {
        for (channels, floor) in [(1, mono), (2, stereo)] {
            for rate in [8000, 16000, 48000] {
                let case = timed(rate, channels, SILK, 1, ms, SILK);
                assert_eq!(encoder(case).bitrate(), floor, "{case:?}");
                let (packets, _) = encode(case, &speech(rate, channels, 0.3));
                for packet in &packets {
                    assert_eq!(packet.len(), cbr_bytes(floor, ms * 10), "{case:?}");
                }
                decoded_duration(case, &packets, true);
            }
        }
    }
}

/// Reviewed media (`MOOSICBOX_OPUS_QUALIFICATION_MEDIA`, see QUALIFICATION.md)
/// as 2 s of speech and music at the case's rate and layout. Speech is the
/// 8 kHz recording repeated to the rate; music is the 48 kHz recording
/// decimated (both encoders see the same samples).
fn media(rate: u32, channels: usize) -> Vec<(&'static str, Vec<i16>)> {
    let Some(directory) = std::env::var_os("MOOSICBOX_OPUS_QUALIFICATION_MEDIA") else {
        return Vec::new();
    };
    let wav = |name: &str| {
        let bytes = std::fs::read(std::path::Path::new(&directory).join(name)).unwrap();
        let data = bytes.windows(4).position(|w| w == b"data").unwrap();
        let length = u32::from_le_bytes(bytes[data + 4..data + 8].try_into().unwrap()) as usize;
        bytes[data + 8..data + 8 + length]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|s| i16::from_le_bytes(*s))
            .collect::<Vec<_>>()
    };
    let count = rate as usize * 2;
    let speech_source = wav("speech-osr-8k.wav");
    let speech: Vec<i16> = (0..count)
        .flat_map(|n| {
            let x = speech_source[8000 + n * 8000 / rate as usize];
            [x, (f32::from(x) * 0.8) as i16][..channels].to_vec()
        })
        .collect();
    let music_source = wav("music-carefree-30s.wav");
    let step = 48_000 / rate as usize;
    let music: Vec<i16> = (0..count)
        .flat_map(|n| {
            let frame = 96_000 + n * step;
            music_source[frame * 2..frame * 2 + channels].to_vec()
        })
        .collect();
    vec![("speech", speech), ("music", music)]
}

/// A pinned-C comparison: whether libopus forms the same packet sizes and
/// frame counts (it pads SILK CBR packets, raises nothing and frames
/// 40..=120 ms SILK as one or two 40/60 ms SILK frames except at 100 ms).
#[derive(Debug, Clone, Copy)]
struct Framed {
    case: Case,
    sizes: bool,
    counts: bool,
    /// TOC-only (libopus PLC) packets: the whole TOC byte must equal C's.
    plc: bool,
}

fn framing_cases() -> Vec<Framed> {
    let mut cases: Vec<Framed> = multiframe_cases()
        .into_iter()
        .map(|case| {
            // Native SILK uses 20 ms frames; libopus one 40/60 ms SILK frame
            // (two for 80/120 ms), so only 100 ms has its frame count.
            Framed {
                case,
                sizes: true,
                counts: case.toc != SILK || case.tenths == 1000,
                plc: false,
            }
        })
        .collect();
    let exact = |case| Framed {
        case,
        sizes: true,
        counts: true,
        plc: false,
    };
    let plc = |case| Framed {
        case,
        sizes: true,
        counts: true,
        plc: true,
    };
    cases.extend([
        // CBR rounding.
        exact(Case {
            tenths: 25,
            ..timed(48000, 1, CELT, 24_100, 0, CELT)
        }),
        exact(timed(48000, 1, CELT, 16_200, 20, CELT)),
        exact(timed(48000, 2, CELT, 33_000, 10, CELT)),
        exact(timed(48000, 1, HYBRID, 40_300, 20, HYBRID)),
        exact(timed(48000, 2, HYBRID, 33_000, 10, HYBRID)),
        exact(timed(48000, 1, CELT, 64_100, 60, CELT)),
        // Caps.
        exact(timed(48000, 2, CELT, 600_000, 20, CELT)),
        exact(timed(48000, 2, CELT, 600_000, 40, CELT)),
        exact(timed(48000, 1, CELT, 300_000, 10, CELT)),
        exact(timed(48000, 2, HYBRID, 600_000, 20, HYBRID)),
        exact(timed(48000, 2, HYBRID, 400_000, 10, HYBRID)),
        exact(timed(48000, 2, AUTO, 600_000, 20, CELT)),
        // Hybrid floors at exactly libopus's 15 kbit/s packet rate.
        exact(timed(48000, 1, HYBRID, 15_200, 20, HYBRID)),
        exact(timed(48000, 1, HYBRID, 15_200, 10, HYBRID)),
        exact(timed(48000, 2, HYBRID, 24_000, 10, HYBRID)),
        exact(timed(48000, 2, HYBRID, 15_200, 20, HYBRID)),
        exact(timed(48000, 1, HYBRID, 15_000, 40, HYBRID)),
        exact(timed(48000, 1, HYBRID, 15_733, 60, HYBRID)),
        // Low-rate stereo is a mono downmix stream, as in libopus.
        exact(timed(48000, 2, HYBRID, 15_200, 10, HYBRID)),
        exact(timed(48000, 2, HYBRID, 22_400, 10, HYBRID)),
        exact(timed(48000, 2, CELT, 1_000, 20, CELT)),
        exact(timed(48000, 2, CELT, 2_400, 20, CELT)),
        // TOC-only (libopus PLC) packets, short and multi-frame.
        plc(timed(48000, 1, CELT, 2_000, 40, CELT)),
        plc(timed(48000, 1, CELT, 1_000, 60, CELT)),
        plc(timed(48000, 2, CELT, 2_000, 120, CELT)),
        plc(timed(48000, 1, CELT, 1_000, 10, CELT)),
        plc(timed(48000, 2, CELT, 1_000, 10, CELT)),
        plc(Case {
            tenths: 25,
            ..timed(48000, 1, CELT, 6_000, 0, CELT)
        }),
        plc(timed(16000, 1, CELT, 1_000, 10, CELT)),
        exact(timed(48000, 1, CELT, 3_000, 80, CELT)),
    ]);
    // SILK floors: libopus's 5 kbit/s per channel from 20 ms, and the native
    // 10 ms minima. SILK packets are padded to the CBR size as in libopus.
    for rate in [8000, 16000, 48000] {
        for (channels, bitrate, ms) in [
            (1, 5_000, 20),
            (1, 5_000, 60),
            (2, 10_000, 20),
            (1, 7_200, 10),
            (2, 10_400, 10),
        ] {
            cases.push(Framed {
                case: timed(rate, channels, SILK, bitrate, ms, SILK),
                sizes: true,
                counts: ms <= 20,
                plc: false,
            });
        }
    }
    cases
}

#[test]
#[ignore = "requires explicit MOOSICBOX_OPUS_REFERENCE_ORACLE"]
fn framing_caps_floors_and_rounding_against_pinned_c() {
    let mut jobs = Vec::new();
    for framed in framing_cases() {
        let case = framed.case;
        jobs.push((framed, "synthetic", speech(case.rate, case.channels, 2.0)));
        for (kind, input) in media(case.rate, case.channels) {
            jobs.push((framed, kind, input));
        }
    }
    // Low-rate hybrid is far slower than real time: run streams in parallel.
    let workers = std::env::var("MOOSICBOX_OPUS_FRAMING_JOBS")
        .ok()
        .and_then(|jobs| jobs.parse().ok())
        .unwrap_or(8_usize);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((framed, kind, input)) = jobs.get(index) else {
                        break;
                    };
                    if let Err(failure) = framing_against_c(*framed, kind, input) {
                        failures.lock().unwrap().push(failure);
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    assert!(failures.is_empty(), "{failures:#?}");
}

fn framing_against_c(framed: Framed, kind: &str, input: &[i16]) -> Result<(), String> {
    let case = framed.case;
    let (packets, lookahead) = encode(case, input);
    let reference = reference_full(case, input, &packets);
    let native = native_decode(case, &packets);
    if native != reference.native {
        return Err(format!("{case:?} {kind}: native and C decoders differ"));
    }
    for (index, packet) in packets.iter().enumerate() {
        let Some(&c_length) = reference.lengths.get(index) else {
            break;
        };
        if framed.plc {
            // libopus writes its initial (hybrid, fullband) mode.
            if packet[0] != reference.tocs[index] {
                return Err(format!("{case:?} {kind}: packet {index} TOC"));
            }
        } else if toc_mode(packet) != case.toc {
            return Err(format!("{case:?} {kind}: packet {index} mode"));
        }
        let c_length = c_length as usize;
        if (framed.sizes && packet.len() != c_length) || packet.len() > c_length {
            return Err(format!(
                "{case:?} {kind}: packet {index} has {} bytes, C {c_length}",
                packet.len()
            ));
        }
        if framed.counts && frame_count(packet) != usize::from(reference.counts[index]) {
            return Err(format!("{case:?} {kind}: packet {index} frame count"));
        }
        // A single coded SILK or hybrid frame's padding code depends on its
        // coded length (code 0 when it fills the packet, else code 3), which
        // differs between encoders; framing of several frames must match.
        if framed.sizes
            && framed.counts
            && (case.toc == CELT || frame_count(packet) > 1)
            && packet[0] & 3 != reference.tocs[index] & 3
        {
            return Err(format!("{case:?} {kind}: packet {index} TOC code"));
        }
    }
    let c_delay = c_lookahead(case);
    let native_snr = snr(input, &reference.native, lookahead, case.channels);
    let c_snr = snr(input, &reference.c, c_delay, case.channels);
    println!(
        "FRAMING input={kind} rate={} channels={} mode={} bitrate={} ms={} bytes={} native_snr={native_snr:.2} c_snr={c_snr:.2}",
        case.rate,
        case.channels,
        case.mode,
        case.bitrate,
        case.tenths as f64 / 10.0,
        packets[1].len(),
    );
    // The repository waveform gate on every input: above 3 dB, or at least
    // pinned C's SNR on the same input and request.
    if native_snr > 3.0 || native_snr >= c_snr {
        Ok(())
    } else {
        Err(format!(
            "{case:?} {kind}: native {native_snr:.2} dB, C {c_snr:.2} dB"
        ))
    }
}

/// Difficult inputs at the native SILK floors: every frame must fit.
#[test]
fn silk_floors_fit_every_frame_of_difficult_input() {
    let inputs = |rate: u32, channels: usize| {
        let count = rate as usize * 3 / 10;
        let mut random = 0x9e37_79b9_u32;
        let mut noise = Vec::new();
        let mut chirp = Vec::new();
        let mut clicks = Vec::new();
        for n in 0..count {
            let t = n as f64 / f64::from(rate);
            let sweep = (std::f64::consts::TAU * 3000.0f64.mul_add(t * t, 100.0 * t)).sin();
            for channel in 0..channels {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                noise.push((random >> 16) as i16 / 10 * 9);
                chirp.push((sweep * if channel == 0 { 30_000.0 } else { -24_000.0 }) as i16);
                clicks.push(if n % 397 == channel { 32_000 } else { 0 });
            }
        }
        [
            noise,
            chirp,
            clicks,
            vec![0; count * channels],
            speech(rate, channels, 0.3),
        ]
    };
    for (ms, mono, stereo) in [
        (10, 7_200, 10_400),
        (20, 5_000, 10_000),
        (120, 5_000, 10_000),
    ] {
        for (channels, floor) in [(1, mono), (2, stereo)] {
            for rate in [8000, 16000, 48000] {
                let case = timed(rate, channels, SILK, floor, ms, SILK);
                for input in inputs(rate, channels) {
                    let (packets, _) = encode(case, &input);
                    assert!(
                        packets
                            .iter()
                            .all(|packet| packet.len() == cbr_bytes(floor, ms * 10)),
                        "{case:?}"
                    );
                }
            }
        }
    }
}
