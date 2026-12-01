//! Public-constructor floor qualification; no private configuration overrides.
//! Explicit tests require coordinator approval of the public bitrate policy.
use super::super::{Encoder, EncoderConfig};
use super::{completion, qualification};
use crate::SampleRate;

#[test]
#[ignore = "public constructor acceptance; requires reviewed media directory and pinned C oracle"]
fn public_practical_floor_media_matrix() {
    practical_floor_media_matrix();
}

fn practical_floor_media_matrix() {
    let scope = "public";
    let directory = std::env::var("MOOSICBOX_OPUS_QUALIFICATION_MEDIA").unwrap();
    let mut failures = Vec::new();
    let mut executed = 0;
    for kind in ["speech", "music"] {
        let source = reviewed_media(&directory, kind);
        for rate in [8000_u32, 12000, 16000] {
            for channels in [crate::Channels::Mono, crate::Channels::Stereo] {
                let count = super::super::channel_count(channels);
                let converted = candidate_media(
                    &source,
                    if kind == "speech" { 8000 } else { 48000 },
                    if kind == "speech" { 1 } else { 2 },
                    rate,
                    count,
                );
                for milliseconds in [10, 20, 40, 60] {
                    for mono_bitrate in [16_000, 32_000] {
                        let config = EncoderConfig {
                            sample_rate: SampleRate::from_hz(rate).unwrap(),
                            channels,
                            frame_size: rate as usize * milliseconds / 1000,
                            bitrate: mono_bitrate * count as u32,
                        };
                        for scale in [1.0_f32, 0.01] {
                            let case = format!(
                                "{kind}/{rate}/{count}/{milliseconds}/{}/{scale}",
                                config.bitrate
                            );
                            if std::env::var("MOOSICBOX_OPUS_SILK_CASE")
                                .is_ok_and(|filter| filter != case)
                            {
                                continue;
                            }
                            executed += 1;
                            eprintln!("{scope} SILK CASE START {case}");
                            if std::panic::catch_unwind(|| {
                                // No private overrides: constructor rejection is a
                                // failed public case.
                                let mut encoder = Encoder::new_silk(config).unwrap();
                                let input: Vec<f32> = converted
                                    .iter()
                                    .map(|&x| f32::from(x) / 32768.0 * scale)
                                    .collect();
                                qualify_stream(config, kind, &input, &mut encoder, Gate::Absolute);
                            })
                            .is_err()
                            {
                                failures.push((
                                    kind,
                                    rate,
                                    count,
                                    milliseconds,
                                    config.bitrate,
                                    scale,
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(executed > 0, "case filter matched no qualification cases");
    eprintln!(
        "{scope} SILK matrix executed={executed} failures={}",
        failures.len()
    );
    assert!(
        failures.is_empty(),
        "{scope} SILK matrix failures: {failures:?}"
    );
}

fn reviewed_media(directory: &str, kind: &str) -> Vec<i16> {
    // Reuse the qualification suite's fail-closed checksum and WAV verifier.
    // Decode only verified PCM; Python's wave reader does no media conversion.
    let script = format!("{}/test_runner/src", env!("CARGO_MANIFEST_DIR"));
    let output = std::process::Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args(["-c", "import sys,wave; sys.path.insert(0,sys.argv[1]); from qualification_inputs import verify_inputs; _,p=verify_inputs(sys.argv[2]); w=wave.open(str(p[sys.argv[3]]),'rb'); sys.stdout.buffer.write(w.readframes(w.getnframes()))", &script, directory, kind])
        .output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
        .stdout
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&x| i16::from_le_bytes(x))
        .collect()
}

fn candidate_media(
    input: &[i16],
    source_rate: u32,
    source_channels: usize,
    rate: u32,
    channels: usize,
) -> Vec<i16> {
    let mut planes = Vec::new();
    let lowband;
    let (input, source_rate) = if source_rate == 48000 {
        let mut converter = super::super::resample::SilkInput::new(source_channels, 48000).unwrap();
        let mut output = Vec::new();
        for chunk in input.chunks(960 * source_channels) {
            let mut padded: Vec<f32> = chunk.iter().map(|&x| f32::from(x) / 32768.0).collect();
            padded.resize(960 * source_channels, 0.0);
            output.extend(converter.process(&padded).unwrap());
        }
        output.extend(
            converter
                .process(&vec![0.0; 5760 * source_channels])
                .unwrap(),
        );
        lowband = output
            .iter()
            .map(|&x| (f64::from(x) * 32768.0).round().clamp(-32768.0, 32767.0) as i16)
            .collect::<Vec<_>>();
        (lowband.as_slice(), 16000)
    } else {
        (input, source_rate)
    };
    for channel in 0..channels {
        let mono: Vec<i16> = input
            .chunks_exact(source_channels)
            .map(|frame| {
                if channels == 1 && source_channels == 2 {
                    i32::from(frame[0]).midpoint(i32::from(frame[1])) as i16
                } else {
                    frame[channel % source_channels]
                }
            })
            .collect();
        let mut converter = crate::silk::resampler::SilkResampler::new(source_rate, rate).unwrap();
        let mut samples = Vec::new();
        for chunk in mono.chunks(source_rate as usize / 50) {
            let mut padded = chunk.to_vec();
            padded.resize(chunk.len().next_multiple_of(source_rate as usize / 1000), 0);
            samples.extend(converter.process(&padded).unwrap());
        }
        samples.extend(
            converter
                .process(&vec![0; source_rate as usize * 3 / 25])
                .unwrap(),
        );
        planes.push(samples);
    }
    (0..planes[0].len())
        .flat_map(|i| planes.iter().map(move |plane| plane[i]))
        .collect()
}

#[test]
#[ignore = "requires explicit pinned C oracle; verifies changed native stream without accepting a baseline"]
fn public_native_fingerprint_stream_c_parity() {
    let config = EncoderConfig {
        sample_rate: SampleRate::Hz16000,
        channels: crate::Channels::Mono,
        bitrate: 64_000,
        frame_size: 320,
    };
    let mut encoder = super::super::Encoder::new_silk(config).unwrap();
    let mut packets = Vec::new();
    let mut state = 0x1234_5678_u32;
    let mut source_pcm = Vec::new();
    for frame in 0..100 {
        let input: Vec<f32> = (0..320)
            .map(|index| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = i32::from(state.to_le_bytes()[3]) - 128;
                let position = (frame * 320 + index) % 256;
                let triangle = position.min(256 - position) - 64;
                let integer = i16::try_from(triangle * 128 + noise * 8).unwrap();
                source_pcm.extend_from_slice(&integer.to_le_bytes());
                f32::from(integer) / 32768.0
            })
            .collect();
        packets.push(encoder.encode(&input).unwrap());
    }
    let body_packets = packets.len();
    packets.extend(encoder.finish().unwrap());
    assert_eq!(packets.len(), 101);
    let mut decoder = crate::Decoder::new(config.sample_rate, config.channels).unwrap();
    let mut output = Vec::new();
    for packet in &packets {
        let mut pcm = vec![0_i16; 320];
        assert_eq!(decoder.decode(Some(packet), &mut pcm, false).unwrap(), 320);
        output.extend(pcm);
    }
    // Verify the complete stream, not a reset decoder applied only to its tail.
    qualification::compare_reference(config, &packets, &output);
    if let Some(directory) = std::env::var_os("MOOSICBOX_OPUS_SILK_PROVENANCE") {
        let directory = std::path::PathBuf::from(directory);
        std::fs::create_dir_all(&directory).unwrap();
        let mut wire = Vec::new();
        for packet in &packets {
            wire.extend_from_slice(&u32::try_from(packet.len()).unwrap().to_le_bytes());
            wire.extend_from_slice(packet);
        }
        std::fs::write(directory.join("silk-16000-1-100.packets"), wire).unwrap();
        std::fs::write(directory.join("silk-16000-1-100.input"), source_pcm).unwrap();
        let pcm: Vec<u8> = output
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        std::fs::write(directory.join("silk-16000-1-100.pcm"), pcm).unwrap();
    }
    eprintln!(
        "native SILK fingerprint stream C parity body_packets={body_packets} tail_packets={} samples={}",
        packets.len() - body_packets,
        output.len()
    );
}

#[test]
#[ignore = "requires explicit pinned C oracle; silence must remain within one LSB"]
fn public_silence_c_parity() {
    for sample_rate in [SampleRate::Hz8000, SampleRate::Hz12000, SampleRate::Hz16000] {
        for channels in [crate::Channels::Mono, crate::Channels::Stereo] {
            let count = super::super::channel_count(channels);
            let config = EncoderConfig {
                sample_rate,
                channels,
                frame_size: sample_rate as usize / 50,
                bitrate: if count == 1 { 48_000 } else { 96_000 },
            };
            let mut encoder = super::super::Encoder::new_silk(config).unwrap();
            let mut decoder = crate::Decoder::new(sample_rate, channels).unwrap();
            let mut packets = Vec::new();
            let mut output = Vec::new();
            for _ in 0..12 {
                let packet = encoder
                    .encode(&vec![0.0; config.frame_size * count])
                    .unwrap();
                let mut pcm = vec![0_i16; config.frame_size * count];
                assert_eq!(
                    decoder.decode(Some(&packet), &mut pcm, false).unwrap(),
                    config.frame_size
                );
                assert!(pcm.iter().all(|sample| sample.unsigned_abs() <= 1));
                packets.push(packet);
                output.extend(pcm);
            }
            qualification::compare_reference(config, &packets, &output);
        }
    }
}

#[test]
#[ignore = "public SILK bitrate boundary; requires pinned C oracle"]
fn public_floor_synthetic_matrix() {
    qualify_public_matrix(None);
}

#[test]
#[ignore = "public SILK bitrate boundary; requires speech WAV and pinned C oracle"]
fn public_floor_real_speech_matrix() {
    let speech = completion::completion_tests::read_speech_samples();
    qualify_public_matrix(Some(&speech));
}

#[test]
fn public_silk_bitrate_range() {
    for rate in [8000, 12000, 16000, 24000, 48000] {
        for channels in [crate::Channels::Mono, crate::Channels::Stereo] {
            for milliseconds in [10, 20, 40, 60, 80, 100, 120] {
                let config = EncoderConfig {
                    sample_rate: SampleRate::from_hz(rate).unwrap(),
                    channels,
                    frame_size: rate as usize * milliseconds / 1000,
                    bitrate: 16_000,
                };
                // Like libopus, requests are clamped to SILK's useful range
                // rather than rejected, and rounded to the nearest CBR byte;
                // only a zero bitrate is invalid.
                assert!(matches!(
                    super::super::Encoder::new_silk(EncoderConfig {
                        bitrate: 0,
                        ..config
                    }),
                    Err(crate::Error::InvalidArgument(_))
                ));
                // The floor itself is rounded to the nearest CBR byte.
                let size = milliseconds * 48;
                let floor = super::super::packet::cbr_bitrate(
                    super::super::packet::cbr_bytes(
                        super::super::silk_minimum_bitrate(channels, size),
                        size,
                    ),
                    size,
                );
                for (bitrate, effective) in [
                    (1, floor),
                    (12_000, floor.max(12_000)),
                    (15_999, floor.max(16_000)),
                    (16_000, 16_000),
                    (128_000, 128_000),
                    (128_001, 128_000),
                ] {
                    let encoder =
                        super::super::Encoder::new_silk(EncoderConfig { bitrate, ..config })
                            .unwrap();
                    assert_eq!(encoder.bitrate(), effective);
                }
            }
        }
    }
}

fn qualify_public_matrix(speech: Option<&[i16]>) {
    let filter = speech.and_then(|_| std::env::var("MOOSICBOX_OPUS_SILK_CASE").ok());
    let mut executed = 0;
    for rate in [8000, 12000, 16000, 24000, 48000] {
        let speech = speech.map(|input| convert_speech(input, rate));
        for channels in [crate::Channels::Mono, crate::Channels::Stereo] {
            for milliseconds in [10, 20, 40, 60] {
                let config = EncoderConfig {
                    sample_rate: SampleRate::from_hz(rate).unwrap(),
                    channels,
                    frame_size: rate as usize * milliseconds / 1000,
                    bitrate: 16_000,
                };
                let kinds: &[&str] = if speech.is_some() {
                    &["speech", "quiet_speech"]
                } else {
                    &[
                        "silence",
                        "quiet",
                        "noise",
                        "unequal",
                        "anticorrelated",
                        "loud_quiet",
                    ]
                };
                for &kind in kinds {
                    let count = super::super::channel_count(channels);
                    for &bitrate in if count == 1 {
                        &[16_000][..]
                    } else {
                        &[16_000, 24_000][..]
                    } {
                        let case = format!("{kind}/{rate}/{count}/{milliseconds}/{bitrate}");
                        if filter.as_ref().is_some_and(|selected| selected != &case) {
                            continue;
                        }
                        if speech.is_some() {
                            eprintln!("public speech SILK CASE START {case}");
                        }
                        qualify_public_case(
                            EncoderConfig { bitrate, ..config },
                            kind,
                            speech.as_deref(),
                        );
                        executed += 1;
                    }
                }
            }
        }
    }
    if speech.is_some() {
        assert_eq!(executed, if filter.is_some() { 1 } else { 120 });
        eprintln!("public speech SILK matrix executed={executed} failures=0");
    }
}

fn convert_speech(input: &[i16], rate: u32) -> Vec<i16> {
    if rate == 8000 {
        return input.to_vec();
    }
    let mut converter = crate::silk::resampler::SilkResampler::new(8000, rate).unwrap();
    let mut output = Vec::new();
    for chunk in input.chunks(960) {
        let mut padded = chunk.to_vec();
        padded.resize(chunk.len().next_multiple_of(8), 0);
        output.extend(converter.process(&padded).unwrap());
    }
    output.extend(converter.process(&[0; 960]).unwrap());
    output
}

fn qualify_public_case(config: EncoderConfig, kind: &str, speech: Option<&[i16]>) {
    let channels = super::super::channel_count(config.channels);
    let rate = config.sample_rate as usize;
    // Include real leading silence, transitions and the complete supplied asset.
    let length = speech.map_or(config.frame_size * 4, |samples| samples.len() - 31);
    let mut random = 1_u32;
    let mut input = Vec::with_capacity(length * channels);
    for i in 0..length {
        let tone = (std::f32::consts::TAU * 143.0 * i as f32 / rate as f32).sin();
        for channel in 0..channels {
            let sample = match kind {
                "speech" | "quiet_speech" => {
                    let scale = if kind == "quiet_speech" { 0.01 } else { 1.0 };
                    f32::from(speech.unwrap()[i + channel * 31]) / 32768.0 * scale
                }
                "silence" => 0.0,
                "quiet" => tone * 0.001,
                "noise" => {
                    random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    random as i32 as f32 / 2_147_483_648.0 * 0.18
                }
                "unequal" => tone * if channel == 0 { 0.2 } else { 0.002 },
                "anticorrelated" => tone * if channel == 0 { 0.2 } else { -0.2 },
                "loud_quiet" => tone * if i < length / 2 { 0.2 } else { 0.001 },
                _ => unreachable!(),
            };
            input.push(sample);
        }
    }
    let mut encoder = super::super::Encoder::new_silk(config).unwrap();
    // The synthetic matrix is gated relative to pinned C everywhere; real
    // speech only where native misses the absolute bar.
    qualify_stream(
        config,
        kind,
        &input,
        &mut encoder,
        if speech.is_none() {
            Gate::CRelative
        } else {
            Gate::CRelativeOnMiss
        },
    );
}

#[test]
#[ignore = "requires explicit pinned C oracle; same-rate SILK must match libopus packets"]
fn public_silk_core_packets_match_c() {
    // The native SILK core reproduces pinned libopus's SILK encoder (forced
    // SILK, CBR, audio application, at most wideband) bit for bit wherever no
    // native deviation applies, including 24/48 kHz input it resamples: mono
    // input that is not digital silence, and stereo above libopus's
    // mono-stream threshold, at rates where libopus keeps the full internal
    // bandwidth (it narrows 12/16 kHz input below about 10 kbit/s). Flush
    // packets and media are covered by `public_silk_core_media_packets_match_c`.
    let mut failures = Vec::new();
    for (rate, sample_rate) in [
        (8000_usize, SampleRate::Hz8000),
        (12000, SampleRate::Hz12000),
        (16000, SampleRate::Hz16000),
        (24000, SampleRate::Hz24000),
        (48000, SampleRate::Hz48000),
    ] {
        for (channels, bitrates) in [
            (crate::Channels::Mono, &[16_000_u32, 32_000][..]),
            (crate::Channels::Stereo, &[48_000][..]),
        ] {
            let count = super::super::channel_count(channels);
            for milliseconds in [10, 20, 40, 60] {
                for &bitrate in bitrates {
                    for kind in ["noise", "quiet", "loud_quiet"] {
                        let config = EncoderConfig {
                            sample_rate,
                            channels,
                            frame_size: rate * milliseconds / 1000,
                            bitrate,
                        };
                        let length = config.frame_size * 4;
                        let mut random = 1_u32;
                        let mut input = Vec::with_capacity(length * count);
                        for i in 0..length {
                            let tone =
                                (std::f32::consts::TAU * 143.0 * i as f32 / rate as f32).sin();
                            for channel in 0..count {
                                input.push(match kind {
                                    "noise" => {
                                        random = random
                                            .wrapping_mul(1_664_525)
                                            .wrapping_add(1_013_904_223);
                                        random as i32 as f32 / 2_147_483_648.0 * 0.18
                                    }
                                    "quiet" => tone * 0.001,
                                    _ => {
                                        tone * if i < length / 2 { 0.2 } else { 0.001 }
                                            * [1.0, 0.7][channel]
                                    }
                                });
                            }
                        }
                        let reference = qualification::reference_packets(config, &input);
                        let mut encoder = super::super::Encoder::new_silk(config).unwrap();
                        encoder.set_silk_mid_only(false);
                        let packets: Vec<Vec<u8>> = input
                            .chunks(config.frame_size * count)
                            .map(|chunk| encoder.encode(chunk).unwrap())
                            .collect();
                        for (index, packet) in packets.iter().enumerate() {
                            if reference.get(index) != Some(packet) {
                                failures.push(format!(
                                    "{kind}/{rate}/{count}/{milliseconds}/{bitrate} packet {index}"
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "packets differing from pinned C: {failures:?}"
    );
}

/// Packets of `input` from the native SILK encoder and pinned C, including
/// the flush packets that carry libopus's lookahead out (both encoders get
/// the same zero padding).
fn core_and_reference_packets(
    config: EncoderConfig,
    input: &[f32],
) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let (packets, reference, _) = core_and_reference_stream(config, input);
    (packets, reference)
}

/// Native packets, C packets and the native departure flags.
type CoreStreamComparison = (Vec<Vec<u8>>, Vec<Vec<u8>>, Option<Vec<bool>>);

/// [`core_and_reference_packets`], with whether each native packet left
/// libopus's coding by an approved departure (the ranked full-width stereo
/// stream, or the 10 ms low-rate stereo regime's other candidates); `None`
/// when the configuration is not coded by the libopus core. The native
/// encoder codes libopus's own stereo frames (its 24/48 kHz mid-only layout
/// turned off).
fn core_and_reference_stream(config: EncoderConfig, input: &[f32]) -> CoreStreamComparison {
    let reference = qualification::reference_packets(config, input);
    let (packets, departed) = core_stream(config, input, false);
    (packets, reference, departed)
}

/// Native packets of `input` with libopus's zero-padded flush packets, with
/// or without the 24/48 kHz mid-only stereo layout, and whether each packet
/// left libopus's coding by another approved departure (`None` when the core
/// does not code the configuration).
fn core_stream(
    config: EncoderConfig,
    input: &[f32],
    mid_only_ranking: bool,
) -> (Vec<Vec<u8>>, Option<Vec<bool>>) {
    let count = super::super::channel_count(config.channels);
    let rate = config.sample_rate as usize;
    let length = input.len() / count;
    let frames = (length + rate / 400 + rate / 250).div_ceil(config.frame_size);
    let mut padded = input.to_vec();
    padded.resize(frames * config.frame_size * count, 0.0);
    let mut encoder = Encoder::new_silk(config).unwrap();
    if !mid_only_ranking {
        encoder.set_silk_mid_only(false);
    }
    let mut ranked = Vec::new();
    let mut packets = Vec::new();
    for chunk in padded.chunks(config.frame_size * count) {
        packets.push(encoder.encode(chunk).unwrap());
        ranked.push(encoder.silk_departed());
    }
    (packets, Some(ranked))
}

#[test]
#[ignore = "requires explicit pinned C oracle and reviewed media; same-rate SILK must match libopus packets"]
#[allow(clippy::too_many_lines)] // One table of oracle cases.
fn public_silk_core_media_packets_match_c() {
    // Two seconds of reviewed speech and music at 8/12/16 kHz and, resampled
    // by the core as silk_Encode resamples, 24/48 kHz, flush packets included,
    // at 10/20/40/60 ms; a 60 ms rate that is not a whole number of 3-byte steps
    // (21 kbit/s, also at 120 ms); 80/100/120 ms packets; stereo below
    // libopus's mono-stream threshold; and rates near the lowest at which
    // libopus keeps the full internal bandwidth. (10 ms 12/16 kHz stereo
    // below the threshold takes the 10 ms low-rate regime, an approved
    // deviation, and is not listed.)
    // Below the stereo threshold the native ranking may code a full-width
    // stereo stream where libopus codes mono (an approved deviation): such
    // a stream is compared up to its first packet the encoder reports as
    // ranked stereo, and exactly the streams in `EXPECTED_RANKED` may rank.
    // Native's packets are compared with its 24/48 kHz mid-only stereo layout
    // turned off; with it on, exactly the streams in `EXPECTED_MID_ONLY`
    // differ (an approved deviation).
    const EXPECTED_RANKED: [&str; 17] = [
        "music/8000/2/10/16000",
        "music/8000/2/10/18000",
        "music/8000/2/20/16000",
        "music/8000/2/40/16000",
        "music/8000/2/60/16000",
        "music/12000/2/20/16000",
        "music/12000/2/40/16000",
        "music/12000/2/60/16000",
        "music/16000/2/20/16000",
        "music/16000/2/40/16000",
        "music/16000/2/60/16000",
        "music/24000/2/20/16000",
        "music/24000/2/40/16000",
        "music/24000/2/60/16000",
        "music/48000/2/20/16000",
        "music/48000/2/40/16000",
        "music/48000/2/60/16000",
    ];
    // 24/48 kHz stereo speech (equal channels) and 10 ms music at 48 kbit/s.
    const EXPECTED_MID_ONLY: [&str; 16] = [
        "speech/24000/2/10/48000",
        "speech/24000/2/20/48000",
        "speech/24000/2/40/48000",
        "speech/24000/2/60/48000",
        "speech/24000/2/80/48000",
        "speech/24000/2/100/48000",
        "speech/24000/2/120/48000",
        "speech/48000/2/10/48000",
        "speech/48000/2/20/48000",
        "speech/48000/2/40/48000",
        "speech/48000/2/60/48000",
        "speech/48000/2/80/48000",
        "speech/48000/2/100/48000",
        "speech/48000/2/120/48000",
        "music/24000/2/10/48000",
        "music/48000/2/10/48000",
    ];
    let directory = std::env::var("MOOSICBOX_OPUS_QUALIFICATION_MEDIA").unwrap();
    let mut failures = Vec::new();
    let mut compared = 0;
    let mut ranked = Vec::new();
    let mut mid_only = Vec::new();
    for kind in ["speech", "music"] {
        let source = reviewed_media(&directory, kind);
        for rate in [8000_usize, 12000, 16000, 24000, 48000] {
            for channels in [crate::Channels::Mono, crate::Channels::Stereo] {
                let count = super::super::channel_count(channels);
                let converted = candidate_media(
                    &source,
                    if kind == "speech" { 8000 } else { 48000 },
                    if kind == "speech" { 1 } else { 2 },
                    rate as u32,
                    count,
                );
                let input: Vec<f32> = converted[..2 * rate * count]
                    .iter()
                    .map(|&x| f32::from(x) / 32768.0)
                    .collect();
                let mut cases: Vec<(usize, u32)> = match (count, rate) {
                    (1, 8000) => vec![(10, 11_000), (10, 16_000), (10, 32_000)],
                    (1, 12000) => vec![(10, 14_000), (10, 16_000), (10, 32_000)],
                    (1, _) => vec![(10, 20_000), (10, 32_000)],
                    (_, 8000) => vec![(10, 16_000), (10, 18_000), (10, 48_000)],
                    (_, _) => vec![(10, 48_000)],
                };
                for milliseconds in [20, 40, 60] {
                    let bitrates: &[u32] = match (count, rate) {
                        (1, 8000) => &[7_000, 16_000, 32_000],
                        (1, 12000) => &[11_000, 16_000, 32_000],
                        (1, _) => &[13_000, 16_000, 32_000],
                        (_, _) => &[16_000, 18_000, 48_000],
                    };
                    cases.extend(bitrates.iter().map(|&bitrate| (milliseconds, bitrate)));
                }
                if count == 1 {
                    cases.push((60, 21_000));
                    cases.push((120, 21_000));
                }
                // Long packets: libopus splits 80/100/120 ms into 2 x 40,
                // 5 x 20 and 2 x 60 ms frames.
                for milliseconds in [80, 100, 120] {
                    cases.push((milliseconds, 24_000 * count as u32));
                }
                for (milliseconds, bitrate) in cases {
                    let config = EncoderConfig {
                        sample_rate: SampleRate::from_hz(rate as u32).unwrap(),
                        channels,
                        frame_size: rate * milliseconds / 1000,
                        bitrate,
                    };
                    let case = format!("{kind}/{rate}/{count}/{milliseconds}/{bitrate}");
                    let (packets, reference, ranked_packets) =
                        core_and_reference_stream(config, &input);
                    let Some(ranked_packets) = ranked_packets else {
                        failures.push(format!("{case}: not coded by the libopus core"));
                        continue;
                    };
                    compared += 1;
                    if core_stream(config, &input, true).0 != packets {
                        mid_only.push(case.clone());
                    }
                    if packets.len() != reference.len() {
                        failures.push(format!(
                            "{case}: {} packets, C {}",
                            packets.len(),
                            reference.len()
                        ));
                        continue;
                    }
                    for (index, (packet, expected)) in packets.iter().zip(&reference).enumerate() {
                        if packet == expected {
                            continue;
                        }
                        if ranked_packets[index] && packet[0] & 4 != 0 && expected[0] & 4 == 0 {
                            ranked.push(case.clone());
                        } else {
                            failures.push(format!("{case} packet {index}"));
                        }
                        break;
                    }
                }
            }
        }
    }
    eprintln!(
        "SILK core media: {compared} streams, ranked stereo {ranked:?}, mid-only stereo {mid_only:?}"
    );
    assert_eq!(
        mid_only, EXPECTED_MID_ONLY,
        "streams taking the mid-only layout"
    );
    assert!(
        failures.is_empty(),
        "packets differing from pinned C: {failures:?}"
    );
    assert_eq!(ranked, EXPECTED_RANKED, "streams taking the stereo ranking");
    let failures = narrowed_and_resampled_core_failures(&directory);
    assert!(
        failures.is_empty(),
        "narrowed or resampled packets differing from pinned C: {failures:?}"
    );
}

/// Part of [`public_silk_core_media_packets_match_c`]: the streams differing
/// from pinned C among requests where libopus narrows SILK below the input
/// rate (8 kHz internal for 12/16 kHz input near the floors) and 24/48 kHz
/// input (resampled to 8/16 kHz): one second of reviewed speech and music,
/// flush packets included. Stereo streams compare up to their first packet
/// the encoder reports as a departure.
fn narrowed_and_resampled_core_failures(directory: &str) -> Vec<String> {
    let mut failures = Vec::new();
    let mut compared = Vec::new();
    for kind in ["speech", "music"] {
        let source = reviewed_media(directory, kind);
        for rate in [12000_usize, 16000, 24000, 48000] {
            for channels in [crate::Channels::Mono, crate::Channels::Stereo] {
                let count = super::super::channel_count(channels);
                let converted = candidate_media(
                    &source,
                    if kind == "speech" { 8000 } else { 48000 },
                    if kind == "speech" { 1 } else { 2 },
                    rate as u32,
                    count,
                );
                let input: Vec<f32> = converted[..rate * count]
                    .iter()
                    .map(|&x| f32::from(x) / 32768.0)
                    .collect();
                let bitrates: &[u32] = if count == 1 {
                    &[5_000, 6_000, 7_200, 9_000, 11_000, 14_000]
                } else {
                    &[10_000, 10_400, 12_000, 14_000]
                };
                for milliseconds in [10, 20, 40, 60, 120] {
                    for &bitrate in bitrates {
                        if milliseconds == 10 && bitrate < [7_200, 10_400][count - 1] {
                            continue;
                        }
                        let config = EncoderConfig {
                            sample_rate: SampleRate::from_hz(rate as u32).unwrap(),
                            channels,
                            frame_size: rate * milliseconds / 1000,
                            bitrate,
                        };
                        let case = format!("{kind}/{rate}/{count}/{milliseconds}/{bitrate}");
                        let (packets, reference, ranked) =
                            core_and_reference_stream(config, &input);
                        let Some(ranked) = ranked else {
                            continue;
                        };
                        compared.push(case.clone());
                        if packets.len() != reference.len() {
                            failures.push(format!("{case}: packet count"));
                            continue;
                        }
                        if let Some(index) = packets
                            .iter()
                            .zip(&reference)
                            .position(|(packet, expected)| packet != expected)
                            && !ranked[index]
                        {
                            failures.push(format!("{case} packet {index}"));
                        }
                    }
                }
            }
        }
    }
    eprintln!("SILK core narrowed/resampled: {} streams", compared.len());
    for rate in [12000, 16000, 24000, 48000] {
        assert!(
            compared
                .iter()
                .any(|case| case.contains(&format!("/{rate}/"))),
            "no {rate} Hz stream is coded by the core"
        );
    }
    failures
}

#[test]
#[ignore = "requires explicit pinned C oracle; same-rate SILK must match libopus packets"]
fn public_silk_core_stereo_tone_into_silence_matches_c() {
    // An L = -R tone that ends on a frame boundary, then digital silence: the
    // first silent input frame still codes the tone's last 5 ms, so it gets
    // libopus's coding (no silence deviation), and its packet equals C's.
    // Later, wholly silent frames take the digital-silence deviation.
    for (rate, sample_rate) in [
        (8000_usize, SampleRate::Hz8000),
        (16000, SampleRate::Hz16000),
        (24000, SampleRate::Hz24000),
        (48000, SampleRate::Hz48000),
    ] {
        for milliseconds in [10, 20, 60] {
            let config = EncoderConfig {
                sample_rate,
                channels: crate::Channels::Stereo,
                frame_size: rate * milliseconds / 1000,
                bitrate: 48_000,
            };
            let tone_frames = 600 / milliseconds;
            let mut input = Vec::new();
            for i in 0..config.frame_size * tone_frames {
                let tone = 0.3 * (std::f32::consts::TAU * 440.0 * i as f32 / rate as f32).sin();
                input.extend([tone, -tone]);
            }
            input.resize(input.len() * 2, 0.0);
            let (packets, reference) = core_and_reference_packets(config, &input);
            assert_eq!(
                packets[..=tone_frames],
                reference[..=tone_frames],
                "{rate}/{milliseconds}: tone and first silent frame"
            );
        }
    }
}

/// How [`qualify_stream`] gates a stream.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gate {
    /// No decoded clipping and over 3 dB per channel.
    Absolute,
    /// No decoded clipping; per channel over 3 dB or at least pinned C's SNR
    /// on the same input and configuration, with C's SNR recorded for every
    /// channel (the synthetic matrix, audited by `qualification_ci.py`).
    CRelative,
    /// Like-for-like with pinned C only where native misses the absolute
    /// bar (the extended and real-speech matrices): decoded clipping passes where pinned C
    /// clips at least as many samples, and a channel at or under 3 dB where
    /// it is at least C's SNR. (10 ms 24 kbit/s 16 kHz stereo music codes
    /// the same packets as pinned C, which clip and reach 2.1/0.8 dB.)
    CRelativeOnMiss,
}

fn qualify_stream(
    config: EncoderConfig,
    kind: &str,
    input: &[f32],
    encoder: &mut super::super::Encoder,
    gate: Gate,
) {
    let channels = super::super::channel_count(config.channels);
    let rate = config.sample_rate as usize;
    let delay = encoder.lookahead();
    let mut packets = Vec::new();
    for chunk in input.chunks(config.frame_size * channels) {
        let mut padded = chunk.to_vec();
        padded.resize(config.frame_size * channels, 0.0);
        let packet = encoder.encode(&padded).unwrap();
        packets.push(packet);
    }
    let tail = encoder.finish().unwrap();
    assert_eq!(tail.len(), delay.div_ceil(config.frame_size));
    packets.extend(tail);
    assert_eq!(encoder.finish().unwrap(), [] as [Vec<u8>; 0]);
    let mut decoder = crate::Decoder::new(config.sample_rate, config.channels).unwrap();
    let mut output = Vec::new();
    for (frame, packet) in packets.iter().enumerate() {
        assert_eq!(
            crate::toc::Toc::parse(packet[0]).configuration().mode,
            crate::OpusMode::SilkOnly
        );
        assert!(packet.len() * rate * 8 <= config.bitrate as usize * config.frame_size);
        let mut pcm = vec![0_i16; config.frame_size * channels];
        assert_eq!(
            decoder.decode(Some(packet), &mut pcm, false).unwrap(),
            config.frame_size
        );
        if let Some(index) = pcm.iter().position(|&x| x == i16::MIN || x == i16::MAX) {
            eprintln!(
                "SILK decoded clip config={config:?} kind={kind} frame={frame} sample={index} value={}",
                pcm[index]
            );
        }
        output.extend(pcm);
    }
    qualification::compare_reference(config, &packets, &output);
    gate_stream(config, kind, input, &output, delay, gate);
}

/// Gate the decoded stream `output`, which lags `input` by `delay` samples.
/// At 24/48 kHz pinned C is capped at wideband, as explicit SILK is, so its
/// SILK is compared with C's SILK.
fn gate_stream(
    config: EncoderConfig,
    kind: &str,
    input: &[f32],
    output: &[i16],
    delay: usize,
    gate: Gate,
) {
    let channels = super::super::channel_count(config.channels);
    let length = input.len() / channels;
    let aligned = &output[delay * channels..(delay + length) * channels];
    let clipped = |pcm: &[i16]| {
        pcm.iter()
            .filter(|&&x| x == i16::MIN || x == i16::MAX)
            .count()
    };
    let native_clipped = clipped(aligned);
    let mut reference = None;
    let mut pinned = || {
        reference
            .get_or_insert_with(|| qualification::reference_reconstruction(config, input))
            .clone()
    };
    if gate == Gate::CRelativeOnMiss && native_clipped > 0 {
        // Like-for-like with pinned C: decoded clipping passes only where
        // pinned libopus, coding the same input and configuration, clips at
        // least as many samples.
        let reference_clipped = clipped(&pinned());
        eprintln!(
            "public SILK C-RELATIVE clipping {config:?} kind={kind} native={native_clipped} reference={reference_clipped}"
        );
        assert!(
            native_clipped <= reference_clipped,
            "clipping {config:?} {kind}: {native_clipped} samples, pinned C {reference_clipped}"
        );
    } else {
        assert_eq!(native_clipped, 0, "clipping {config:?} {kind}");
    }
    if kind == "silence" {
        assert!(
            output.iter().all(|&x| x.unsigned_abs() <= 1),
            "silence {config:?}"
        );
        return;
    }
    let start = if kind == "loud_quiet" { length / 2 } else { 0 };
    // Approved C-relative gate: where pinned libopus itself misses the
    // absolute bar on a channel, native passes that channel when it is not
    // worse than C on the same input and configuration. Where C reaches the
    // bar, native must too (native >= C > 3 dB, or native > 3 dB).
    // Per-channel gates prevent a loud channel from hiding a muted quiet one.
    for channel in 0..channels {
        let snr = channel_snr(input, aligned, channels, channel, start);
        eprintln!("public SILK {config:?} kind={kind} channel={channel} snr={snr}");
        if gate == Gate::CRelative || (gate == Gate::CRelativeOnMiss && snr <= 3.0) {
            let reference_snr = channel_snr(input, &pinned(), channels, channel, start);
            eprintln!(
                "public SILK C-RELATIVE {config:?} kind={kind} channel={channel} native_snr={snr} reference_snr={reference_snr} threshold=3"
            );
            assert!(
                snr > 3.0 || snr >= reference_snr,
                "public SILK {config:?} kind={kind} channel={channel} snr={snr} below 3 dB and pinned C {reference_snr}"
            );
            continue;
        }
        assert!(
            snr > 3.0,
            "public SILK {config:?} kind={kind} channel={channel} snr={snr}"
        );
    }
}

fn channel_snr(
    input: &[f32],
    output: &[i16],
    channels: usize,
    channel: usize,
    start: usize,
) -> f64 {
    let mut signal = 0.0_f64;
    let mut error = 0.0_f64;
    for (x, y) in input[start * channels..]
        .chunks_exact(channels)
        .zip(output[start * channels..].chunks_exact(channels))
    {
        let x = f64::from(x[channel]);
        let difference = x - f64::from(y[channel]) / 32768.0;
        signal = x.mul_add(x, signal);
        error = difference.mul_add(difference, error);
    }
    10.0 * (signal / error).log10()
}

#[test]
fn public_native_silk_floor_boundaries_and_packet_modes() {
    for sample_rate in [
        SampleRate::Hz8000,
        SampleRate::Hz12000,
        SampleRate::Hz16000,
        SampleRate::Hz24000,
        SampleRate::Hz48000,
    ] {
        for channels in [crate::Channels::Mono, crate::Channels::Stereo] {
            let count = super::super::channel_count(channels);
            let minimum = 16_000;
            for milliseconds in [10, 20, 40, 60] {
                let config = EncoderConfig {
                    sample_rate,
                    channels,
                    frame_size: sample_rate as usize * milliseconds / 1000,
                    bitrate: minimum,
                };
                // Out-of-range requests clamp, as in libopus.
                assert_eq!(
                    super::super::Encoder::new_silk(EncoderConfig {
                        bitrate: minimum - 1,
                        ..config
                    })
                    .unwrap()
                    .bitrate(),
                    // 15,999 bit/s rounds to the 16,000 bit/s CBR packet size.
                    minimum.max(super::super::silk_minimum_bitrate(
                        channels,
                        milliseconds * 48
                    ))
                );
                assert_eq!(
                    super::super::Encoder::new_silk(EncoderConfig {
                        bitrate: 128_001,
                        ..config
                    })
                    .unwrap()
                    .bitrate(),
                    128_000
                );
                let mut encoder = super::super::Encoder::new_silk(config).unwrap();
                let mut packets = vec![
                    encoder
                        .encode(&vec![0.0; config.frame_size * count])
                        .unwrap(),
                ];
                packets.extend(encoder.finish().unwrap());
                for packet in packets {
                    assert_eq!(
                        crate::toc::Toc::parse(packet[0]).configuration().mode,
                        crate::OpusMode::SilkOnly
                    );
                }
            }
        }
    }
}

/// The reviewed media at `rate` and `channels`, converted deterministically:
/// integer libopus resamplers, so that every platform encodes identical PCM
/// (the runner's `FFmpeg` swresample differed between x64 and arm64). The
/// 8 kHz speech goes up through the SILK decoder resampler; the 48 kHz music
/// keeps its full band at 48 kHz and halves to 24 kHz with
/// `silk_resampler_down2`. A mono output averages stereo input; a stereo
/// output duplicates mono input.
#[allow(clippy::needless_range_loop)]
fn fullband_candidate_media(directory: &str, kind: &str, rate: u32, channels: usize) -> Vec<i16> {
    let (source_rate, source_channels) = if kind == "speech" {
        (8000, 1)
    } else {
        (48000, 2)
    };
    let source = reviewed_media(directory, kind);
    let planes: Vec<Vec<i16>> = (0..source_channels)
        .map(|channel| {
            let plane: Vec<i16> = source
                .iter()
                .skip(channel)
                .step_by(source_channels)
                .copied()
                .collect();
            match (source_rate, rate) {
                (from, to) if from == to => plane,
                (48000, 24000) => {
                    let mut state = [0_i32; 2];
                    let mut output = vec![0_i16; plane.len() / 2];
                    crate::encoder::silk_fix::resampler_down2(&mut state, &mut output, &plane);
                    output
                }
                (8000, to) => {
                    let mut converter =
                        crate::silk::resampler::SilkResampler::new(8000, to).unwrap();
                    let mut output = Vec::new();
                    for chunk in plane.chunks(80) {
                        let mut block = chunk.to_vec();
                        block.resize(80, 0);
                        output.extend(converter.process(&block).unwrap());
                    }
                    output
                }
                (from, to) => panic!("no deterministic {from} -> {to} Hz media conversion"),
            }
        })
        .collect();
    let length = planes[0].len();
    let mut output = Vec::with_capacity(length * channels);
    for i in 0..length {
        for channel in 0..channels {
            output.push(match (source_channels, channels) {
                (2, 1) => ((i32::from(planes[0][i]) + i32::from(planes[1][i])) >> 1) as i16,
                (1, _) => planes[0][i],
                _ => planes[channel][i],
            });
        }
    }
    output
}

#[test]
#[ignore = "explicit fullband converted/native below-floor public qualification; frozen oracle and reviewed media"]
fn public_extended_floor_media_matrix() {
    let directory = std::env::var("MOOSICBOX_OPUS_QUALIFICATION_MEDIA").unwrap();
    let filter = std::env::var("MOOSICBOX_OPUS_SILK_CASE").ok();
    let mut executed = 0;
    let mut failures = Vec::new();
    for kind in ["speech", "music"] {
        for rate in [8000_u32, 12000, 16000, 24000, 48000] {
            for channels in [crate::Channels::Mono, crate::Channels::Stereo] {
                if rate <= 16000 && channels == crate::Channels::Mono {
                    continue;
                }
                for milliseconds in [10, 20, 40, 60] {
                    for bitrate in [16_000, 24_000, 32_000, 48_000, 64_000] {
                        if rate <= 16000 && bitrate > 24_000 {
                            continue;
                        }
                        for scale in [1.0_f32, 0.01] {
                            let case = format!(
                                "{kind}/{rate}/{}/{milliseconds}/{bitrate}/{scale}",
                                super::super::channel_count(channels)
                            );
                            if filter.as_ref().is_some_and(|f| f != &case) {
                                continue;
                            }
                            executed += 1;
                            eprintln!("public extended SILK CASE START {case}");
                            if std::panic::catch_unwind(|| {
                                let count = super::super::channel_count(channels);
                                let source = if rate > 16000 {
                                    fullband_candidate_media(&directory, kind, rate, count)
                                } else {
                                    candidate_media(
                                        &reviewed_media(&directory, kind),
                                        if kind == "speech" { 8000 } else { 48000 },
                                        if kind == "speech" { 1 } else { 2 },
                                        rate,
                                        count,
                                    )
                                };
                                let config = EncoderConfig {
                                    sample_rate: match rate {
                                        8000 => SampleRate::Hz8000,
                                        12000 => SampleRate::Hz12000,
                                        16000 => SampleRate::Hz16000,
                                        24000 => SampleRate::Hz24000,
                                        48000 => SampleRate::Hz48000,
                                        _ => unreachable!(),
                                    },
                                    channels,
                                    bitrate,
                                    frame_size: rate as usize * milliseconds / 1000,
                                };
                                let input: Vec<_> = source
                                    .iter()
                                    .map(|&x| f32::from(x) / 32768.0 * scale)
                                    .collect();
                                let mut encoder = super::super::Encoder::new_silk(config).unwrap();
                                qualify_stream(
                                    config,
                                    kind,
                                    &input,
                                    &mut encoder,
                                    Gate::CRelativeOnMiss,
                                );
                            })
                            .is_err()
                            {
                                failures.push(case);
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(executed, if filter.is_some() { 1 } else { 416 });
    eprintln!(
        "public extended SILK matrix executed={executed} failures={}",
        failures.len()
    );
    assert!(
        failures.is_empty(),
        "public extended failures: {failures:?}"
    );
}
