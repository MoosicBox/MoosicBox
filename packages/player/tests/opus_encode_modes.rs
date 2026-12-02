#![cfg(feature = "encoder-opus")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(
    clippy::multiple_crate_versions,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]
//! Native packet modes (SILK, Hybrid, CELT, Auto) from the pipeline's Opus encoder,
//! played by the player with exact gapless lengths, seeks, and output gain, re-encoded
//! the way the pipeline transcodes, and checked against ffmpeg (and, opt-in, the pinned
//! reference decoder).

mod opus_common;

use std::{
    io::{Cursor, Write},
    process::{Command, Stdio},
};

use moosicbox_audio_encoder::{
    opus_stream::{EncoderControl, EncoderMode, OpusEncodeMode},
    pipeline::opus::{OpusControls, OpusEncoder, OpusSettings},
};
use moosicbox_audio_pipeline::{
    Data, Emitter, FormatInfo, Negotiated, PipelineError, Processor,
    models::{NodeDescriptor, PortKind},
    nodes::Resample,
    segment::processor_descriptor,
};
use moosicbox_ogg_opus::{OggOpusReader, OggOpusWriter, OpusHead, OpusTags};
use opus_common::{encode_result, planes, play, play_blocks_result, recrc, spec};
use symphonia::core::{
    formats::{FormatOptions, probe::Hint},
    io::{MediaSourceStream, MediaSourceStreamOptions},
    meta::MetadataOptions,
};

/// What an Opus stream is encoded with: the encoder's settings, the rate it codes at,
/// and the channel count.
#[derive(Debug, Clone, Copy)]
struct Config {
    mode: OpusEncodeMode,
    sample_rate: u32,
    channels: u8,
    frame_size: usize,
    bitrate: Option<u32>,
}

impl Config {
    fn settings(&self) -> OpusSettings {
        OpusSettings {
            mode: self.mode,
            frame_tenths_ms: u32::try_from(self.frame_size * 10_000).unwrap() / self.sample_rate,
            bitrate: self.bitrate,
        }
    }

    fn encoder(&self) -> OpusEncoder {
        OpusEncoder::new(self.settings().output_format())
    }

    /// Converters putting audio at `rate` into this configuration's coding rate.
    fn converters(&self, rate: u32) -> Vec<Box<dyn Processor>> {
        if rate == self.sample_rate {
            vec![]
        } else {
            vec![Box::new(Resample::node(self.sample_rate).unwrap())]
        }
    }
}

/// The frames `frames` at `from` Hz become at `to` Hz: the pipeline's resampler emits
/// exactly `round(frames × to / from)`.
const fn resampled(frames: usize, from: u32, to: u32) -> usize {
    let (from, to) = (from as usize, to as usize);
    (frames * to + from / 2) / from
}

fn input(rate: u32, channels: u8, frames: usize) -> Vec<Vec<f32>> {
    (0..usize::from(channels))
        .map(|channel| {
            (0..frames)
                .map(|index| {
                    (std::f32::consts::TAU * (channel as f32).mul_add(220.0, 330.0) * index as f32
                        / rate as f32)
                        .sin()
                        * 0.2
                })
                .collect()
        })
        .collect()
}

/// Encodes `frames` of the test signal at `input_rate` with `config` (resampled to its
/// coding rate first when they differ, as a transcode does).
fn encode_with(
    config: Config,
    input_rate: u32,
    frames: usize,
    encoder: impl Processor,
) -> Result<Vec<u8>, PipelineError> {
    encode_result(
        spec(input_rate, usize::from(config.channels)),
        input(input_rate, config.channels, frames),
        480,
        config.converters(input_rate),
        encoder,
    )
}

fn encode(config: Config, input_rate: u32, frames: usize) -> Vec<u8> {
    encode_with(config, input_rate, frames, config.encoder())
        .unwrap_or_else(|error| panic!("encode {config:?}, input_rate={input_rate}: {error}"))
}

/// Decodes Ogg Opus `bytes` and encodes the audio again with `config`, as the pipeline
/// transcodes.
fn reencode(bytes: Vec<u8>, config: Config) -> Result<Vec<u8>, PipelineError> {
    opus_common::transcode(bytes, config.converters(48_000), config.encoder())
}

/// The audio packets of an Ogg Opus stream.
fn packets(bytes: &[u8]) -> Vec<moosicbox_ogg_opus::AudioPacket> {
    let mut reader = OggOpusReader::new(Cursor::new(bytes)).unwrap();
    let mut packets = vec![];
    while let Some(packet) = reader.next_packet().unwrap() {
        packets.push(packet);
    }
    packets
}

/// The TOC configuration of every packet.
fn tocs(bytes: &[u8]) -> Vec<u8> {
    packets(bytes).iter().map(|p| p.data[0] >> 3).collect()
}

const fn toc_mode(toc: u8) -> EncoderMode {
    match toc {
        0..=11 => EncoderMode::Silk,
        12..=15 => EncoderMode::Hybrid,
        _ => EncoderMode::Celt,
    }
}

/// Decode through ffmpeg with its libopus decoder. ffmpeg's built-in Opus
/// decoder drops samples when an Ogg end trim follows SILK narrowband (24 at
/// the start, 12 restored at the end), while libopus/opusdec are exact.
fn ffmpeg(bytes: &[u8]) -> Vec<f32> {
    let mut child = Command::new("ffmpeg")
        .args([
            "-v", "error", "-c:a", "libopus", "-i", "pipe:0", "-f", "f32le", "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

fn with_gain(mut bytes: Vec<u8>, gain: i16) -> Vec<u8> {
    let segments = usize::from(bytes[26]);
    let body = 27 + segments;
    let end = body
        + bytes[27..body]
            .iter()
            .map(|&x| usize::from(x))
            .sum::<usize>();
    bytes[body + 16..body + 18].copy_from_slice(&gain.to_le_bytes());
    recrc(&mut bytes, 0, end);
    bytes
}

/// Plays `bytes` with output gain `gain` and checks it is `decoded` scaled exactly once.
fn assert_gain_applied_once(bytes: &[u8], decoded: &[Vec<f32>], gain: i16, context: &str) {
    let factor = 10.0_f32.powf(f32::from(gain) / (256.0 * 20.0));
    let gained = play(&with_gain(bytes.to_vec(), gain), None);
    assert_eq!(gained.len(), decoded.len(), "{context}");
    for (actual, expected) in gained.iter().zip(decoded) {
        assert_eq!(actual.len(), expected.len(), "{context}");
        for (actual, expected) in actual.iter().zip(expected) {
            assert_eq!(*actual, *expected * factor, "gain exactly once: {context}");
        }
    }
}

fn pinned_reference(bytes: &[u8], config: Config) -> Vec<f32> {
    let mut format = moosicbox_audio_decoder::create_format_probe()
        .probe(
            &Hint::new(),
            MediaSourceStream::new(
                Box::new(Cursor::new(bytes.to_vec())),
                MediaSourceStreamOptions::default(),
            ),
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .unwrap();
    let mut framed = Vec::new();
    let mut trims = Vec::new();
    while let Some(packet) = format.next_packet().unwrap() {
        framed.extend(u32::try_from(packet.data.len()).unwrap().to_le_bytes());
        framed.extend(&packet.data);
        // Packet::dur counts only valid frames, excluding pre-skip and EOS
        // padding. Oracle decode returns the complete coded packet duration.
        let duration =
            usize::try_from(moosicbox_ogg_opus::packet_duration(&packet.data).unwrap()).unwrap();
        let start = usize::try_from(packet.trim_start.get()).unwrap();
        let end = usize::try_from(packet.trim_end.get()).unwrap();
        assert_eq!(
            u64::try_from(duration - start - end).unwrap(),
            packet.dur.get(),
            "valid/coded duration mismatch: {config:?}"
        );
        trims.push((duration, start, end));
    }
    let channels = format.tracks()[0]
        .codec_params
        .as_ref()
        .unwrap()
        .audio()
        .unwrap()
        .channels
        .as_ref()
        .unwrap()
        .count();
    let executable = std::env::var_os("MOOSICBOX_OPUS_REFERENCE_ORACLE").expect(
        "live reference test requires MOOSICBOX_OPUS_REFERENCE_ORACLE=/absolute/path/to/qualified/reference_oracle; build the Cargo example as documented in opus_native/libopus/README.md",
    );
    let mut child = Command::new("python3")
        .args([
            "-B",
            "-c",
            r"
import importlib.util
from pathlib import Path
import struct
import sys
client = Path(sys.argv[1]).resolve(strict=True)
spec = importlib.util.spec_from_file_location('moosicbox_reference_client', client)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
channels = int(sys.argv[3])
with module.Oracle(sys.argv[2]) as oracle:
    assert oracle.request('decoder', rate=48000, channels=channels) == {'ok': True}
    source = sys.stdin.buffer
    while True:
        header = source.read(4)
        if not header:
            break
        assert len(header) == 4, 'truncated packet length'
        length, = struct.unpack('<I', header)
        packet = source.read(length)
        assert len(packet) == length, 'truncated packet'
        response = oracle.request('decode', frame_size=5760, packet=list(packet))
        assert len(response['pcm']) == response['samples'] * channels
        sys.stdout.buffer.write(struct.pack('<' + 'h' * len(response['pcm']), *response['pcm']))
",
        ])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../opus_native/libopus/src/oracle.py"
        ))
        .arg(executable)
        .arg(channels.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&framed).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let raw: Vec<_> = output
        .stdout
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect();
    let mut pcm = Vec::new();
    let mut offset = 0;
    for (duration, start, end) in trims {
        pcm.extend_from_slice(
            &raw[offset + start * channels..offset + (duration - end) * channels],
        );
        offset += duration * channels;
    }
    assert_eq!(
        offset,
        raw.len(),
        "oracle complete-packet length: {config:?}"
    );
    pcm
}

/// A control change and the input frame it is requested at.
type ControlChange = (usize, fn(&mut EncoderControl));

/// Requests changes to a running encoder's controls: at each listed frame, the current
/// control as changed by the paired function, applied from the next packet boundary.
struct Controller {
    controls: OpusControls,
    changes: Vec<ControlChange>,
    seen: usize,
}

impl Processor for Controller {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("controller", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> moosicbox_audio_pipeline::Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(
        &mut self,
        data: Data,
        out: &mut Emitter<'_>,
    ) -> moosicbox_audio_pipeline::Result<()> {
        let at = self.seen;
        self.seen += usize::try_from(data.frames()).unwrap();
        for (frame, change) in &self.changes {
            if *frame == at {
                let mut control = self
                    .controls
                    .control()
                    .expect("the native encoder reports its controls");
                change(&mut control);
                self.controls.set(control);
            }
        }
        out.emit(data)
    }
}

// These are acceptance tests for the intended public envelope, including cells
// still blocked by native codec guards. Unsupported is deliberately not success.

// Do not replace the process-global panic hook: tests may run concurrently.
// Libtest captures hook output; the final assertion lists every failed cell.
fn public_case_failure(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("non-string panic payload")
}

fn intended_public_low_rate_playback(mode: OpusEncodeMode, bitrates: &[u32]) {
    let mut failures = Vec::new();
    let mut attempted = 0;
    let mut cells = ProductCells::new(bitrates.len() * 8);
    for &bitrate in bitrates {
        for channels in [1, 2] {
            for frame_size in [480, 960] {
                for (input_rate, input_frames) in [(48_000, 2457), (44_100, 2258)] {
                    let config = Config {
                        mode,
                        sample_rate: 48_000,
                        channels,
                        frame_size,
                        bitrate: Some(bitrate),
                    };
                    if !cells.start(&format!(
                        "{config:?}, input_rate={input_rate}, input_frames={input_frames}"
                    )) {
                        continue;
                    }
                    attempted += 1;
                    let audible = resampled(input_frames, input_rate, 48_000);
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let bytes = encode(config, input_rate, input_frames);
                        // Inspect only bytes emitted by the actual encoder.
                        for toc in tocs(&bytes) {
                            match mode {
                                OpusEncodeMode::Silk => {
                                    assert!(toc < 12, "SILK fallback: {config:?}, toc={toc}");
                                }
                                OpusEncodeMode::Hybrid => assert!(
                                    (12..16).contains(&toc),
                                    "Hybrid fallback: {config:?}, toc={toc}"
                                ),
                                OpusEncodeMode::Auto => {}
                                _ => unreachable!(),
                            }
                        }
                        let full = play(&bytes, None);
                        assert_eq!(full.len(), usize::from(channels), "{config:?}");
                        for plane in &full {
                            assert_eq!(plane.len(), audible, "{config:?}, input_rate={input_rate}");
                            assert!(plane.iter().all(|sample| sample.is_finite()), "{config:?}");
                            assert!(
                                plane.iter().any(|sample| sample.abs() > 0.001),
                                "{config:?}"
                            );
                        }
                        // Exercise a consumer, not only direct playback: decode the
                        // produced Ogg and encode it again, as a transcode does.
                        let reencoded = reencode(bytes.clone(), config)
                            .unwrap_or_else(|error| panic!("transcode {config:?}: {error}"));
                        let replay = play(&reencoded, None);
                        assert_eq!(replay.len(), usize::from(channels));
                        for plane in replay {
                            assert_eq!(plane.len(), audible, "transcode tail: {config:?}");
                            assert!(plane.iter().all(|sample| sample.is_finite()));
                            assert!(
                                plane.iter().any(|sample| sample.abs() > 0.001),
                                "{config:?}"
                            );
                        }
                        let sought = play(&bytes, Some(0.05));
                        assert_eq!(sought.len(), full.len());
                        for (actual, expected) in sought.iter().zip(&full) {
                            assert_eq!(actual, &expected[2400..], "low-rate seek: {config:?}");
                        }
                        assert_gain_applied_once(&bytes, &full, -1536, &format!("{config:?}"));
                    }));
                    cells.finish(
                        outcome
                            .as_ref()
                            .err()
                            .map(|payload| public_case_failure(payload.as_ref())),
                    );
                    if let Err(payload) = outcome {
                        failures.push(format!(
                            "{config:?}, input_rate={input_rate}, input_frames={input_frames}: {}",
                            public_case_failure(payload.as_ref())
                        ));
                    }
                }
            }
        }
    }
    cells.complete();
    assert!(
        failures.is_empty(),
        "{} / {attempted} public player cells failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn intended_public_silk_low_rates_reach_player_and_seek() {
    intended_public_low_rate_playback(OpusEncodeMode::Silk, &[16_000, 24_000, 32_000, 64_000]);
}

#[test]
fn intended_public_hybrid_low_rates_reach_player_and_seek() {
    intended_public_low_rate_playback(OpusEncodeMode::Hybrid, &[32_000, 64_000]);
}

#[test]
fn intended_public_auto_low_budget_mode_controls_reach_player() {
    let mut failures = Vec::new();
    let mut attempted = 0;
    let mut cells = ProductCells::new(8);

    for bitrate in [32_000, 64_000] {
        for channels in [1, 2] {
            for frame_size in [480, 960] {
                let config = Config {
                    mode: OpusEncodeMode::Auto,
                    sample_rate: 48_000,
                    channels,
                    frame_size,
                    bitrate: Some(bitrate),
                };
                if !cells.start(&format!("{config:?}")) {
                    continue;
                }
                attempted += 1;
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let encoder = config.encoder();
                    let controls = encoder.controls();
                    // Hybrid from the second packet, then CELT from the third.
                    let controller = Controller {
                        controls: controls.clone(),
                        changes: vec![
                            (frame_size, |control| control.mode = EncoderMode::Hybrid),
                            (2 * frame_size, |control| control.mode = EncoderMode::Celt),
                        ],
                        seen: 0,
                    };
                    let bytes = encode_result(
                        spec(48_000, usize::from(channels)),
                        input(48_000, channels, 2457),
                        480,
                        vec![Box::new(controller)],
                        encoder,
                    )
                    .unwrap_or_else(|error| panic!("controlled Auto {config:?}: {error}"));
                    assert_eq!(
                        controls.take_rejection(),
                        None,
                        "intended low-budget Hybrid entry and CELT departure: {config:?}"
                    );
                    assert_eq!(controls.control().unwrap().mode, EncoderMode::Celt);
                    let modes: Vec<_> = tocs(&bytes).into_iter().map(toc_mode).collect();
                    assert_eq!(modes[1], EncoderMode::Hybrid, "{config:?}: {modes:?}");
                    // Leaving Hybrid for CELT codes one more packet in the previous mode
                    // (carrying the CELT redundancy frame, as libopus does); CELT follows.
                    assert!(
                        modes[3..].iter().all(|mode| *mode == EncoderMode::Celt),
                        "{config:?}: {modes:?}"
                    );
                    let full = play(&bytes, None);
                    assert_eq!(full.len(), usize::from(channels));
                    for plane in &full {
                        assert_eq!(plane.len(), 2457, "{config:?}");
                        assert!(plane.iter().any(|sample| sample.abs() > 0.001));
                    }
                    let sought = play(&bytes, Some(0.05));
                    assert_eq!(sought.len(), full.len());
                    for (actual, expected) in sought.iter().zip(full) {
                        assert_eq!(actual, &expected[2400..], "controlled seek: {config:?}");
                    }
                }));
                cells.finish(
                    outcome
                        .as_ref()
                        .err()
                        .map(|payload| public_case_failure(payload.as_ref())),
                );
                if let Err(payload) = outcome {
                    failures.push(format!(
                        "{config:?}: {}",
                        public_case_failure(payload.as_ref())
                    ));
                }
            }
        }
    }
    cells.complete();
    assert!(
        failures.is_empty(),
        "{} / {attempted} public player cells failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn intended_public_auto_low_rates_reach_player_and_seek() {
    intended_public_low_rate_playback(OpusEncodeMode::Auto, &[32_000, 64_000]);
}

#[test]
fn selected_modes_reenter_player_with_exact_tail_and_seek() {
    selected_modes(false);
}

#[test]
#[ignore = "requires explicit qualified reference oracle"]
fn selected_modes_match_qualified_public_c_pcm() {
    // Validate opt-in even before doing any native/FFmpeg work.
    assert!(
        std::env::var_os("MOOSICBOX_OPUS_REFERENCE_ORACLE").is_some(),
        "set MOOSICBOX_OPUS_REFERENCE_ORACLE to the qualified Cargo reference_oracle example executable; see opus_native/libopus/README.md"
    );
    selected_modes(true);
}

fn selected_modes(live_reference: bool) {
    for (mode, rate) in [
        (OpusEncodeMode::Celt, 48000),
        (OpusEncodeMode::Silk, 8000),
        (OpusEncodeMode::Silk, 12000),
        (OpusEncodeMode::Silk, 16000),
        (OpusEncodeMode::Hybrid, 48000),
    ] {
        for channels in [1, 2] {
            for divisor in [100, 50] {
                let frame_size = rate as usize / divisor;
                let frames = frame_size * 10 + frame_size / 3;
                let config = Config {
                    mode,
                    sample_rate: rate,
                    channels,
                    frame_size,
                    bitrate: Some(128_000),
                };
                let bytes = encode(config, rate, frames);
                let expected = frames * (48000 / rate) as usize;
                let toc = tocs(&bytes)[0];
                match mode {
                    OpusEncodeMode::Celt => assert!(toc >= 16, "CELT TOC {toc}"),
                    OpusEncodeMode::Silk => assert!(toc < 12, "SILK TOC {toc}"),
                    OpusEncodeMode::Hybrid => assert!((12..16).contains(&toc), "hybrid TOC {toc}"),
                    OpusEncodeMode::Default | OpusEncodeMode::Auto => unreachable!(),
                }
                let external = ffmpeg(&bytes);
                assert_eq!(
                    external.len(),
                    expected * usize::from(channels),
                    "{config:?}"
                );
                let reference = live_reference.then(|| pinned_reference(&bytes, config));
                let decoded = play(&bytes, None);
                assert_eq!(decoded.len(), usize::from(channels));
                for (channel, plane) in decoded.iter().enumerate() {
                    assert_eq!(plane.len(), expected, "{config:?}");
                    assert!(plane.iter().any(|x| x.abs() > 0.001), "{config:?}");
                    if let Some(reference) = &reference {
                        let max_difference = plane
                            .iter()
                            .zip(
                                reference
                                    .iter()
                                    .skip(channel)
                                    .step_by(usize::from(channels)),
                            )
                            .map(|(native, external)| (native - external).abs())
                            .fold(0.0_f32, f32::max);
                        assert!(
                            max_difference == 0.0,
                            "pinned public C PCM mismatch: {config:?}"
                        );
                    }
                }
                for gain in [-1536_i16, 1536] {
                    assert_gain_applied_once(&bytes, &decoded, gain, &format!("{config:?}"));
                }
                // A 50-ms seek retains stream-origin preroll and must be exact.
                let sought = play(&bytes, Some(0.05));
                for (actual, full) in sought.iter().zip(&decoded) {
                    assert_eq!(actual, &full[2400..], "{config:?}");
                }
                let late = play(&bytes, Some(0.09));
                for plane in &late {
                    assert_eq!(
                        plane.len(),
                        expected - 4320,
                        "late seek sample cutoff: {config:?}"
                    );
                    assert!(plane.iter().all(|sample| sample.is_finite()));
                }
                // A transcode forwards this very mode selection.
                let reencoded = reencode(bytes, config).unwrap_or_else(|error| {
                    let maximum = decoded
                        .iter()
                        .flatten()
                        .fold(0.0_f32, |maximum, sample| maximum.max(sample.abs()));
                    panic!(
                        "transcode {config:?}, decoded_frames={}, decoded_peak={maximum}: {error}",
                        decoded[0].len()
                    );
                });
                let replay = play(&reencoded, None);
                assert_eq!(replay[0].len(), expected, "transcode {config:?}");
            }
        }
    }
}

#[test]
#[ignore = "requires explicit qualified reference oracle"]
fn changing_mode_ogg_file_matches_public_c_and_player_seek() {
    assert!(
        std::env::var_os("MOOSICBOX_OPUS_REFERENCE_ORACLE").is_some(),
        "set MOOSICBOX_OPUS_REFERENCE_ORACLE to the qualified Cargo reference_oracle executable"
    );
    for channels in [1_u8, 2] {
        let output = Command::new("python3")
            .arg("-B")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/changing_mode_oracle.py"
            ))
            .arg(channels.to_string())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut records = output.stdout.as_slice();
        let mut packets = Vec::new();
        let mut reference = vec![Vec::new(); usize::from(channels)];
        let mut modes = String::new();
        while !records.is_empty() {
            assert!(records.len() >= 8);
            let size = u32::from_le_bytes(records[..4].try_into().unwrap()) as usize;
            let samples = u32::from_le_bytes(records[4..8].try_into().unwrap()) as usize;
            assert_eq!(samples, 960 * usize::from(channels));
            records = &records[8..];
            assert!(records.len() >= size + samples * 2);
            let packet = records[..size].to_vec();
            let toc = packet[0] >> 3;
            modes.push(if toc < 12 {
                'S'
            } else if toc < 16 {
                'H'
            } else {
                'C'
            });
            records = &records[size..];
            for (index, sample) in records[..samples * 2].as_chunks::<2>().0.iter().enumerate() {
                reference[index % usize::from(channels)]
                    .push(f32::from(i16::from_le_bytes(*sample)) / 32768.0);
            }
            records = &records[samples * 2..];
            packets.push(packet);
        }
        assert_eq!(packets.len(), 42);
        assert_eq!(
            modes,
            [
                "SSSSSS", "HHHHHH", "HCCCCC", "HHHHHH", "SSSSSS", "HCCCCC", "SSSSSS"
            ]
            .concat()
        );
        // Exercise a valid full-delay timeline and an explicit nonzero trim.
        // Neither value claims to be the C encoder's queried lookahead.
        for pre_skip in [0_u16, 137] {
            let audible = 42 * 960 - 117 - usize::from(pre_skip);
            let reference: Vec<Vec<f32>> = reference
                .iter()
                .map(|plane| plane[usize::from(pre_skip)..42 * 960 - 117].to_vec())
                .collect();
            let head = OpusHead::new(channels, pre_skip, 48000).unwrap();
            let mut writer =
                OggOpusWriter::new(Vec::new(), head, &OpusTags::default(), 71).unwrap();
            for packet in &packets {
                writer.write_packet(packet).unwrap();
            }
            let bytes = writer.finish(audible as u64).unwrap();
            let full = play(&bytes, None);
            assert_eq!(
                full, reference,
                "changing-mode persistent PCM channels={channels}"
            );
            let external = ffmpeg(&bytes);
            assert_eq!(external.len(), audible * usize::from(channels));
            assert!(external.iter().any(|sample| sample.abs() > 0.001));
            for gain in [-1536_i16, 1536] {
                assert_gain_applied_once(&bytes, &reference, gain, "changing mode");
            }
            // Origin-preroll seek must reproduce linear PCM exactly.
            let early = play(&bytes, Some(0.05));
            for (actual, expected) in early.iter().zip(&reference) {
                assert_eq!(actual, &expected[2400..]);
            }
            // Later seeks cross codec boundaries with finite preroll. Assert exact
            // presentation cutoff/count, not infinite-history reconstruction identity.
            for (seconds, cutoff) in [(0.31, 14880), (0.65, 31200)] {
                let sought = play(&bytes, Some(seconds));
                for plane in sought {
                    assert_eq!(plane.len(), audible - cutoff);
                    assert!(plane.iter().all(|sample| sample.is_finite()));
                    assert!(plane.iter().any(|sample| sample.abs() > 0.001));
                }
            }
            assert_cut_short_plays_what_it_has(&bytes);
        }
    }
}

/// A file cut short plays what it has: exactly the start of the whole file's audio, up to
/// the last complete page before the cut, and then ends (no error, no silence added).
fn assert_cut_short_plays_what_it_has(bytes: &[u8]) {
    let full = play(bytes, None);
    for cut in [bytes.len() - 1, bytes.len() / 2] {
        let partial = planes(
            &play_blocks_result(&bytes[..cut], None)
                .unwrap_or_else(|error| panic!("a file cut at {cut} failed: {error}")),
        );
        assert_eq!(partial.len(), full.len(), "cut at {cut}");
        for (partial, full) in partial.iter().zip(&full) {
            assert!(
                !partial.is_empty() && partial.len() < full.len(),
                "cut at {cut}: {} of {}",
                partial.len(),
                full.len()
            );
            assert_eq!(partial[..], full[..partial.len()], "cut at {cut}");
        }
    }
}

#[test]
fn a_file_cut_short_plays_what_it_has() {
    for channels in [1, 2] {
        let config = Config {
            mode: OpusEncodeMode::Celt,
            sample_rate: 48_000,
            channels,
            frame_size: 960,
            bitrate: Some(128_000),
        };
        assert_cut_short_plays_what_it_has(&encode(config, 48_000, 48_000));
    }
}

#[test]
fn public_auto_controlled_ogg_reenters_player_with_exact_gain_and_seek() {
    let config = Config {
        mode: OpusEncodeMode::Auto,
        sample_rate: 48_000,
        channels: 2,
        frame_size: 960,
        bitrate: Some(192_000),
    };
    let encoder = config.encoder();
    let controls = encoder.controls();
    // libopus's Auto codes CELT at 192 kbit/s, so the stream asks for hybrid
    // explicitly (an Auto stream's runtime mode control), then lowers its bitrate.
    let controller = Controller {
        controls: controls.clone(),
        changes: vec![
            (0, |control| control.mode = EncoderMode::Hybrid),
            (960, |control| control.bitrate = 64_000),
            (1920, |control| control.bitrate = 32_000),
        ],
        seen: 0,
    };
    let bytes = encode_result(
        spec(48_000, 2),
        input(48_000, 2, 2457),
        480,
        vec![Box::new(controller)],
        encoder,
    )
    .unwrap();
    assert_eq!(controls.take_rejection(), None);
    let control = controls.control().unwrap();
    assert_eq!(
        (control.mode, control.bitrate),
        (EncoderMode::Hybrid, 32_000)
    );
    assert_eq!(controls.active_mode(), Some(EncoderMode::Hybrid));
    // Inspect only packets emitted by the encoder: no synthetic packet injection
    // participates in this regression.
    let packets = packets(&bytes);
    for packet in &packets {
        assert_eq!(
            packet.data[0] >> 3,
            15,
            "controlled Auto must retain fullband Hybrid"
        );
    }
    assert!(packets.len() >= 3);
    assert_eq!(
        packets
            .iter()
            .map(|packet| u64::from(packet.audible_samples()))
            .sum::<u64>(),
        2457
    );
    let decoded = play(&bytes, None);
    assert_eq!(decoded.len(), 2);
    for plane in &decoded {
        assert_eq!(plane.len(), 2457);
        assert!(plane.iter().all(|sample| sample.is_finite()));
        assert!(plane.iter().any(|sample| sample.abs() > 0.001));
    }
    let sought = play(&bytes, Some(0.05));
    assert_eq!(sought.len(), 2);
    for (actual, expected) in sought.iter().zip(&decoded) {
        assert_eq!(actual, &expected[2400..]);
    }
    for gain in [-1536, 1536] {
        assert_gain_applied_once(&bytes, &decoded, gain, "controlled Auto");
    }
    // Steady Auto re-encodes without any controls.
    let steady = reencode(bytes, config).unwrap();
    for plane in play(&steady, None) {
        assert_eq!(plane.len(), 2457);
        assert!(plane.iter().any(|sample| sample.abs() > 0.001));
    }
}

#[test]
fn stereo_fullband_hybrid_low_bitrates_reenter_player_and_transcode() {
    for bitrate in [32_000, 64_000] {
        for frame_size in [480, 960] {
            let frames = 2457;
            let config = Config {
                mode: OpusEncodeMode::Hybrid,
                sample_rate: 48_000,
                channels: 2,
                frame_size,
                bitrate: Some(bitrate),
            };
            let bytes = encode(config, 48_000, frames);
            for toc in tocs(&bytes) {
                assert_eq!(
                    toc,
                    if frame_size == 480 { 14 } else { 15 },
                    "fullband Hybrid, not a fallback: {config:?}"
                );
            }
            let decoded = play(&bytes, None);
            assert_eq!(decoded.len(), 2, "{config:?}");
            for plane in &decoded {
                assert_eq!(plane.len(), frames, "{config:?}");
                assert!(plane.iter().all(|sample| sample.is_finite()), "{config:?}");
                assert!(
                    plane.iter().any(|sample| sample.abs() > 0.001),
                    "{config:?}"
                );
            }
            for gain in [-1536, 1536] {
                assert_gain_applied_once(&bytes, &decoded, gain, &format!("{config:?}"));
            }
            let sought = play(&bytes, Some(0.05));
            assert_eq!(sought.len(), 2, "{config:?}");
            for (actual, expected) in sought.iter().zip(&decoded) {
                assert_eq!(actual, &expected[2400..], "seek exact tail: {config:?}");
            }
            let reencoded = reencode(bytes, config)
                .unwrap_or_else(|error| panic!("transcode {config:?}: {error}"));
            let replay = play(&reencoded, None);
            assert_eq!(replay.len(), 2, "{config:?}");
            for plane in replay {
                assert_eq!(plane.len(), frames, "transcode clock: {config:?}");
                assert!(plane.iter().all(|sample| sample.is_finite()), "{config:?}");
                assert!(
                    plane.iter().any(|sample| sample.abs() > 0.001),
                    "{config:?}"
                );
            }
        }
    }
}

#[test]
fn stereo_silk_low_bitrate_product_regression() {
    for (rate, bitrate) in [(8000_u32, 32000), (16000, 64000)] {
        let config = Config {
            mode: OpusEncodeMode::Silk,
            sample_rate: rate,
            channels: 2,
            bitrate: Some(bitrate),
            frame_size: rate as usize / 100,
        };
        let frames = config.frame_size * 2 + 7;
        let decoded = play(&encode(config, rate, frames), None);
        assert_eq!(decoded.len(), 2, "{config:?}");
        for channel in decoded {
            assert_eq!(
                channel.len(),
                frames * (48000 / rate) as usize,
                "{config:?}"
            );
            assert!(
                channel.iter().all(|sample| sample.is_finite()),
                "{config:?}"
            );
        }
    }
}

#[test]
fn resampled_final_fft_chunk_preserves_exact_length_and_chunk_independence() {
    for (input_rate, output_rate, mode) in [
        (48000_u32, 16000_u32, OpusEncodeMode::Silk),
        (44100, 48000, OpusEncodeMode::Celt),
        (48000, 24000, OpusEncodeMode::Celt),
    ] {
        for frames in [1023_usize, 1024, 1025, 2457, 4097] {
            let config = Config {
                mode,
                sample_rate: output_rate,
                channels: 2,
                frame_size: usize::try_from(output_rate / 50).unwrap(),
                bitrate: None,
            };
            let mut results = Vec::new();
            for block_frames in [frames, 13] {
                let bytes = encode_result(
                    spec(input_rate, 2),
                    input(input_rate, 2, frames),
                    block_frames,
                    config.converters(input_rate),
                    config.encoder(),
                )
                .unwrap();
                let eos = bytes
                    .windows(4)
                    .rposition(|window| window == b"OggS")
                    .unwrap();
                let granule = u64::from_le_bytes(bytes[eos + 6..eos + 14].try_into().unwrap());
                let pre_skip = u16::from_le_bytes(bytes[38..40].try_into().unwrap());
                let expected = u64::try_from(resampled(frames, input_rate, output_rate)).unwrap()
                    * u64::from(48000 / output_rate);
                assert_eq!(
                    granule - u64::from(pre_skip),
                    expected,
                    "{input_rate}->{output_rate} frames={frames} block={block_frames}"
                );
                let decoded = play(&bytes, None);
                assert_eq!(decoded.len(), 2);
                for plane in decoded {
                    assert_eq!(u64::try_from(plane.len()).unwrap(), expected);
                    assert!(plane.iter().any(|sample| sample.abs() > 0.001));
                }
                results.push(bytes);
            }
            assert_eq!(
                results[0], results[1],
                "PCM block size changed encoded output: {input_rate}->{output_rate} frames={frames}"
            );
        }
    }
}

#[test]
fn product_pcm_saturation_matches_explicit_clamping_and_rejects_nonfinite() {
    for mode in [
        OpusEncodeMode::Celt,
        OpusEncodeMode::Silk,
        OpusEncodeMode::Hybrid,
    ] {
        let config = Config {
            mode,
            sample_rate: 48000,
            channels: 2,
            frame_size: 960,
            bitrate: None,
        };
        let mut original = input(48000, 2, 2457);
        for plane in &mut original {
            for (index, sample) in plane.iter_mut().enumerate() {
                *sample = match index % 5 {
                    0 => 1.003_860_8,
                    1 => -1.003_860_8,
                    2 => 1.0,
                    3 => -1.0,
                    _ => *sample,
                };
            }
        }
        let clamped: Vec<Vec<f32>> = original
            .iter()
            .map(|plane| plane.iter().map(|s| s.clamp(-1.0, 1.0)).collect())
            .collect();
        let encode_planes = |planes: Vec<Vec<f32>>| {
            encode_result(spec(48000, 2), planes, 480, vec![], config.encoder())
        };
        let expected = encode_planes(clamped).unwrap();
        let actual = encode_planes(original).unwrap();
        assert_eq!(actual, expected, "product saturation policy {mode:?}");
        // Non-finite input fails the encode; it is not coded as something else.
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut invalid = input(48000, 2, 2457);
            invalid[0][1000] = value;
            let error = encode_planes(invalid).expect_err(&format!("{mode:?} accepted {value}"));
            assert!(error.message.contains("Opus"), "{mode:?} {value}: {error}");
        }
    }
}

#[test]
fn unsupported_mode_combinations_are_errors_not_fallbacks() {
    for config in [
        Config {
            mode: OpusEncodeMode::Silk,
            sample_rate: 48_000,
            channels: 2,
            frame_size: 120,
            bitrate: None,
        },
        Config {
            mode: OpusEncodeMode::Hybrid,
            sample_rate: 16000,
            channels: 2,
            frame_size: 320,
            bitrate: None,
        },
        Config {
            mode: OpusEncodeMode::Hybrid,
            sample_rate: 48_000,
            channels: 2,
            frame_size: 120,
            bitrate: None,
        },
    ] {
        assert!(
            encode_with(config, config.sample_rate, 2457, config.encoder()).is_err(),
            "{config:?}"
        );
    }
}

// Diagnostic selection never changes the default acceptance matrix. Use --nocapture.
struct ProductCells {
    selector: Option<usize>,
    expected: usize,
    seen: usize,
    started: usize,
    passed: usize,
    current: String,
}
impl ProductCells {
    fn new(expected: usize) -> Self {
        let selector = std::env::var("MOOSICBOX_OPUS_PRODUCT_CELL")
            .ok()
            .map(|value| {
                value
                    .parse::<usize>()
                    .expect("MOOSICBOX_OPUS_PRODUCT_CELL must be a zero-based cell index")
            });
        Self {
            selector,
            expected,
            seen: 0,
            started: 0,
            passed: 0,
            current: String::new(),
        }
    }
    fn start(&mut self, context: &str) -> bool {
        let index = self.seen;
        self.seen += 1;
        if self.selector.is_some_and(|selected| selected != index) {
            return false;
        }
        self.started += 1;
        self.current = format!("cell={index} {context}");
        eprintln!("PRODUCT_CELL_START {}", self.current);
        true
    }
    fn finish(&mut self, error: Option<&str>) {
        if let Some(error) = error {
            eprintln!("PRODUCT_CELL_FAIL {}: {error}", self.current);
        } else {
            self.passed += 1;
            eprintln!("PRODUCT_CELL_PASS {}", self.current);
        }
    }
    fn complete(&self) {
        eprintln!(
            "PRODUCT_COVERAGE kind={} expected={} seen={} attempted={} passed={} failed={} omitted={}",
            if self.selector.is_some() {
                "PARTIAL_DIAGNOSTIC"
            } else {
                "FULL"
            },
            self.expected,
            self.seen,
            self.started,
            self.passed,
            self.started - self.passed,
            self.expected - self.started
        );
        assert_eq!(
            self.seen, self.expected,
            "acceptance matrix enumeration changed"
        );
        assert!(self.started > 0, "cell selector matched zero cells");
        if self.selector.is_none() {
            assert_eq!(self.started, self.expected);
        }
    }
}
