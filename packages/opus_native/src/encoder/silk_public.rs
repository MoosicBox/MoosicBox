//! Public-constructor floor qualification; no private configuration overrides.
//! Explicit tests require coordinator approval of the public bitrate policy.
use super::*;

#[test]
#[ignore = "internal floor candidates only; requires reviewed media directory and pinned C oracle"]
fn internal_practical_floor_media_matrix() {
    practical_floor_media_matrix(false);
}

#[test]
#[ignore = "public constructor acceptance; requires reviewed media directory and pinned C oracle"]
fn public_practical_floor_media_matrix() {
    practical_floor_media_matrix(true);
}

fn practical_floor_media_matrix(public: bool) {
    let scope = if public { "public" } else { "internal" };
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
                                let mut encoder = if public {
                                    // No private overrides: constructor rejection is a
                                    // failed public case, not an internal candidate pass.
                                    super::super::Encoder::new_silk(config).unwrap()
                                } else {
                                    let mut encoder =
                                        super::super::Encoder::new(EncoderConfig::default())
                                            .unwrap();
                                    encoder.config = config;
                                    encoder.opus = None;
                                    encoder.silk = Some(SilkEncoder::new(config).unwrap());
                                    encoder
                                };
                                let input: Vec<f32> = converted
                                    .iter()
                                    .map(|&x| f32::from(x) / 32768.0 * scale)
                                    .collect();
                                qualify_stream(config, kind, &input, &mut encoder, false);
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

#[test]
#[ignore = "requires reviewed media; one actual first-frame profile and exact old/new search parity"]
fn standalone_reviewed_first_frame_search_parity() {
    let directory = std::env::var("MOOSICBOX_OPUS_QUALIFICATION_MEDIA").unwrap();
    let source = reviewed_media(&directory, "speech");
    for rate in [12000_u32, 16000] {
        let samples = candidate_media(&source, 8000, 1, rate, 1);
        for (bitrate, milliseconds, scale) in [(32000, 20, 1.0_f32), (16000, 10, 0.01)] {
            let config = EncoderConfig {
                sample_rate: SampleRate::from_hz(rate).unwrap(),
                channels: crate::Channels::Mono,
                frame_size: rate as usize * milliseconds / 1000,
                bitrate,
            };
            let input: Vec<_> = samples
                .iter()
                .take(config.frame_size)
                .map(|&sample| f32::from(sample) / 32768.0 * scale)
                .collect();
            let mut optimized = SilkEncoder::new(config).unwrap();
            let mut reference = optimized.clone();
            reference.quantizer_cache_disabled = true;
            let started = std::time::Instant::now();
            let expected = reference.encode(&input).unwrap();
            let reference_us = started.elapsed().as_micros();
            let started = std::time::Instant::now();
            let actual = optimized.encode(&input).unwrap();
            eprintln!(
                "SILK_FIRST_FRAME rate={rate} bitrate={bitrate} scale={scale} reference_us={reference_us} optimized_us={}",
                started.elapsed().as_micros()
            );
            assert_eq!(actual, expected);
            assert_eq!(optimized.history, reference.history);
            assert_eq!(optimized.gain, reference.gain);
            assert_eq!(optimized.previous_index, reference.previous_index);
            assert_eq!(optimized.pcm_history, reference.pcm_history);
        }
    }
}

#[test]
#[ignore = "reviewed music exact analysis-cache and entropy-budget parity; allocated release slot"]
fn reviewed_stereo_search_optimization_parity() {
    let directory = std::env::var("MOOSICBOX_OPUS_QUALIFICATION_MEDIA").unwrap();
    let source = reviewed_media(&directory, "music");
    let samples = candidate_media(&source, 48000, 2, 16000, 2);
    for scale in [1.0_f32, 0.01] {
        let config = EncoderConfig {
            sample_rate: SampleRate::Hz16000,
            channels: crate::Channels::Stereo,
            bitrate: 32000,
            frame_size: 160,
        };
        let mut optimized = SilkEncoder::new(config).unwrap();
        let mut reference = optimized.clone();
        reference.quantizer_cache_disabled = true;
        let mut actual_decoder =
            crate::Decoder::new(SampleRate::Hz16000, crate::Channels::Stereo).unwrap();
        let mut expected_decoder = actual_decoder.clone();
        for frame in 0..6 {
            let start = (32000 + frame * 160) * 2;
            let input: Vec<f32> = samples[start..start + 320]
                .iter()
                .map(|&x| f32::from(x) / 32768.0 * scale)
                .collect();
            let started = std::time::Instant::now();
            let actual = optimized.encode(&input).unwrap();
            let optimized_us = started.elapsed().as_micros();
            let started = std::time::Instant::now();
            let expected = reference.encode(&input).unwrap();
            eprintln!(
                "STEREO_SEARCH_PARITY scale={scale} frame={frame} optimized_us={optimized_us} reference_us={}",
                started.elapsed().as_micros()
            );
            assert_eq!(actual, expected);
            assert_eq!(optimized.history, reference.history);
            assert_eq!(optimized.gain, reference.gain);
            assert_eq!(optimized.previous_index, reference.previous_index);
            assert_eq!(optimized.pcm_history, reference.pcm_history);
            let mut a = [0; 320];
            let mut b = a;
            actual_decoder.decode(Some(&actual), &mut a, false).unwrap();
            expected_decoder
                .decode(Some(&expected), &mut b, false)
                .unwrap();
            assert_eq!(a, b);
        }
    }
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
    // The synthetic matrix is gated relative to pinned C; real speech is not.
    qualify_stream(config, kind, &input, &mut encoder, speech.is_none());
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
                        encoder.silk.as_mut().unwrap().disable_mid_only_ranking();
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
    let mut encoder = super::super::Encoder::new_silk(config).unwrap();
    if !mid_only_ranking {
        encoder.silk.as_mut().unwrap().disable_mid_only_ranking();
    }
    let core = |encoder: &super::super::Encoder| {
        encoder
            .silk
            .as_ref()
            .and_then(|silk| silk.core.as_ref())
            .map(|core| core.force_stereo || core.departed)
    };
    let enabled = core(&encoder).is_some();
    let mut ranked = Vec::new();
    let mut packets = Vec::new();
    for chunk in padded.chunks(config.frame_size * count) {
        packets.push(encoder.encode(chunk).unwrap());
        ranked.push(core(&encoder).unwrap_or(false));
    }
    (packets, enabled.then_some(ranked))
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
    // below the threshold stays on the search encoder and is not listed.)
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

fn qualify_stream(
    config: EncoderConfig,
    kind: &str,
    input: &[f32],
    encoder: &mut super::super::Encoder,
    c_relative: bool,
) {
    let channels = super::super::channel_count(config.channels);
    let rate = config.sample_rate as usize;
    let length = input.len() / channels;
    let delay = encoder.lookahead();
    let mut packets = Vec::new();
    for chunk in input.chunks(config.frame_size * channels) {
        let mut padded = chunk.to_vec();
        padded.resize(config.frame_size * channels, 0.0);
        let packet = encoder.encode(&padded).unwrap();
        if let Some(silk) = &encoder.silk {
            let clipping: Vec<usize> = silk
                .pcm_history
                .iter()
                .take(channels)
                .map(|history| {
                    history
                        .iter()
                        .filter(|&&x| x == i16::MIN || x == i16::MAX)
                        .count()
                })
                .collect();
            if clipping.iter().any(|&count| count > 0) {
                let peak = padded.iter().copied().map(f32::abs).fold(0.0_f32, f32::max);
                eprintln!(
                    "SILK candidate synthesis clips frame={} config={config:?} kind={kind} input_peak={peak} gains={:?} indices={:?} clips={clipping:?}",
                    packets.len(),
                    silk.gain,
                    silk.previous_index
                );
            }
        }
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
    let aligned = &output[delay * channels..(delay + length) * channels];
    assert!(
        aligned.iter().all(|&x| x != i16::MIN && x != i16::MAX),
        "clipping {config:?} {kind}"
    );
    if kind == "silence" {
        assert!(
            output.iter().all(|&x| x.unsigned_abs() <= 1),
            "silence {config:?}"
        );
        return;
    }
    let start = if kind == "loud_quiet" { length / 2 } else { 0 };
    // Approved C-relative gate (synthetic matrix only): where pinned libopus
    // itself misses the absolute bar on a channel, native passes that channel
    // when it is not worse than C on the same input and configuration. Where C
    // reaches the bar, native must too (native >= C > 3 dB, or native > 3 dB).
    // At 24/48 kHz C is capped at wideband where the native libopus core codes
    // the stream, so its SILK is compared with C's SILK. Configurations the
    // native search path still codes keep the uncapped reference.
    let search_path = encoder
        .silk
        .as_ref()
        .is_some_and(|silk| silk.core.is_none());
    let reference =
        c_relative.then(|| qualification::reference_reconstruction(config, input, !search_path));
    // Per-channel gates prevent a loud channel from hiding a muted quiet one.
    for channel in 0..channels {
        let snr = channel_snr(input, aligned, channels, channel, start);
        eprintln!("public SILK {config:?} kind={kind} channel={channel} snr={snr}");
        if let Some(reference) = &reference {
            let reference_snr = channel_snr(input, reference, channels, channel, start);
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
fn standalone_low_rate_stereo_independent_gains() {
    for sign in [1.0_f32, -1.0] {
        let config = EncoderConfig {
            sample_rate: SampleRate::Hz16000,
            channels: crate::Channels::Stereo,
            frame_size: 320,
            bitrate: 24_000,
        };
        let mut encoder = SilkEncoder::new(config).unwrap();
        let input: Vec<f32> = (0..config.frame_size)
            .flat_map(|i| {
                let tone = (std::f32::consts::TAU * 143.0 * i as f32 / 16000.0).sin();
                [tone * 0.2, tone * 0.198 * sign]
            })
            .collect();
        let mut original = encoder.clone();
        pulse::REFERENCE.set(true);
        let original_packet = original.encode(&input).unwrap();
        pulse::REFERENCE.set(false);
        let packet = encoder.encode(&input).unwrap();
        assert_eq!(packet, original_packet, "stereo kernel packet attribution");
        assert_eq!(encoder.previous_index, original.previous_index);
        eprintln!(
            "stereo original kernel indices={:?}",
            original.previous_index
        );
        assert!(packet.len() <= 60);
        let mut decoder = crate::Decoder::new(config.sample_rate, config.channels).unwrap();
        let mut output = vec![0_i16; config.frame_size * 2];
        assert_eq!(
            decoder.decode(Some(&packet), &mut output, false).unwrap(),
            config.frame_size
        );
        let signal = input[..input.len() - 2]
            .iter()
            .map(|&x| f64::from(x).powi(2))
            .sum::<f64>();
        let error = input
            .iter()
            .zip(output.iter().skip(2))
            .map(|(&x, &y)| (f64::from(x) - f64::from(y) / 32768.0).powi(2))
            .sum::<f64>();
        let snr = 10.0 * (signal / error).log10();
        eprintln!(
            "independent gain sign={sign} indices={:?} snr={snr}",
            encoder.previous_index
        );
        assert_ne!(encoder.previous_index[0], encoder.previous_index[1]);
        assert!(snr > 3.0, "independent gain sign={sign} snr={snr}");
        assert!(output.iter().all(|&x| x != i16::MIN && x != i16::MAX));
        // Continue the captured failing input for ten frames: compare both
        // kernels under committed predictor history, not only a cold frame.
        for frame in 1..10 {
            pulse::REFERENCE.set(true);
            let expected = original.encode(&input).unwrap();
            pulse::REFERENCE.set(false);
            let packet = encoder.encode(&input).unwrap();
            assert_eq!(packet, expected, "stereo continuation frame={frame}");
            assert_eq!(encoder.history, original.history);
            assert_eq!(encoder.gain, original.gain);
            assert_eq!(encoder.previous_index, original.previous_index);
            assert_eq!(encoder.pcm_history, original.pcm_history);
            assert!(packet.len() <= 60);
            assert_eq!(
                decoder.decode(Some(&packet), &mut output, false).unwrap(),
                config.frame_size
            );
            assert!(output.iter().all(|&x| x != i16::MIN && x != i16::MAX));
        }
    }
}

#[test]
#[ignore = "reviewed media paired original/convex kernel packet and state parity"]
fn standalone_reviewed_pulse_kernel_parity() {
    let directory = std::env::var("MOOSICBOX_OPUS_QUALIFICATION_MEDIA").unwrap();
    let source = reviewed_media(&directory, "speech");
    for rate in [8000, 12000, 16000] {
        let samples = candidate_media(&source, 8000, 1, rate, 1);
        for (bitrate, milliseconds, scale) in [(32000, 20, 1.0_f32), (16000, 10, 0.01)] {
            let config = EncoderConfig {
                sample_rate: SampleRate::from_hz(rate).unwrap(),
                channels: crate::Channels::Mono,
                frame_size: rate as usize * milliseconds / 1000,
                bitrate,
            };
            let input: Vec<_> = samples
                .iter()
                .cycle()
                .take(config.frame_size * 2)
                .map(|&sample| f32::from(sample) / 32768.0 * scale)
                .collect();
            let mut before = Vec::new();
            let mut after = Vec::new();
            for repetition in 0..5 {
                let mut optimized = SilkEncoder::new(config).unwrap();
                let mut reference = optimized.clone();
                for (frame, input) in input.chunks_exact(config.frame_size).enumerate() {
                    let run = |encoder: &mut SilkEncoder, original| {
                        pulse::REFERENCE.set(original);
                        let started = std::time::Instant::now();
                        let packet = encoder.encode(input).unwrap();
                        (packet, started.elapsed().as_micros())
                    };
                    let (expected, actual) = if repetition % 2 == 0 {
                        let expected = run(&mut reference, true);
                        (expected, run(&mut optimized, false))
                    } else {
                        let actual = run(&mut optimized, false);
                        (run(&mut reference, true), actual)
                    };
                    pulse::REFERENCE.set(false);
                    if frame == 0 {
                        before.push(expected.1);
                        after.push(actual.1);
                    }
                    assert_eq!(actual.0, expected.0);
                    assert_eq!(optimized.history, reference.history);
                    assert_eq!(optimized.gain, reference.gain);
                    assert_eq!(optimized.previous_index, reference.previous_index);
                    assert_eq!(optimized.pcm_history, reference.pcm_history);
                }
            }
            eprintln!(
                "SILK_KERNEL_PAIR rate={rate} bitrate={bitrate} scale={scale} before_us={before:?} after_us={after:?}"
            );
        }
    }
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

/// Preserve the reviewed full-band source before exercising the production
/// input converter. `FFmpeg`'s swresample anti-aliases 48->24 kHz; no sample
/// dropping or SILK 16 kHz prefilter is permitted in this fixture path.
fn fullband_candidate_media(directory: &str, kind: &str, rate: u32, channels: usize) -> Vec<i16> {
    let script = format!("{}/test_runner/src", env!("CARGO_MANIFEST_DIR"));
    let output = std::process::Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args(["-c", "import sys,wave,subprocess;sys.path.insert(0,sys.argv[1]);from qualification_inputs import verify_inputs;_,p=verify_inputs(sys.argv[2]);w=wave.open(str(p[sys.argv[3]]),'rb');data=w.readframes(w.getnframes());r=subprocess.run(['ffmpeg','-nostdin','-v','error','-f','s16le','-ar',str(w.getframerate()),'-ac',str(w.getnchannels()),'-i','pipe:0','-ar',sys.argv[4],'-ac',sys.argv[5],'-f','s16le','pipe:1'],input=data,stdout=subprocess.PIPE,check=True);sys.stdout.buffer.write(r.stdout)", &script, directory, kind, &rate.to_string(), &channels.to_string()])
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
        .map(|&b| i16::from_le_bytes(b))
        .collect()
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
                                qualify_stream(config, kind, &input, &mut encoder, false);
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

#[test]
#[ignore = "reviewed media and frozen C oracle; high-rate standalone root isolation"]
fn standalone_high_rate_clipping_root() {
    let directory = std::env::var("MOOSICBOX_OPUS_QUALIFICATION_MEDIA").unwrap();
    let source = fullband_candidate_media(&directory, "speech", 24000, 1);
    let config = EncoderConfig {
        sample_rate: SampleRate::Hz24000,
        channels: crate::Channels::Mono,
        bitrate: 48000,
        frame_size: 240,
    };
    let native_config = EncoderConfig {
        sample_rate: SampleRate::Hz16000,
        frame_size: 160,
        ..config
    };
    let mut public = super::super::Encoder::new_silk(config).unwrap();
    let mut native = super::super::Encoder::new_silk(native_config).unwrap();
    let mut converter = super::super::resample::SilkInput::new(1, 24000).unwrap();
    let mut decoder = crate::Decoder::new(SampleRate::Hz16000, crate::Channels::Mono).unwrap();
    let mut packets = Vec::new();
    let mut reconstruction = Vec::new();
    for (frame, chunk) in source.as_chunks::<240>().0.iter().take(54).enumerate() {
        let input: Vec<f32> = chunk.iter().map(|&x| f32::from(x) / 32768.0).collect();
        let input = converter.process(&input).unwrap();
        let incoming = native.silk.as_ref().unwrap().clone();
        let packet = public
            .encode(
                &chunk
                    .iter()
                    .map(|&x| f32::from(x) / 32768.0)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        assert_eq!(
            packet,
            native.encode(&input).unwrap(),
            "converter isolation frame={frame}"
        );
        if (51..=52).contains(&frame) {
            let mut baseline = incoming.clone();
            let raw = baseline
                .encode_search(&input, None, false, 0, &mut QuantizerCache::default(), None)
                .unwrap();
            let mut ranked = incoming.clone();
            let alternative = ranked.encode_standalone_ranked(&input).unwrap();
            for (name, state, bytes) in
                [("baseline", baseline, raw), ("ranked", ranked, alternative)]
            {
                let mut shadow = decoder.clone();
                let mut output = vec![0; 160];
                shadow.decode(Some(&bytes), &mut output, false).unwrap();
                let history = &state.pcm_history[0];
                let predicted = &history[history.len() - 160..];
                let sse = |pcm: &[i16]| {
                    input
                        .iter()
                        .zip(pcm)
                        .map(|(&x, &y)| {
                            let d = (f64::from(x) * 32768.0).round() as i128 - i128::from(y);
                            d * d
                        })
                        .sum::<i128>()
                };
                assert!(
                    predicted.iter().all(|&x| x != i16::MIN && x != i16::MAX),
                    "high-rate reconstructed clipping frame={frame}"
                );
                let clips = output
                    .iter()
                    .filter(|&&x| x == i16::MIN || x == i16::MAX)
                    .count();
                eprintln!(
                    "ROOT frame={frame} name={name} old_index={:?} index={:?} old_gain={:?} gain={:?} history={:?} proxy_sse={} native_sse={} clips={clips}",
                    incoming.previous_index,
                    state.previous_index,
                    incoming.gain,
                    state.gain,
                    incoming.history[0],
                    sse(predicted),
                    sse(&output)
                );
                assert_eq!(
                    &predicted[..147],
                    &output[13..],
                    "proxy versus incoming native decoder after 13-sample output delay"
                );
            }
        }
        let mut output = vec![0; 160];
        decoder.decode(Some(&packet), &mut output, false).unwrap();
        reconstruction.extend(output);
        packets.push(packet);
    }
    qualification::compare_reference(native_config, &packets, &reconstruction);
}

#[test]
#[allow(clippy::suboptimal_flops)] // Keep the generated diagnostic waveform explicit.
fn generated_high_rate_legacy_clipping_fallback() {
    let config = EncoderConfig {
        sample_rate: SampleRate::Hz16000,
        channels: crate::Channels::Mono,
        bitrate: 48000,
        frame_size: 160,
    };
    let mut encoder = SilkEncoder::new(config).unwrap();
    let mut decoder = crate::Decoder::new(config.sample_rate, config.channels).unwrap();
    let mut repairs = 0;
    let mut random = 0x1234_5678_u32;
    for frame in 0..1200 {
        let input: Vec<f32> = (0..160)
            .map(|i| {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let t = (frame * 160 + i) as f32 / 16000.0;
                let frequency = 100.0 + (frame / 40 % 8) as f32 * 37.0;
                let envelope = if frame % 40 < 4 { 0.001 } else { 0.04 };
                envelope
                    * ((std::f32::consts::TAU * frequency * t).sin()
                        + 0.5 * (std::f32::consts::TAU * frequency * 3.0 * t).sin()
                        + 0.25 * (std::f32::consts::TAU * frequency * 7.0 * t).sin())
                    + (random >> 24) as f32 / 255.0 * 0.0001
            })
            .collect();
        let mut legacy = encoder.clone();
        let legacy_packet = legacy
            .encode_search_policy(
                &input,
                None,
                false,
                0,
                &mut QuantizerCache::default(),
                None,
                false,
            )
            .unwrap();
        let clipped = legacy.pcm_history[0]
            .iter()
            .rev()
            .take(160)
            .any(|&x| x == i16::MIN || x == i16::MAX);
        if clipped {
            let mut shadow = decoder.clone();
            let mut raw = vec![0; 160];
            shadow
                .decode(Some(&legacy_packet), &mut raw, false)
                .unwrap();
            assert!(raw.iter().any(|&x| x == i16::MIN || x == i16::MAX));
            let history = &legacy.pcm_history[0];
            assert_eq!(
                &history[history.len() - 160..history.len() - 13],
                &raw[13..]
            );
        }
        let packet = encoder.encode(&input).unwrap();
        let mut output = vec![0; 160];
        decoder.decode(Some(&packet), &mut output, false).unwrap();
        assert!(
            output.iter().all(|&x| x != i16::MIN && x != i16::MAX),
            "decoded clip frame={frame}"
        );
        if clipped {
            repairs += 1;
        }
    }
    eprintln!("generated legacy clipped repairs={repairs}");
    assert!(
        repairs > 0,
        "generated signal must exercise clipped legacy fallback"
    );
}

#[test]
fn high_rate_compatibility_has_no_protected_stream_divergence() {
    let config = EncoderConfig {
        sample_rate: SampleRate::Hz16000,
        channels: crate::Channels::Mono,
        bitrate: 64000,
        frame_size: 320,
    };
    let mut encoder = SilkEncoder::new(config).unwrap();
    let mut legacy = encoder.clone();
    let mut random = 0x1234_5678_u32;
    for frame in 0..101 {
        let input: Vec<f32> = (0..320)
            .map(|i| {
                if frame == 100 {
                    return 0.0;
                }
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (random >> 24) as i32 - 128;
                let position = (frame * 320 + i) % 256;
                let triangle = position.min(256 - position) - 64;
                (triangle * 128 + noise * 8) as f32 / 32768.0
            })
            .collect();
        let expected = legacy
            .encode_search_policy(
                &input,
                None,
                false,
                0,
                &mut QuantizerCache::default(),
                None,
                false,
            )
            .unwrap();
        assert_eq!(
            encoder.encode(&input).unwrap(),
            expected,
            "first packet divergence frame={frame}"
        );
        assert_eq!(
            encoder.history, legacy.history,
            "predictor divergence frame={frame}"
        );
        assert_eq!(encoder.gain, legacy.gain);
        assert_eq!(encoder.pcm_history, legacy.pcm_history);
    }
}

#[test]
#[ignore = "reviewed fullband music and approved reference required; bounded budget root"]
fn stereo_low_budget_first_infeasible_model() {
    let directory = std::env::var("MOOSICBOX_OPUS_QUALIFICATION_MEDIA").unwrap();
    let source = fullband_candidate_media(&directory, "music", 24000, 2);
    let config = EncoderConfig {
        sample_rate: SampleRate::Hz16000,
        channels: crate::Channels::Stereo,
        bitrate: 16000,
        frame_size: 160,
    };
    let mut converter = super::super::resample::SilkInput::new(2, 24000).unwrap();
    let mut encoder = SilkEncoder::new(config).unwrap();
    let mut decoder = crate::Decoder::new(config.sample_rate, config.channels).unwrap();
    let mut packets = Vec::new();
    let mut reconstruction = Vec::new();
    let mut repaired = false;
    for (frame, chunk) in source.as_chunks::<480>().0.iter().take(600).enumerate() {
        let input = converter
            .process(
                &chunk
                    .iter()
                    .map(|&x| f32::from(x) / 32768.0)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        let mut cache = QuantizerCache::default();
        let original_failed = (0..4).all(|mask| {
            encoder
                .clone()
                .encode_search(&input, None, false, mask, &mut cache, None)
                .is_err()
        });
        let packet = encoder.encode(&input).unwrap();
        assert!(packet.len() <= 20);
        let mut output = vec![0; 320];
        decoder.decode(Some(&packet), &mut output, false).unwrap();
        assert!(output.iter().all(|&x| x != i16::MIN && x != i16::MAX));
        packets.push(packet);
        reconstruction.extend(output);
        if original_failed {
            eprintln!(
                "BUDGET_FIRST_FAILED_FRAME={frame} fallback_packet_bytes={}",
                packets.last().unwrap().len()
            );
            repaired = true;
            break;
        }
    }
    assert!(repaired, "must exercise original infeasible model family");
    qualification::compare_reference(config, &packets, &reconstruction);
}

#[test]
fn silk_core_frame_that_busts_its_budget_becomes_libopus_plc_frame() {
    // opus_encode_frame_native replaces a SILK frame that overflows its
    // budget with a TOC and one zero byte (decoder concealment) and keeps
    // the encoder state; it does not truncate the frame.
    let config = EncoderConfig {
        sample_rate: SampleRate::Hz16000,
        channels: crate::Channels::Mono,
        frame_size: 320,
        bitrate: 32_000,
    };
    let mut encoder = SilkEncoder::new(config).unwrap();
    assert!(encoder.enable_core(config).unwrap());
    let mut random = 7_u32;
    let mut noise = || {
        (0..320)
            .map(|_| {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                random as i32 as f32 / 2_147_483_648.0 * 0.9
            })
            .collect::<Vec<f32>>()
    };
    let first = encoder.encode(&noise()).unwrap();
    assert!(first.len() > 2);
    encoder.core.as_mut().unwrap().budget = Some((32_000, 4));
    let busted = encoder.encode(&noise()).unwrap();
    assert_eq!(busted, [first[0], 0]);
    encoder.core.as_mut().unwrap().budget = None;
    assert!(encoder.encode(&noise()).unwrap().len() > 2);
}
