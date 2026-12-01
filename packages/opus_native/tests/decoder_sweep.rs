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
//! multistream streams with remapped decoder layouts.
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
