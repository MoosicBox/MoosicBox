//! Native decoder parity sweep against pinned C.
//!
//! `decoder_sweep_oracle.py` has pinned C `opus_encode` code a deterministic
//! set of streams across applications, forced modes, rates, layouts,
//! durations (2.5..120 ms), bitrates (CBR, VBR, constrained VBR),
//! complexities, in-band FEC, DTX and mid-stream mode, bandwidth and bitrate
//! switches (with their redundant frames), on synthetic tones, sweeps, noise,
//! silence, clicks, speech- and music-like content. Pinned C decodes each
//! stream, concealing deterministic losses or recovering them through FEC.
//! Further streams are decoded at another rate or channel count than they
//! were encoded with, with decoder gain, through the float output API, or as
//! multistream streams with remapped decoder layouts. Streams the native
//! encoder codes in every mode (CELT, SILK, Hybrid, and Auto with runtime
//! switches) are decoded by pinned C and the native decoder alike.
//! The native decoder must reproduce every decoded sample exactly (0 LSB).
//!
//! Streams that once diverged are kept as recorded fixtures (see
//! [`FIXTURES`]), which run without the oracle.
#![cfg(all(feature = "silk", feature = "celt", feature = "hybrid"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use moosicbox_opus_native::multistream::{MultistreamDecoder, MultistreamLayout};
use moosicbox_opus_native::{Channels, Decoder, SampleRate};
use std::process::Command;

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    const fn bytes(&mut self, count: usize) -> &[u8] {
        let (head, tail) = self.0.split_at(count);
        self.0 = tail;
        head
    }

    fn u32(&mut self) -> usize {
        u32::from_le_bytes(self.bytes(4).try_into().unwrap()) as usize
    }

    const fn u8(&mut self) -> u8 {
        self.bytes(1)[0]
    }
}

/// Stream-format magic of streams that carry decoder settings; older
/// recordings start with the stream count and use the encode format.
const MAGIC: usize = 0x3250_5753;

/// The native decoder(s) a stream is replayed through.
enum Native {
    /// An elementary decoder, and optionally a second one replaying the
    /// stream through the float API.
    Elementary(Box<Decoder>, Option<Box<Decoder>>),
    Multistream(Box<MultistreamDecoder>),
}

impl Native {
    fn new(
        rate: u32,
        channels: usize,
        gain: i16,
        flags: usize,
        layout: Option<MultistreamLayout>,
    ) -> Self {
        let rate = SampleRate::from_hz(rate).unwrap();
        if let Some(layout) = layout {
            let mut decoder = MultistreamDecoder::new(rate, layout).unwrap();
            decoder.set_gain(gain);
            return Self::Multistream(Box::new(decoder));
        }
        let make = || {
            let mut decoder = Decoder::new(
                rate,
                if channels == 1 {
                    Channels::Mono
                } else {
                    Channels::Stereo
                },
            )
            .unwrap();
            decoder.set_gain(gain);
            Box::new(decoder)
        };
        Self::Elementary(make(), (flags & 1 != 0).then(make))
    }

    /// Decode one step; a float replay must equal the i16 samples / 32768.
    fn decode(
        &mut self,
        data: Option<&[u8]>,
        output: &mut [i16],
        request: usize,
        fec: bool,
    ) -> moosicbox_opus_native::Result<usize> {
        match self {
            Self::Multistream(decoder) => decoder.decode(data, output, request, fec),
            Self::Elementary(decoder, float) => {
                let count = decoder.decode(data, output, fec)?;
                if let Some(float) = float {
                    let mut pcm = vec![0.0_f32; output.len()];
                    let floats = float.decode_float(data, &mut pcm, fec)?;
                    let channels = output.len() / request;
                    if floats != count
                        || pcm[..count * channels]
                            .iter()
                            .zip(&*output)
                            .any(|(&f, &i)| f.to_bits() != (f32::from(i) / 32768.0).to_bits())
                    {
                        return Err(moosicbox_opus_native::Error::DecodeFailed(
                            "float output differs from i16 output / 32768".into(),
                        ));
                    }
                }
                Ok(count)
            }
        }
    }
}

/// First difference of one decode step from pinned C, if any.
fn compare(
    name: &str,
    step: usize,
    kind: u8,
    packet: &[u8],
    result: moosicbox_opus_native::Result<usize>,
    (output, expected, channels): (&[i16], &[i16], usize),
) -> Option<String> {
    let samples = expected.len() / channels;
    match result {
        Ok(count) if count == samples => {
            let actual = &output[..count * channels];
            actual
                .iter()
                .zip(expected)
                .position(|(a, b)| a != b)
                .map(|position| {
                    let largest = actual
                        .iter()
                        .zip(expected)
                        .map(|(&a, &b)| (i32::from(a) - i32::from(b)).abs())
                        .max()
                        .unwrap_or(0);
                    format!(
                        "{name}: step {step} (kind {kind}, toc {:02x?}) sample {} channel {}: {largest} LSB",
                        packet.first(),
                        position / channels,
                        position % channels
                    )
                })
        }
        Ok(count) => Some(format!(
            "{name}: step {step} (kind {kind}) decoded {count} samples, C {samples}"
        )),
        Err(error) => Some(format!(
            "{name}: step {step} (kind {kind}, toc {:02x?}) native error {error}",
            packet.first()
        )),
    }
}

/// Replay streams in the oracle's binary format with the native decoder;
/// return a description of every stream that differs from pinned C, and the
/// stream count.
fn replay(bytes: &[u8]) -> (Vec<String>, usize) {
    let mut reader = Reader(bytes);
    let mut streams = reader.u32();
    let settings = streams == MAGIC;
    if settings {
        streams = reader.u32();
    }
    let mut failures = Vec::new();
    for _ in 0..streams {
        let rate = u32::try_from(reader.u32()).unwrap();
        let channels = reader.u32();
        let (gain, flags, layout) = if settings {
            let gain =
                i16::try_from(i32::from_le_bytes(reader.bytes(4).try_into().unwrap())).unwrap();
            let flags = reader.u32();
            let streams = u8::try_from(reader.u32()).unwrap();
            let coupled = u8::try_from(reader.u32()).unwrap();
            let length = reader.u32();
            let mapping = reader.bytes(length).to_vec();
            let layout =
                (streams > 0).then(|| MultistreamLayout::new(streams, coupled, mapping).unwrap());
            (gain, flags, layout)
        } else {
            (0, 0, None)
        };
        let length = reader.u32();
        let name = String::from_utf8(reader.bytes(length).to_vec()).unwrap();
        let step_count = reader.u32();
        let mut decoder = Native::new(rate, channels, gain, flags, layout);
        let mut failure = None;
        for step in 0..step_count {
            let kind = reader.u8();
            let request = reader.u32();
            let length = reader.u32();
            let packet = reader.bytes(length).to_vec();
            let samples = reader.u32();
            let expected: Vec<i16> = reader
                .bytes(samples * channels * 2)
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&bytes| i16::from_le_bytes(bytes))
                .collect();
            if failure.is_some() {
                continue;
            }
            let mut output = vec![0_i16; request * channels];
            let data = (kind != 1).then_some(packet.as_slice());
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                decoder.decode(data, &mut output, request, kind == 2)
            }));
            let Ok(result) = outcome else {
                failure = Some(format!(
                    "{name}: step {step} (kind {kind}, toc {:02x?}) native decoder panicked",
                    packet.first()
                ));
                continue;
            };
            failure = compare(
                &name,
                step,
                kind,
                &packet,
                result,
                (&output, &expected, channels),
            );
        }
        failures.extend(failure);
    }
    (failures, streams)
}

/// Generate one shard's streams with pinned C and replay them natively.
fn shard(executable: &std::ffi::OsStr, index: usize, shards: usize) -> (Vec<String>, usize) {
    let mut command = Command::new("python3");
    command
        .arg("-B")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/decoder_sweep_oracle.py"
        ))
        .args([index.to_string(), shards.to_string()])
        .env("MOOSICBOX_OPUS_REFERENCE_ORACLE", executable);
    if let Some(filter) = std::env::var_os("MOOSICBOX_OPUS_SWEEP_FILTER") {
        command.arg(filter);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "sweep oracle shard {index}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    replay(&output.stdout)
}

/// Deterministic LCG for the native-encoder streams.
struct Lcg(u32);

impl Lcg {
    const fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0
    }

    const fn below(&mut self, n: u32) -> u32 {
        (self.next() >> 8) % n
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(u32::try_from(items.len()).unwrap()) as usize]
    }
}

/// Normalized interleaved input of `frames` frames for a native-encoder stream.
// Synthetic test content: float approximations and casts are immaterial.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::suboptimal_flops
)]
fn native_content(kind: u32, rate: u32, channels: usize, samples: usize, seed: u32) -> Vec<f32> {
    let mut rng = Lcg(seed);
    let rate = rate as f32;
    let mut phase = [0.0_f32; 2];
    let mut pcm = Vec::with_capacity(samples * channels);
    for n in 0..samples {
        let t = n as f32 / rate;
        // Switch content every 0.2 s for kind 6.
        let segment = if kind == 6 {
            (n * 5 / rate as usize) as u32 % 6
        } else {
            kind
        };
        for (c, phase) in phase.iter_mut().enumerate().take(channels) {
            let noise = (rng.next() >> 8) as f32 / 8_388_608.0 - 1.0;
            let value = match segment {
                0 => 0.5 * (std::f32::consts::TAU * (440.0 + 110.0 * c as f32) * t).sin(),
                1 => {
                    let f = 50.0 + (rate / 2.2 - 50.0) * (n as f32 / samples as f32);
                    *phase += std::f32::consts::TAU * f / rate;
                    0.4 * phase.sin()
                }
                2 => 0.3 * noise,
                3 => 0.0,
                4 => {
                    let pitch = 120.0 + 30.0 * (std::f32::consts::TAU * 1.7 * t).sin();
                    *phase += std::f32::consts::TAU * pitch / rate;
                    let syllable = (std::f32::consts::TAU * 3.1 * t).sin().abs();
                    let voiced: f32 = (1..12)
                        .filter(|&h| h as f32 * pitch < rate / 2.2)
                        .map(|h| (*phase * h as f32).sin() * 0.85_f32.powi(h))
                        .sum();
                    0.25 * syllable * voiced + 0.003 * noise
                }
                _ => {
                    let chord = [220.0, 277.18, 329.63, 440.0, 1318.5_f32];
                    chord
                        .iter()
                        .filter(|&&f| f < rate / 2.2)
                        .map(|f| {
                            0.12 * (std::f32::consts::TAU * f * (1.0 + 0.002 * c as f32) * t).sin()
                        })
                        .sum::<f32>()
                        + 0.01 * noise
                }
            };
            pcm.push(value.clamp(-1.0, 1.0));
        }
    }
    pcm
}

/// Native-encoder streams of one shard, in the oracle's decode-mode input
/// format, and the count of configurations the native encoder rejects.
/// `variants` streams are drawn per mode, rate and layout.
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn native_streams(
    (index, shards): (usize, usize),
    variants: usize,
    filter: Option<&str>,
) -> (Vec<u8>, usize, usize) {
    use moosicbox_opus_native::{Bandwidth, Encoder, EncoderConfig, EncoderControl, EncoderMode};
    let rates = [8000_u32, 12000, 16000, 24000, 48000];
    let tenths = [25_usize, 50, 100, 200, 400, 600, 800, 1000, 1200];
    let bitrates = [
        6000_u32, 8000, 12000, 16000, 24000, 32000, 48000, 64000, 96000, 128_000, 256_000,
    ];
    let gains = [0_i16, 0, 0, 256, -1536, 4096, 32767, -32768];
    let modes = [
        EncoderMode::Celt,
        EncoderMode::Silk,
        EncoderMode::Hybrid,
        EncoderMode::Auto,
    ];
    let mut rng = Lcg(0x0E7C_0DE5);
    let mut out = Vec::new();
    let mut count = 0_usize;
    let mut rejected = 0_usize;
    let mut stream_index = 0_usize;
    for mode in modes {
        for rate in rates {
            for channels in [1_usize, 2] {
                for _ in 0..variants {
                    let tenth = rng.pick(&tenths);
                    let bitrate = rng.pick(&bitrates) * u32::try_from(channels).unwrap();
                    let kind = rng.below(7);
                    let loss = rng.below(4) * 5;
                    let fec = rng.below(2) == 0;
                    let same = rng.below(3) != 0;
                    let dec_rate = if same { rate } else { rng.pick(&rates) };
                    let dec_channels = if same {
                        channels
                    } else {
                        1 + rng.below(2) as usize
                    };
                    let gain = rng.pick(&gains);
                    let float = rng.below(4) == 0;
                    let seed = rng.next();
                    let this = stream_index;
                    stream_index += 1;
                    let name = format!(
                        "native{this:04}-{mode:?}-{rate}-{channels}ch-{}ms-{bitrate}-k{kind}-loss{loss}{}-dec{dec_rate}-{dec_channels}ch-gain{gain}{}",
                        tenth as f32 / 10.0,
                        if fec { "-fec" } else { "" },
                        if float { "-float" } else { "" }
                    );
                    if this % shards != index || filter.is_some_and(|f| !name.contains(f)) {
                        continue;
                    }
                    let frame = rate as usize * tenth / 10_000;
                    let config = EncoderConfig {
                        sample_rate: SampleRate::from_hz(rate).unwrap(),
                        channels: if channels == 1 {
                            Channels::Mono
                        } else {
                            Channels::Stereo
                        },
                        bitrate,
                        frame_size: frame,
                    };
                    let encoder = match mode {
                        EncoderMode::Celt => Encoder::new(config),
                        EncoderMode::Silk => Encoder::new_silk(config),
                        EncoderMode::Hybrid => Encoder::new_hybrid(config),
                        EncoderMode::Auto => Encoder::new_auto(config),
                    };
                    let Ok(mut encoder) = encoder else {
                        rejected += 1;
                        continue;
                    };
                    let frames = (6000 / tenth).clamp(6, 30);
                    let pcm = native_content(kind, rate, channels, frames * frame, seed);
                    let mut packets = Vec::new();
                    let mut controls = Lcg(seed ^ 0x5A5A);
                    for (i, block) in pcm.chunks_exact(frame * channels).enumerate() {
                        if mode == EncoderMode::Auto && i % 5 == 4 {
                            // Runtime switches; unqualified ones are rejected unchanged.
                            let _ = encoder.set_control(EncoderControl {
                                bitrate: controls.pick(&bitrates)
                                    * u32::try_from(channels).unwrap(),
                                bandwidth: controls.pick(&[
                                    Bandwidth::Narrowband,
                                    Bandwidth::Mediumband,
                                    Bandwidth::Wideband,
                                    Bandwidth::SuperWideband,
                                    Bandwidth::Fullband,
                                ]),
                                mode: controls.pick(&modes),
                            });
                        }
                        packets.push(encoder.encode(block).unwrap());
                    }
                    packets.extend(encoder.finish().unwrap());
                    let request = frame * dec_rate as usize / rate as usize;
                    let mut dropped = vec![false; packets.len()];
                    let mut steps = Vec::new();
                    for i in 0..packets.len() {
                        if i > 0
                            && i + 1 < packets.len()
                            && !dropped[i - 1]
                            && controls.below(100) < loss * 2
                        {
                            dropped[i] = true;
                        }
                        let (kind, request, packet): (u8, usize, &[u8]) = if !dropped[i] {
                            (0, 5760, &packets[i])
                        } else if fec && controls.below(2) == 0 {
                            (2, request, &packets[i + 1])
                        } else {
                            (1, request, &[])
                        };
                        steps.push((kind, request, packet.to_vec()));
                    }
                    let push = |out: &mut Vec<u8>, value: usize| {
                        out.extend_from_slice(&u32::try_from(value).unwrap().to_le_bytes());
                    };
                    push(&mut out, dec_rate as usize);
                    push(&mut out, dec_channels);
                    out.extend_from_slice(&i32::from(gain).to_le_bytes());
                    push(&mut out, usize::from(float));
                    push(&mut out, name.len());
                    out.extend_from_slice(name.as_bytes());
                    push(&mut out, steps.len());
                    for (kind, request, packet) in steps {
                        out.push(kind);
                        push(&mut out, request);
                        push(&mut out, packet.len());
                        out.extend_from_slice(&packet);
                    }
                    count += 1;
                }
            }
        }
    }
    let mut input = u32::try_from(count).unwrap().to_le_bytes().to_vec();
    input.extend(out);
    (input, count, rejected)
}

/// Code one shard natively, decode it with pinned C and replay it natively.
fn native_shard(
    executable: &std::ffi::OsStr,
    index: usize,
    shards: usize,
) -> (Vec<String>, usize, usize) {
    use std::io::Write;
    let filter = std::env::var("MOOSICBOX_OPUS_SWEEP_FILTER").ok();
    // Native encoding is cheap next to the oracle's: four draws per variant.
    let variants = 4 * std::env::var("MOOSICBOX_OPUS_SWEEP_VARIANTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5_usize);
    let (input, count, rejected) = native_streams((index, shards), variants, filter.as_deref());
    let mut child = Command::new("python3")
        .arg("-B")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/decoder_sweep_oracle.py"
        ))
        .arg("decode")
        .env("MOOSICBOX_OPUS_REFERENCE_ORACLE", executable)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(
        output.status.success(),
        "native sweep oracle shard {index}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (failures, streams) = replay(&output.stdout);
    assert_eq!(streams, count);
    (failures, streams, rejected)
}

#[test]
#[ignore = "requires MOOSICBOX_OPUS_REFERENCE_ORACLE qualified Cargo runner"]
fn native_encoder_streams_decode_identically_in_both_decoders() {
    let executable = std::env::var_os("MOOSICBOX_OPUS_REFERENCE_ORACLE").expect(
        "set MOOSICBOX_OPUS_REFERENCE_ORACLE to the qualified reference_oracle; see libopus/README.md",
    );
    let shards = std::env::var("MOOSICBOX_OPUS_SWEEP_SHARDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4_usize);
    let results: Vec<_> = std::thread::scope(|scope| {
        #[allow(clippy::needless_collect)]
        let handles: Vec<_> = (0..shards)
            .map(|index| {
                let executable = executable.clone();
                scope.spawn(move || native_shard(&executable, index, shards))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let streams: usize = results.iter().map(|(_, count, _)| count).sum();
    let rejected: usize = results.iter().map(|(_, _, rejected)| rejected).sum();
    let failures: Vec<_> = results.into_iter().flat_map(|(f, _, _)| f).collect();
    println!(
        "NATIVE ENCODER SWEEP streams={streams} rejected_configurations={rejected} failures={}",
        failures.len()
    );
    for failure in &failures {
        println!("SWEEP FAIL {failure}");
    }
    assert!(streams > 0, "the sweep selected no streams");
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A native-encoder sweep stream whose explicit SILK encoding (24 kHz
/// stereo, 100 ms, switching content) overflowed a checked LPC prediction
/// sum in debug builds; the accumulation wraps, as in release builds.
#[test]
fn native_sweep_silk_stream_encodes_in_debug_builds() {
    let (_, count, rejected) = native_streams((0, 1), 20, Some("native0345-Silk-24000-2ch-100ms-"));
    assert_eq!((count, rejected), (1, 0));
}

/// Streams from the sweep that once diverged, recorded with pinned C's
/// decoded output (`tests/fixtures/decoder_sweep`, the oracle's format, cut
/// just past the first divergence):
///
/// * `silk_lpc_saturation_16k`: SILK WB 20 ms at 192 kbit/s CBR on a sweep
///   to Nyquist drives LPC synthesis into saturation. `silk_LSHIFT_SAT32`
///   limits before shifting (bound `(i32::MAX >> 4) << 4`), and PLC adds the
///   prediction with saturation, as `decode_core.c` and `PLC.c` do.
/// * `silk_stereo_lbrr_side_coding_16k`: SILK WB 40 ms stereo with in-band
///   FEC. A side-channel LBRR frame whose previous LBRR frame is absent is
///   coded independently even when the mid channel's previous one exists.
/// * `silk_plc_small_pitch_gain_16k`: SILK WB 20 ms stereo; the side
///   channel's last voiced frame has a pitch gain so small that PLC.c's
///   `silk_SMULBB` boost of the concealment tap wraps (to a negative tap).
/// * `hybrid_swb_fec_end_band_24k`: hybrid SWB 20 ms stereo with in-band
///   FEC. FEC decoding conceals the CELT layer up to the packet's bandwidth
///   (end band 19), not fullband.
/// * `silk_plc_energy_geometry_12k`: SILK MB 60 ms stereo, concealed after a
///   frame-length change. `silk_PLC_energy` measures the decoder's current
///   subframes; only the noise start uses the stored PLC geometry.
/// * `silk_plc_recovery_gain_wrap_12k`: SILK MB 60 ms; after concealment the
///   recovery gain exceeds unity and `silk_SMULWB`'s result wraps to 16 bits
///   (it panicked before).
/// * `silk_side_lbrr_ltp_scaling_8k`: SILK NB 80 ms stereo whose side channel
///   alone carries LBRR. A conditionally coded LBRR frame has no LTP scaling
///   index; the decoder keyed it on the frame index instead.
/// * `silk_fec_plc_rate_change_12k`: FEC decoding of a narrowband packet
///   (without LBRR) after mediumband frames conceals at the new rate with the
///   previous LPC zeroed until a frame decodes, as after any reset.
/// * `celt_silence_after_plc_fold_24k`: CELT 20 ms; a silence frame after
///   pitch-based concealment first folds the concealed tail into the overlap
///   (`prefilter_and_fold`), as every decoded frame does.
/// * `celt_imdct_saturation_48k`: CELT fullband at 510 kbit/s on a loud
///   signal; `celt_synthesis` saturates the IMDCT output (not the overlap
///   tail) to `SIG_SAT` before the postfilter and deemphasis.
/// * `silk_plc_rate_change_clears_voicing_24k`: SILK NB voiced frames, then
///   FEC of a hybrid SWB packet without LBRR. The internal-rate change clears
///   `prevSignalType`, so the concealment attenuates as for unvoiced speech.
/// * `silk_fec_concealment_follows_signal_type_12k`: SILK 40 ms with in-band
///   FEC; concealment attenuation follows the decoder's `prevSignalType`
///   rather than a separately kept (stale) voicing flag.
/// * `celt_plc_end_band_after_silk_redundancy_48k`: SILK NB 100 ms ending in
///   SILK-to-CELT redundancy, a loss concealed by CELT, then SILK MB. Every
///   frame (SILK-only included) sets the CELT end band, so the noise PLC of
///   the CELT-to-SILK transition stops at band 13, not 21.
/// * `celt_plc_end_band_after_redundancy_loss_16k`: SILK NB 120 ms with
///   SILK-to-CELT redundancy, then a loss whose CELT noise PLC uses the
///   narrowband end band.
/// * `silk_fec_after_celt_concealment_12k`: empty SILK constituents after
///   CELT are concealed by CELT, then an FEC request for a SILK packet.
///   FEC gates on the last packet's mode (`st->mode`), not the concealment
///   mode; it then resets SILK and fades in from CELT concealment.
/// * `gain_transition_applied_twice_float_16k_to_8k`: a 16 kHz SILK stream
///   decoded at 8 kHz with -6 dB gain, also through the float API. The
///   transition audio of a SILK-to-CELT frame comes from `opus_decode_frame`
///   with the gain applied, and the faded frame applies it again.
/// * `gain_celt_to_silk_transition_applied_twice_48k_to_12k`: likewise for
///   the CELT concealment a CELT-to-SILK frame fades from (48 kHz stereo
///   decoded at 12 kHz, -1 dB).
/// * `multistream_request_limited_to_120ms_5_1_24k_to_12k`: 5.1 multistream
///   decoded at 12 kHz with gain; a request above 120 ms is limited to
///   120 ms, as `opus_multistream_decode` does, rather than rejected.
const FIXTURES: &[(&str, &[u8])] = &[
    (
        "silk_side_lbrr_ltp_scaling_8k",
        include_bytes!("fixtures/decoder_sweep/silk_side_lbrr_ltp_scaling_8k.bin"),
    ),
    (
        "silk_fec_plc_rate_change_12k",
        include_bytes!("fixtures/decoder_sweep/silk_fec_plc_rate_change_12k.bin"),
    ),
    (
        "silk_plc_energy_geometry_12k",
        include_bytes!("fixtures/decoder_sweep/silk_plc_energy_geometry_12k.bin"),
    ),
    (
        "silk_plc_recovery_gain_wrap_12k",
        include_bytes!("fixtures/decoder_sweep/silk_plc_recovery_gain_wrap_12k.bin"),
    ),
    (
        "silk_plc_small_pitch_gain_16k",
        include_bytes!("fixtures/decoder_sweep/silk_plc_small_pitch_gain_16k.bin"),
    ),
    (
        "hybrid_swb_fec_end_band_24k",
        include_bytes!("fixtures/decoder_sweep/hybrid_swb_fec_end_band_24k.bin"),
    ),
    (
        "silk_lpc_saturation_16k",
        include_bytes!("fixtures/decoder_sweep/silk_lpc_saturation_16k.bin"),
    ),
    (
        "silk_stereo_lbrr_side_coding_16k",
        include_bytes!("fixtures/decoder_sweep/silk_stereo_lbrr_side_coding_16k.bin"),
    ),
    (
        "celt_silence_after_plc_fold_24k",
        include_bytes!("fixtures/decoder_sweep/celt_silence_after_plc_fold_24k.bin"),
    ),
    (
        "celt_imdct_saturation_48k",
        include_bytes!("fixtures/decoder_sweep/celt_imdct_saturation_48k.bin"),
    ),
    (
        "silk_plc_rate_change_clears_voicing_24k",
        include_bytes!("fixtures/decoder_sweep/silk_plc_rate_change_clears_voicing_24k.bin"),
    ),
    (
        "silk_fec_concealment_follows_signal_type_12k",
        include_bytes!("fixtures/decoder_sweep/silk_fec_concealment_follows_signal_type_12k.bin"),
    ),
    (
        "celt_plc_end_band_after_silk_redundancy_48k",
        include_bytes!("fixtures/decoder_sweep/celt_plc_end_band_after_silk_redundancy_48k.bin"),
    ),
    (
        "celt_plc_end_band_after_redundancy_loss_16k",
        include_bytes!("fixtures/decoder_sweep/celt_plc_end_band_after_redundancy_loss_16k.bin"),
    ),
    (
        "silk_fec_after_celt_concealment_12k",
        include_bytes!("fixtures/decoder_sweep/silk_fec_after_celt_concealment_12k.bin"),
    ),
    (
        "gain_transition_applied_twice_float_16k_to_8k",
        include_bytes!("fixtures/decoder_sweep/gain_transition_applied_twice_float_16k_to_8k.bin"),
    ),
    (
        "multistream_request_limited_to_120ms_5_1_24k_to_12k",
        include_bytes!(
            "fixtures/decoder_sweep/multistream_request_limited_to_120ms_5_1_24k_to_12k.bin"
        ),
    ),
    (
        "gain_celt_to_silk_transition_applied_twice_48k_to_12k",
        include_bytes!(
            "fixtures/decoder_sweep/gain_celt_to_silk_transition_applied_twice_48k_to_12k.bin"
        ),
    ),
];

#[test]
fn recorded_sweep_divergences_decode_like_pinned_c() {
    let mut failures = Vec::new();
    for (name, bytes) in FIXTURES {
        let (stream_failures, streams) = replay(bytes);
        assert_eq!(streams, 1, "{name}");
        failures.extend(stream_failures.into_iter().map(|f| format!("{name}: {f}")));
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
#[ignore = "requires MOOSICBOX_OPUS_REFERENCE_ORACLE qualified Cargo runner"]
fn pinned_c_streams_decode_identically_across_modes_rates_and_loss() {
    let executable = std::env::var_os("MOOSICBOX_OPUS_REFERENCE_ORACLE").expect(
        "set MOOSICBOX_OPUS_REFERENCE_ORACLE to the qualified reference_oracle; see libopus/README.md",
    );
    let shards = std::env::var("MOOSICBOX_OPUS_SWEEP_SHARDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4_usize);
    let results: Vec<_> = std::thread::scope(|scope| {
        // Spawn every shard before joining any: the collect runs them in parallel.
        #[allow(clippy::needless_collect)]
        let handles: Vec<_> = (0..shards)
            .map(|index| {
                let executable = executable.clone();
                scope.spawn(move || shard(&executable, index, shards))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let streams: usize = results.iter().map(|(_, count)| count).sum();
    let failures: Vec<_> = results.into_iter().flat_map(|(f, _)| f).collect();
    println!(
        "DECODER SWEEP streams={streams} failures={}",
        failures.len()
    );
    for failure in &failures {
        println!("SWEEP FAIL {failure}");
    }
    assert!(streams > 0, "the sweep selected no streams");
    assert!(failures.is_empty(), "{failures:#?}");
}
