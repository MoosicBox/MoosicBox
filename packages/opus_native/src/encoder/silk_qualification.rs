//! Explicit test-only comparison against the pinned C executable.
use super::super::{Encoder, EncoderConfig};
use crate::SampleRate;
use std::fmt::Write as _;
use std::io::Write;
use std::process::{Command, Stdio};

pub(super) fn compare_reference(config: EncoderConfig, packets: &[Vec<u8>], native: &[i16]) {
    let executable = std::env::var("MOOSICBOX_OPUS_REFERENCE_ORACLE")
        .expect("explicit pinned C oracle required");
    assert!(
        Command::new(&executable)
            .arg("provenance")
            .output()
            .unwrap()
            .status
            .success()
    );
    let channels = super::super::channel_count(config.channels);
    let mut request = format!(
        "{{\"op\":\"decoder\",\"rate\":{},\"channels\":{channels}}}\n",
        config.sample_rate as u32
    );
    for packet in packets {
        writeln!(
            request,
            "{{\"op\":\"decode\",\"frame_size\":{},\"packet\":{packet:?}}}",
            config.frame_size
        )
        .unwrap();
    }
    let mut child = Command::new(executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(request.as_bytes()).unwrap());
    let result = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let response = String::from_utf8(result.stdout).unwrap();
    let mut reference = Vec::new();
    for line in response.lines().skip(1) {
        let begin = line.find("\"pcm\":[").expect("PCM response") + 7;
        let end = line[begin..].find(']').unwrap() + begin;
        reference.extend(
            line[begin..end]
                .split(',')
                .map(|value| value.trim().parse::<i16>().unwrap()),
        );
    }
    assert_eq!(reference.len(), native.len());
    let maximum = reference
        .iter()
        .zip(native)
        .map(|(&a, &b)| (i32::from(a) - i32::from(b)).abs())
        .max()
        .unwrap();
    assert!(
        maximum <= 2,
        "low-rate native/C mismatch config={config:?} max={maximum}"
    );
}

fn noisy_frame(
    frame_size: usize,
    rate: usize,
    channels: usize,
    kind: usize,
    frame: usize,
    random: &mut u32,
) -> Vec<f32> {
    let mut pcm = Vec::new();
    for i in 0..frame_size {
        for channel in 0..channels {
            *random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (*random as i32 as f32) / 2_147_483_648.0;
            let frequency_offset = channel as f32 * 43.0;
            let phase = std::f32::consts::TAU
                * (125.0 + frequency_offset)
                * (frame * frame_size + i) as f32
                / rate as f32;
            pcm.push(match kind {
                0 => 0.18 * noise,
                1 => {
                    let tone = 0.18 * phase.sin();
                    let background = 0.03 * noise;
                    tone + background
                }
                _ => {
                    if (i + frame * frame_size).is_multiple_of(997) {
                        0.9
                    } else {
                        0.01 * noise
                    }
                }
            });
        }
    }
    pcm
}

/// `(rate, channels, milliseconds, bitrate per channel, kind)`.
type NoisyCase = (usize, usize, usize, u32, usize);

/// Cases of [`noisy_low_rate_mono_stereo_policy`] where pinned C misses the
/// bar itself, with C's SNR on the same input and request: isolated impulses
/// at 12 kbit/s 10 ms reconstruct at -0.051 dB (native -0.040 dB).
const PINNED_C_BELOW_BAR: [(NoisyCase, f64); 1] =
    [((12000, 1, 10, 12000, 2), -0.051)];

// Independent configurations can run concurrently under libtest.
#[test_case::test_case(8000, 1)]
#[test_case::test_case(8000, 2)]
#[test_case::test_case(12000, 1)]
#[test_case::test_case(12000, 2)]
#[test_case::test_case(16000, 1)]
#[test_case::test_case(16000, 2)]
fn noisy_low_rate_mono_stereo_policy(rate: usize, channels: usize) {
    let mut failures = Vec::new();
    for milliseconds in [10, 20, 40, 60] {
        for per_channel in [12000, 16000, 24000] {
            for kind in 0..3 {
                let config = EncoderConfig {
                    sample_rate: SampleRate::from_hz(rate as u32).unwrap(),
                    channels: if channels == 1 {
                        crate::Channels::Mono
                    } else {
                        crate::Channels::Stereo
                    },
                    frame_size: rate * milliseconds / 1000,
                    bitrate: per_channel * channels as u32,
                };
                let mut encoder = Encoder::new_silk(config).unwrap();
                let mut decoder = crate::Decoder::new(config.sample_rate, config.channels).unwrap();
                let mut input = Vec::new();
                let mut reconstructed = Vec::new();
                let mut random = 19_u32;
                let mut bytes = 0;
                let mut errors = 0;
                for frame in 0..8 {
                    let pcm =
                        noisy_frame(config.frame_size, rate, channels, kind, frame, &mut random);
                    input.extend_from_slice(&pcm);
                    if let Ok(packet) = encoder.encode(&pcm) {
                        assert!(packet.len() * 8000 <= config.bitrate as usize * milliseconds);
                        bytes += packet.len();
                        let mut output = vec![0; config.frame_size * channels];
                        assert_eq!(
                            decoder.decode(Some(&packet), &mut output, false).unwrap(),
                            config.frame_size
                        );
                        reconstructed.extend(output);
                    } else {
                        errors += 1;
                        break;
                    }
                }
                let delay = encoder.lookahead() * channels;
                let signal = input
                    .iter()
                    .take(reconstructed.len().saturating_sub(delay))
                    .map(|&x| f64::from(x).powi(2))
                    .sum::<f64>();
                let error = reconstructed
                    .iter()
                    .skip(delay)
                    .zip(&input)
                    .map(|(&a, &b)| (f64::from(a) / 32768.0 - f64::from(b)).powi(2))
                    .sum::<f64>();
                let snr = 10.0 * (signal / error).log10();
                let clips = reconstructed
                    .iter()
                    .filter(|&&x| x == i16::MIN || x == i16::MAX)
                    .count();
                eprintln!(
                    "noisy rate={rate} ch={channels} ms={milliseconds} bitrate={} kind={kind} bytes={bytes} snr={snr:.3} clips={clips} errors={errors}",
                    config.bitrate
                );
                // The C-relative rule, frozen: where pinned C (forced SILK,
                // CBR, same input) misses the bar too, native passes when it
                // is not worse than C's measured SNR.
                let bar = PINNED_C_BELOW_BAR
                    .iter()
                    .find(|(case, _)| *case == (rate, channels, milliseconds, per_channel, kind))
                    .map_or(if kind == 1 { 5.0 } else { 0.0 }, |&(_, c_snr)| c_snr);
                if errors != 0 || !snr.is_finite() || snr < bar || clips != 0 {
                    failures.push((rate, channels, milliseconds, per_channel, kind));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "unqualified noisy policy cases: {failures:?}"
    );
}

/// Pinned C reconstruction of the same input and requested SILK configuration.
///
/// Encodes `input` (interleaved, +-1.0 full scale, rounded to i16) with forced
/// SILK, the requested bitrate and CBR, plus enough trailing silence to cover
/// libopus's audio-application lookahead, then returns the C-decoded stream
/// aligned by that lookahead (Fs/400 + Fs/250). A 24/48 kHz request is
/// capped at wideband (`OPUS_SET_MAX_BANDWIDTH`), as explicit SILK is, so C
/// codes SILK instead of widening it to hybrid.
pub(super) fn reference_reconstruction(config: EncoderConfig, input: &[f32]) -> Vec<i16> {
    let executable = std::env::var("MOOSICBOX_OPUS_REFERENCE_ORACLE")
        .expect("explicit pinned C oracle required");
    let channels = super::super::channel_count(config.channels);
    let rate = config.sample_rate as u32;
    let delay = (rate / 400 + rate / 250) as usize;
    let length = input.len() / channels;
    let cap = if rate > 16_000 { ",[4004,1103]" } else { "" };
    let mut request = format!(
        "{{\"op\":\"encoder\",\"rate\":{rate},\"channels\":{channels}}}\n\
         {{\"op\":\"configure\",\"controls\":[[11002,1000],[4002,{}],[4006,0]{cap}]}}\n\
         {{\"op\":\"decoder\",\"rate\":{rate},\"channels\":{channels}}}\n",
        config.bitrate
    );
    let frames = (length + delay).div_ceil(config.frame_size);
    for frame in 0..frames {
        let pcm: Vec<i16> = (0..config.frame_size * channels)
            .map(|index| {
                input
                    .get(frame * config.frame_size * channels + index)
                    .map_or(0, |&x| {
                        #[allow(clippy::cast_possible_truncation)]
                        let sample =
                            (f64::from(x) * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                        sample
                    })
            })
            .collect();
        writeln!(
            request,
            "{{\"op\":\"encode\",\"frame_size\":{},\"pcm\":{pcm:?}}}",
            config.frame_size
        )
        .unwrap();
    }
    // Encode everything first, then decode each returned packet in order.
    let encoded = run_oracle(&executable, request);
    let mut request = format!("{{\"op\":\"decoder\",\"rate\":{rate},\"channels\":{channels}}}\n");
    for line in encoded.lines().skip(3) {
        let begin = line.find("\"packet\":[").expect("packet response") + 10;
        let end = line[begin..].find(']').unwrap() + begin;
        writeln!(
            request,
            "{{\"op\":\"decode\",\"frame_size\":{},\"packet\":[{}]}}",
            config.frame_size,
            &line[begin..end]
        )
        .unwrap();
    }
    let decoded = run_oracle(&executable, request);
    let mut output = Vec::new();
    for line in decoded.lines().skip(1) {
        let begin = line.find("\"pcm\":[").expect("PCM response") + 7;
        let end = line[begin..].find(']').unwrap() + begin;
        output.extend(
            line[begin..end]
                .split(',')
                .map(|value| value.trim().parse::<i16>().unwrap()),
        );
    }
    assert_eq!(output.len(), frames * config.frame_size * channels);
    output[delay * channels..(delay + length) * channels].to_vec()
}

/// Pinned C packets for the same input and configuration as
/// [`reference_reconstruction`] (forced SILK, CBR), including the lookahead
/// flush.
pub(super) fn reference_packets(config: EncoderConfig, input: &[f32]) -> Vec<Vec<u8>> {
    let executable = std::env::var("MOOSICBOX_OPUS_REFERENCE_ORACLE")
        .expect("explicit pinned C oracle required");
    let channels = super::super::channel_count(config.channels);
    let rate = config.sample_rate as u32;
    let delay = (rate / 400 + rate / 250) as usize;
    let length = input.len() / channels;
    // Forced SILK, CBR, at most wideband (OPUS_SET_MAX_BANDWIDTH): libopus
    // codes 24/48 kHz forced SILK above wideband as hybrid; capped, it codes
    // wideband SILK from the resampled input, as native explicit SILK does.
    // Input at 8/12/16 kHz is wideband or narrower anyway.
    let mut request = format!(
        "{{\"op\":\"encoder\",\"rate\":{rate},\"channels\":{channels}}}\n\
         {{\"op\":\"configure\",\"controls\":[[11002,1000],[4002,{}],[4006,0],[4004,1103]]}}\n\
         {{\"op\":\"decoder\",\"rate\":{rate},\"channels\":{channels}}}\n",
        config.bitrate
    );
    let frames = (length + delay).div_ceil(config.frame_size);
    for frame in 0..frames {
        let pcm: Vec<i16> = (0..config.frame_size * channels)
            .map(|index| {
                input
                    .get(frame * config.frame_size * channels + index)
                    .map_or(0, |&x| {
                        #[allow(clippy::cast_possible_truncation)]
                        let sample =
                            (f64::from(x) * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                        sample
                    })
            })
            .collect();
        writeln!(
            request,
            "{{\"op\":\"encode\",\"frame_size\":{},\"pcm\":{pcm:?}}}",
            config.frame_size
        )
        .unwrap();
    }
    let encoded = run_oracle(&executable, request);
    encoded
        .lines()
        .skip(3)
        .map(|line| {
            let begin = line.find("\"packet\":[").unwrap() + 10;
            let end = line[begin..].find(']').unwrap() + begin;
            line[begin..end]
                .split(',')
                .map(|v| v.trim().parse().unwrap())
                .collect()
        })
        .collect()
}

fn run_oracle(executable: &str, request: String) -> String {
    let mut child = Command::new(executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(request.as_bytes()).unwrap());
    let result = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}
