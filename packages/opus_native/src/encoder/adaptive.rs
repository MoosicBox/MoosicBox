//! Runtime controls of the native encoder. Control validation never
//! consumes PCM.
use crate::{Bandwidth, Error};

/// Requested native coding mode. `Auto` is a policy, never a packet TOC mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderMode {
    /// Select a supported mode using bitrate and bandwidth with hysteresis.
    Auto,
    /// Transform coding.
    Celt,
    /// Linear-prediction coding.
    Silk,
    /// Shared-stream SILK low band and CELT high band.
    Hybrid,
}

/// Frame-boundary runtime controls, independent of input framing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderControl {
    /// Maximum packet bitrate, including framing, in bits per second.
    pub bitrate: u32,
    /// Requested encoded bandwidth (not the input sample rate).
    pub bandwidth: Bandwidth,
    /// Requested coding mode or adaptive policy.
    pub mode: EncoderMode,
}

pub(super) fn unavailable(message: &str) -> Error {
    Error::Unsupported(message.into())
}

#[cfg(all(test, feature = "hybrid"))]
// Preserve the qualification signals' separate multiply/add rounding: fused
// arithmetic would change the PCM fixtures being compared against the oracle.
#[allow(clippy::suboptimal_flops)]
mod tests {
    use super::super::{Encoder, EncoderConfig};
    use super::{Bandwidth, EncoderControl, EncoderMode};
    use crate::Channels;

    fn packet_wire(packets: &[Vec<u8>]) -> Vec<u8> {
        let mut wire = Vec::new();
        for packet in packets {
            wire.extend_from_slice(&u32::try_from(packet.len()).unwrap().to_le_bytes());
            wire.extend_from_slice(packet);
        }
        wire
    }

    // Parse the actual cold packets, retaining prefix/resampler history. The
    // difference full-minus-prefix includes CELT and its normative entry fade.
    fn trace_public_entry(
        packets: &[Vec<u8>],
        decoded: &[f32],
        source: &[f32],
        config: EncoderConfig,
        lookahead: usize,
    ) {
        if std::env::var_os("MOOSICBOX_OPUS_PUBLIC_ENTRY_TRACE").is_none() {
            return;
        }
        let count = super::super::channel_count(config.channels);
        let size = config.frame_size;
        let internal = size * super::super::rate_factor(config.sample_rate) / 3;
        let mut silk = crate::silk::SilkDecoder::new(
            crate::SampleRate::Hz16000,
            config.channels,
            (internal / 16) as u8,
        )
        .unwrap();
        let mut converters: Vec<_> = (0..count)
            .map(|_| {
                crate::silk::resampler::SilkResampler::new(16000, config.sample_rate as u32)
                    .unwrap()
            })
            .collect();
        for (frame, packet) in packets.iter().take(3).enumerate() {
            eprintln!("public entry packet={frame} lookahead={lookahead} bytes={packet:02x?}");
            if !(12..16).contains(&(packet[0] >> 3)) {
                return;
            }
            let mut range = crate::range::RangeDecoder::new(&packet[1..]).unwrap();
            silk.begin_packet();
            silk.decode_header_bits(&mut range, count == 2).unwrap();
            let mut low = vec![0_i16; internal * count];
            silk.decode_silk_frame(&mut range, true, &mut low).unwrap();
            let planar: Vec<_> = converters
                .iter_mut()
                .enumerate()
                .map(|(c, converter)| {
                    converter
                        .process(
                            &low.iter()
                                .skip(c)
                                .step_by(count)
                                .copied()
                                .collect::<Vec<_>>(),
                        )
                        .unwrap()
                })
                .collect();
            assert!(planar.iter().all(|p| p.len() == size));
            let mut cuts = vec![
                0,
                config.sample_rate as usize / 400,
                lookahead.min(size),
                size,
            ];
            cuts.sort_unstable();
            cuts.dedup();
            for cut in cuts.windows(2) {
                let mut low_error = 0.0_f64;
                let mut full_error = 0.0_f64;
                let mut added_energy = 0.0_f64;
                let mut cross = 0.0_f64;
                let mut peaks = [0.0_f64; 3];
                for (c, channel) in planar.iter().enumerate() {
                    for (i, &sample) in channel.iter().enumerate().take(cut[1]).skip(cut[0]) {
                        let position = frame * size + i;
                        let target = position
                            .checked_sub(lookahead)
                            .map_or(0.0, |p| f64::from(source[p * count + c]));
                        let prefix = f64::from(sample) / 32768.0;
                        let full = f64::from(decoded[position * count + c]);
                        let added = full - prefix;
                        low_error += (target - prefix).powi(2);
                        full_error += (target - full).powi(2);
                        added_energy += added.powi(2);
                        cross += 2.0 * (target - prefix) * added;
                        for (peak, value) in peaks.iter_mut().zip([prefix, added, full]) {
                            *peak = peak.max(value.abs());
                        }
                    }
                }
                eprintln!(
                    "public entry frame={frame} cut={cut:?} prefix_bits={} low_error={low_error} full_error={full_error} added_energy={added_energy} cross={cross} peaks={peaks:?}",
                    range.ec_tell()
                );
            }
        }
    }

    fn public_pcm_reference(sample: f32) -> f32 {
        (sample * 32768.0).round().clamp(-32768.0, 32767.0) / 32768.0
    }

    /// Per-region verdict of the public hybrid matrix. Silent regions compare
    /// RMS error in LSB against 1 LSB; other regions compare SNR in dB against
    /// 3 dB. Where pinned C meets that absolute bar it applies unchanged; only
    /// where C also misses it does native pass by being not worse than C.
    #[derive(Debug, PartialEq, Eq)]
    struct RegionVerdict {
        reference_absolute: bool,
        basis: &'static str,
        pass: bool,
    }

    fn public_region_verdict(silent: bool, native: f64, reference: f64) -> RegionVerdict {
        let absolute = |value: f64| {
            if silent {
                value <= 1.0
            } else {
                // Approved: zero error (an exact region, SNR = +inf) passes.
                value == f64::INFINITY || (value.is_finite() && value > 3.0)
            }
        };
        let reference_absolute = absolute(reference);
        let (basis, pass) = if absolute(native) {
            ("absolute", true)
        } else if reference_absolute || reference.is_nan() || native.is_nan() {
            ("below_absolute", false)
        } else if (silent && native <= reference) || (!silent && native >= reference) {
            ("not_worse_than_pinned_c", true)
        } else {
            ("below_absolute_and_pinned_c", false)
        };
        RegionVerdict {
            reference_absolute,
            basis,
            pass,
        }
    }

    #[test]
    fn public_region_verdict_keeps_absolute_bar_where_c_meets_it() {
        let v = public_region_verdict;
        assert_eq!(v(false, 3.5, -1.0).basis, "absolute");
        assert_eq!(v(true, 1.0, 9.0).basis, "absolute");
        // C meets the bar: native must too, however it compares with C.
        assert!(!v(false, 2.9, 3.1).pass);
        assert!(!v(true, 1.5, 0.5).pass);
        // C misses the bar: native passes when it is not worse than C.
        assert_eq!(v(false, 1.0, 1.0).basis, "not_worse_than_pinned_c");
        assert_eq!(v(true, 2.0, 13.9).basis, "not_worse_than_pinned_c");
        assert!(!v(false, -3.6, -3.3).pass);
        assert!(!v(true, 3.0, 2.5).pass);
        // Zero error on a region with signal (SNR = +inf) passes the bar,
        // for native and for pinned C alike.
        assert_eq!(v(false, f64::INFINITY, 3.01).basis, "absolute");
        assert_eq!(v(false, f64::INFINITY, f64::INFINITY).basis, "absolute");
        assert!(v(false, f64::INFINITY, f64::INFINITY).reference_absolute);
        assert!(!v(false, -12.0, f64::INFINITY).pass);
        assert!(!v(false, f64::NEG_INFINITY, -1.0).pass);
        assert!(!v(false, f64::NAN, -1.0).pass);
        assert!(!v(false, 1.0, f64::NAN).pass);
    }

    /// Replay one public hybrid cell's per-frame requests through the pinned C
    /// encoder: application audio, CBR, then per frame `FORCE_MODE` (1001 Hybrid,
    /// 1002 CELT, -1000 Auto), `BITRATE` and `BANDWIDTH`, on the same int16 input.
    /// Trailing silence covers libopus's lookahead (Fs/400 + Fs/250). Returns
    /// the pinned C decoder's output aligned by that delay, as normalized PCM.
    fn reference_public_hybrid(
        oracle: &std::ffi::OsStr,
        [rate, count, frame_size]: [usize; 3],
        bandwidth: Bandwidth,
        schedule: &[(EncoderMode, u32)],
        source: &[f32],
    ) -> Vec<f32> {
        use std::fmt::Write as _;
        let delay = rate / 400 + rate / 250;
        let band = if bandwidth == Bandwidth::SuperWideband {
            1104
        } else {
            1105
        };
        let mut request = format!(
            "{{\"op\":\"encoder\",\"rate\":{rate},\"channels\":{count},\"application\":2049}}\n\
             {{\"op\":\"configure\",\"controls\":[[4006,0]]}}\n"
        );
        let frames = schedule.len() + delay.div_ceil(frame_size);
        for frame in 0..frames {
            if let Some(&(mode, bitrate)) = schedule.get(frame) {
                let force = match mode {
                    EncoderMode::Hybrid => 1001,
                    EncoderMode::Celt => 1002,
                    _ => -1000,
                };
                writeln!(
                    request,
                    "{{\"op\":\"configure\",\"controls\":[[11002,{force}],[4002,{bitrate}],[4008,{band}]]}}"
                )
                .unwrap();
            }
            let pcm: Vec<i16> = (0..frame_size * count)
                .map(|i| {
                    source.get(frame * frame_size * count + i).map_or(0, |&x| {
                        (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16
                    })
                })
                .collect();
            writeln!(
                request,
                "{{\"op\":\"encode\",\"frame_size\":{frame_size},\"pcm\":{pcm:?}}}"
            )
            .unwrap();
        }
        let encoded = run_reference_oracle(oracle, request);
        let packets: Vec<Vec<u8>> = encoded
            .lines()
            .filter_map(|line| {
                let begin = line.find("\"packet\":[")? + 10;
                let end = line[begin..].find(']')? + begin;
                Some(
                    line[begin..end]
                        .split(',')
                        .filter(|v| !v.trim().is_empty())
                        .map(|v| v.trim().parse().unwrap())
                        .collect(),
                )
            })
            .collect();
        assert_eq!(packets.len(), frames, "pinned C encoder packet count");
        let decoded = decode_candidate_rate(&packets, oracle, count, rate as u32);
        assert_eq!(
            decoded.len(),
            frames * frame_size * count,
            "pinned C duration"
        );
        decoded[delay * count..delay * count + source.len()].to_vec()
    }

    fn run_reference_oracle(oracle: &std::ffi::OsStr, request: String) -> String {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new(oracle)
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

    #[test]
    fn public_sub_lsb_reference_has_zero_optimum() {
        for input in [-0.495_f32 / 32768.0, 0.36 / 32768.0, 0.495 / 32768.0] {
            assert_ne!(input, 0.0);
            assert_eq!(public_pcm_reference(input), 0.0);
            let optimum = f64::from(input).powi(2);
            for output in [-1_i16, 0, 1] {
                let error = (f64::from(input) - f64::from(output) / 32768.0).powi(2);
                assert!(error >= optimum);
            }
        }
    }

    /// Public-only matrix: RATE:CHANNELS:MS:BITRATE:MODE:SCENARIO:BANDWIDTH:SHAPE.
    /// MODE 0/1 = Hybrid/Auto; SCENARIO 0/1/2 = cold/steady/transitions;
    /// BANDWIDTH 0/1 = SWB/FB; SHAPE 0..4 retains the layout matrix, 5 is silence.
    /// Cold explicit-Hybrid/SWB cells are negative controls: the constructor has
    /// no bandwidth argument. The other 1,584 cells require actual stream gates.
    /// This supplementary grid does not redefine the agreed acceptance scope.
    #[test]
    #[ignore = "public acceptance; explicit frozen oracle and reviewed PCM; run bounded cells"]
    fn reference_public_hybrid_auto_matrix() {
        let oracle = std::env::var_os("MOOSICBOX_OPUS_REFERENCE_ORACLE").expect("explicit oracle");
        let media: Vec<f32> = std::fs::read(
            std::env::var_os("MOOSICBOX_OPUS_HYBRID_REAL_PCM").expect("reviewed real PCM"),
        )
        .unwrap()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect();
        let cells = public_hybrid_auto_cells();
        let selected = std::env::var("MOOSICBOX_OPUS_PUBLIC_CELL")
            .ok()
            .map(|text| {
                let values: Vec<usize> = text
                    .split(':')
                    .map(|v| v.parse().expect("numeric cell"))
                    .collect();
                let cell: [usize; 8] = values.try_into().expect("eight cell fields required");
                assert!(cells.contains(&cell), "unknown public cell: {cell:?}");
                cell
            });
        // Rejected intended configurations remain failures.
        let mut executed = 0;
        let mut failures = Vec::new();
        for cell in cells {
            if selected.is_some_and(|wanted| wanted != cell) {
                continue;
            }
            executed += 1;
            let result =
                std::panic::catch_unwind(|| qualify_public_hybrid_auto(cell, &media, &oracle));
            match result {
                Ok(Ok(())) => eprintln!("public cell={cell:?} PASS"),
                Ok(Err(error)) => {
                    eprintln!("public cell={cell:?} FAIL {error}");
                    failures.push(format!("{cell:?}: {error}"));
                }
                Err(_) => {
                    eprintln!("public cell={cell:?} FAIL assertion/oracle");
                    failures.push(format!("{cell:?}: assertion/oracle"));
                }
            }
        }
        assert_eq!(executed, if selected.is_some() { 1 } else { 1728 });
        eprintln!(
            "public coverage executed={executed} failed={} filtered={}",
            failures.len(),
            selected.is_some()
        );
        assert!(
            failures.is_empty(),
            "unqualified public cells: {failures:?}"
        );
    }

    fn public_hybrid_auto_cells() -> Vec<[usize; 8]> {
        let mut cells = Vec::new();
        for rate in [24000, 48000] {
            for channels in [1, 2] {
                for ms in [10, 20] {
                    for bitrate in [32000, 64000, 128_000] {
                        for mode in 0..2 {
                            for scenario in 0..3 {
                                for bandwidth in 0..2 {
                                    for shape in 0..6 {
                                        cells.push([
                                            rate, channels, ms, bitrate, mode, scenario, bandwidth,
                                            shape,
                                        ]);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        cells
    }

    #[test]
    fn public_hybrid_auto_matrix_coverage_is_complete() {
        let cells = public_hybrid_auto_cells();
        assert_eq!(cells.len(), 1728);
        assert_eq!(
            cells
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            1728
        );
        // The old mandatory fullband five-shape layouts are a strict subset;
        // neither a filter nor new negative controls can erase them.
        for cell in cells {
            assert!(matches!(cell[0], 24000 | 48000));
            assert!(matches!(cell[3], 32000 | 64000 | 128_000));
        }
    }

    #[allow(clippy::too_many_lines)] // Public construction/control failures and every stream gate retain exact cell context.
    fn qualify_public_hybrid_auto(
        cell: [usize; 8],
        media: &[f32],
        oracle: &std::ffi::OsStr,
    ) -> std::result::Result<(), String> {
        let [rate, count, ms, bitrate, mode, scenario, bandwidth, shape] = cell;
        let sample_rate = crate::SampleRate::from_hz(rate as u32).unwrap();
        let channels = if count == 1 {
            Channels::Mono
        } else {
            Channels::Stereo
        };
        let frame_size = rate * ms / 1000;
        let bandwidth = if bandwidth == 0 {
            Bandwidth::SuperWideband
        } else {
            Bandwidth::Fullband
        };
        let mode = if mode == 0 {
            EncoderMode::Hybrid
        } else {
            EncoderMode::Auto
        };
        let initial_bitrate = if scenario == 0 {
            bitrate as u32
        } else {
            128_000
        };
        let config = EncoderConfig {
            sample_rate,
            channels,
            frame_size,
            bitrate: initial_bitrate,
        };
        let cold_explicit = scenario == 0 && mode == EncoderMode::Hybrid;
        if cold_explicit && bandwidth == Bandwidth::SuperWideband {
            // The explicit constructor has no bandwidth argument and promises
            // fullband output. Exercise rejection, not fictitious SWB support.
            // Use an established constructor rate so a bitrate guard cannot
            // accidentally stand in for the bandwidth negative control.
            let mut negative = Encoder::new_hybrid(EncoderConfig {
                bitrate: 128_000,
                ..config
            })
            .map_err(|e| format!("negative-control constructor: {e}"))?;
            let before = negative.control();
            let requested = EncoderControl {
                mode,
                bitrate: 128_000,
                bandwidth,
            };
            if negative.set_control(requested).is_ok() {
                return Err(
                    "explicit constructor unexpectedly accepted SWB runtime control".into(),
                );
            }
            if negative.control() != before {
                return Err("rejected explicit control mutated state".into());
            }
            eprintln!("public negative-control cell={cell:?} explicit-SWB rejection PASS");
            return Ok(());
        }
        let mut encoder = if cold_explicit {
            Encoder::new_hybrid(config)
        } else {
            // Steady and transition scenarios require runtime controls. Warm
            // Hybrid via the adaptive constructor, never a nonadaptive encoder.
            Encoder::new_auto(config)
        }
        .map_err(|e| format!("public constructor: {e}"))?;
        let lookahead = encoder.lookahead();
        let mut packets = Vec::new();
        let mut source = Vec::new();
        // The same per-frame requests, replayed through the pinned C encoder.
        let mut reference_schedule = Vec::new();
        for frame in 0..32 {
            let requested_mode =
                if scenario == 2 && !(4..12).contains(&frame) && !(16..24).contains(&frame) {
                    EncoderMode::Celt
                } else if scenario == 1 && frame < 4 {
                    EncoderMode::Hybrid
                } else {
                    mode
                };
            let requested_rate = if (scenario == 2 && requested_mode == EncoderMode::Celt)
                || (scenario == 1 && frame < 4)
            {
                128_000
            } else {
                bitrate as u32
            };
            let control = EncoderControl {
                mode: requested_mode,
                bitrate: requested_rate,
                bandwidth,
            };
            if !cold_explicit {
                encoder
                    .set_control(control)
                    .map_err(|e| format!("frame={frame} public set_control {control:?}: {e}"))?;
            }
            let stereo = if shape == 5 {
                vec![0.0; 48 * ms * 2]
            } else {
                candidate_hybrid_shape(if shape == 4 { 3 } else { shape }, frame, 48 * ms, media)
            };
            let factor = 48000 / rate;
            let pcm: Vec<f32> = stereo
                .as_chunks::<2>()
                .0
                .iter()
                .step_by(factor)
                .flat_map(|pair| {
                    let gain = if shape == 4 { 0.01 } else { 1.0 };
                    if count == 1 {
                        vec![gain * f32::midpoint(pair[0], pair[1])]
                    } else {
                        vec![gain * pair[0], gain * pair[1]]
                    }
                })
                .collect();
            let packet = encoder
                .encode(&pcm)
                .map_err(|e| format!("frame={frame} public encode: {e}"))?;
            if packet.len() * 8 * rate > requested_rate as usize * frame_size {
                return Err(format!("frame={frame} packet budget exceeded"));
            }
            if (packet[0] & 4 != 0) != (count == 2) {
                return Err(format!("frame={frame} TOC channels"));
            }
            if requested_mode == EncoderMode::Hybrid && encoder.active_mode() != EncoderMode::Hybrid
            {
                return Err(format!(
                    "frame={frame} explicit Hybrid silently routed elsewhere"
                ));
            }
            reference_schedule.push((requested_mode, requested_rate));
            source.extend(pcm);
            packets.push(packet);
        }
        let last_rate = if scenario == 2 {
            128_000
        } else {
            bitrate as u32
        };
        let tail = encoder
            .finish()
            .map_err(|e| format!("public finish: {e}"))?;
        if tail.len() != lookahead.div_ceil(frame_size) {
            return Err("finish tail count".into());
        }
        if tail
            .iter()
            .any(|p| p.len() * 8 * rate > last_rate as usize * frame_size)
        {
            return Err("finish packet budget".into());
        }
        packets.extend(tail);
        let decoded = decode_candidate_rate(&packets, oracle, count, rate as u32);
        if decoded.len() != packets.len() * frame_size * count {
            return Err("C duration".into());
        }
        let mut native = crate::Decoder::new(sample_rate, channels).unwrap();
        for (index, (packet, expected)) in packets
            .iter()
            .zip(decoded.chunks_exact(frame_size * count))
            .enumerate()
        {
            let mut output = vec![0_i16; frame_size * count];
            if native
                .decode(Some(packet), &mut output, false)
                .map_err(|e| format!("native packet={index}: {e}"))?
                != frame_size
            {
                return Err(format!("packet={index} native duration"));
            }
            if output
                .iter()
                .zip(expected)
                .any(|(&a, &b)| (f32::from(a) / 32768.0 - b).abs() > 1.0 / 32768.0)
            {
                return Err(format!("packet={index} native/C parity > 1 LSB"));
            }
        }
        // Supplementary public matrix compares in its decoder's int16 domain.
        // Keep the original floating PCM as encoder input; do not change any
        // established corpus/window/threshold or the original layout matrix.
        let source: Vec<f32> = source.iter().map(|&x| public_pcm_reference(x)).collect();
        trace_public_entry(&packets, &decoded, &source, config, lookahead);
        let aligned = &decoded[lookahead * count..lookahead * count + source.len()];
        // Approved C-relative region gate: a region where pinned libopus also
        // misses the absolute bar passes when native is not worse than C there.
        let reference = reference_public_hybrid(
            oracle,
            [rate, count, frame_size],
            bandwidth,
            &reference_schedule,
            &source,
        );
        let mut quality_failures: Vec<String> = Vec::new();
        for (begin, end) in [
            (0, 2),
            (2, 4),
            (4, 6),
            (6, 12),
            (12, 14),
            (16, 18),
            (18, 24),
            (24, 26),
            (26, 32),
        ] {
            let range = begin * frame_size * count..end * frame_size * count;
            let signal: f64 = source[range.clone()]
                .iter()
                .map(|&x| f64::from(x).powi(2))
                .sum();
            let error: f64 = source[range.clone()]
                .iter()
                .zip(&aligned[range.clone()])
                .map(|(&a, &b)| f64::from(a - b).powi(2))
                .sum();
            let snr = 10.0 * (signal / error).log10();
            let reference_error: f64 = source[range.clone()]
                .iter()
                .zip(&reference[range.clone()])
                .map(|(&a, &b)| f64::from(a - b).powi(2))
                .sum();
            let silent = signal <= 1e-12;
            let (metric, native_value, reference_value) = if silent {
                let rms = |e: f64| (e / range.len() as f64).sqrt() * 32768.0;
                ("rms_lsb", rms(error), rms(reference_error))
            } else {
                ("snr_db", snr, 10.0 * (signal / reference_error).log10())
            };
            let verdict = public_region_verdict(silent, native_value, reference_value);
            let pass = verdict.pass;
            eprintln!(
                "public quality cell={cell:?} region={begin}..{end} signal={signal} error={error} SNR={snr} pass={pass}"
            );
            eprintln!(
                "public hybrid C-RELATIVE cell={cell:?} region={begin}..{end} metric={metric} native={native_value:?} reference={reference_value:?} reference_absolute={} basis={} pass={pass}",
                verdict.reference_absolute, verdict.basis
            );
            if !pass {
                quality_failures.push(format!(
                    "quality region={begin}..{end} SNR={snr} signal={signal} error={error}"
                ));
            }
        }
        if quality_failures.is_empty() {
            Ok(())
        } else {
            Err(quality_failures.join("; "))
        }
    }

    fn candidate_hybrid_shape(
        shape: usize,
        frame: usize,
        frame_size: usize,
        media: &[f32],
    ) -> Vec<f32> {
        if shape == 0 {
            return candidate_hybrid_music(frame, frame_size);
        }
        let start = frame * frame_size * 2;
        if shape == 3 {
            return media[start..start + frame_size * 2].to_vec();
        }
        (0..frame_size)
            .flat_map(|i| {
                let sample = frame * frame_size + i;
                (0..2).map(move |channel| {
                    let t = sample as f32 / 48000.0;
                    let tau = std::f32::consts::TAU;
                    if shape == 1 {
                        // Voiced harmonic stack, distinct stereo fundamentals.
                        (1..=8)
                            .map(|h| {
                                0.12 / h as f32
                                    * (tau * (140.0 + channel as f32 * 37.0) * h as f32 * t).sin()
                            })
                            .sum()
                    } else {
                        // Abrupt attacks with substantial hybrid high-band energy.
                        let envelope = (1.0 - (sample % 2400) as f32 / 600.0).max(0.0);
                        envelope
                            * (0.2 * (tau * 730.0 * t).sin()
                                + 0.1 * (tau * (9300.0 + channel as f32 * 1100.0) * t).sin())
                    }
                })
            })
            .collect()
    }

    fn decode_candidate_rate(
        packets: &[Vec<u8>],
        oracle: &std::ffi::OsStr,
        channels: usize,
        rate: u32,
    ) -> Vec<f32> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new("python3")
            .arg("-B")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/output_oracle.py"
            ))
            .args(["--decode", &rate.to_string(), &channels.to_string()])
            .env("MOOSICBOX_OPUS_REFERENCE_ORACLE", oracle)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&packet_wire(packets))
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        output
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
            .collect()
    }

    fn candidate_hybrid_music(frame: usize, frame_size: usize) -> Vec<f32> {
        (0..frame_size)
            .flat_map(|i| {
                let sample = frame * frame_size + i;
                let t = sample as f32 / 48000.0;
                (0..2).map(move |channel| {
                    let tau = std::f32::consts::TAU;
                    let base = 0.16 * (tau * (440.0 + channel as f32 * 220.0) * t).sin()
                        + 0.07 * (tau * 1320.0 * t).sin();
                    if (300..420).contains(&(sample % 960)) {
                        base + 0.2 * (tau * 9000.0 * t).sin()
                    } else {
                        base
                    }
                })
            })
            .collect()
    }

    /// Public layout matrix: `RATE:CHANNELS:DURATION_MS:SHAPE` at 24/48 kHz,
    /// mono/stereo, 10/20 ms and five input shapes, through Auto's runtime
    /// controls: CELT at 64 kbit/s, Hybrid at 32 kbit/s, CELT, Auto at
    /// 64 kbit/s, CELT. Every boundary region passes the absolute bar (3 dB
    /// SNR, or at most 1 LSB RMS on silence) or, where pinned C on the same
    /// schedule also misses it, is not worse than C.
    #[test]
    #[ignore = "public layout qualification; explicit oracle and PCM"]
    fn reference_practical_layout_quality() {
        let oracle = std::env::var_os("MOOSICBOX_OPUS_REFERENCE_ORACLE").expect("explicit oracle");
        let media: Vec<f32> =
            std::fs::read(std::env::var_os("MOOSICBOX_OPUS_HYBRID_REAL_PCM").expect("real PCM"))
                .unwrap()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
                .collect();
        // Optional exact cell selection: RATE:CHANNELS:DURATION_MS:SHAPE.
        // Absence always executes the complete mandatory matrix.
        let cell = std::env::var("MOOSICBOX_OPUS_LAYOUT_CELL")
            .ok()
            .map(|value| {
                let values: Vec<usize> = value
                    .split(':')
                    .map(|part| part.parse().expect("numeric layout cell"))
                    .collect();
                let cell: [usize; 4] = values
                    .try_into()
                    .expect("layout cell requires rate:channels:duration_ms:shape");
                assert!(
                    matches!(cell[0], 24000 | 48000)
                        && matches!(cell[1], 1 | 2)
                        && matches!(cell[2], 10 | 20)
                        && cell[3] < 5,
                    "unsupported layout cell"
                );
                cell
            });
        let mut executed = 0;
        let mut failures = Vec::new();
        for rate in [24000, 48000] {
            for count in [1, 2] {
                for duration in [10, 20] {
                    for shape in 0..5 {
                        let current = [rate, count, duration, shape];
                        if cell.is_some_and(|selected| selected != current) {
                            continue;
                        }
                        executed += 1;
                        failures.extend(qualify_practical_layout(current, &media, &oracle));
                    }
                }
            }
        }
        assert_eq!(executed, if cell.is_some() { 1 } else { 40 });
        eprintln!(
            "layout qualification executed={executed} filtered={}",
            cell.is_some()
        );
        assert!(failures.is_empty(), "unqualified layouts: {failures:?}");
    }

    #[allow(clippy::too_many_lines)] // One schedule, its C reference and every region gate.
    fn qualify_practical_layout(
        [rate, count, duration, shape]: [usize; 4],
        media: &[f32],
        oracle: &std::ffi::OsStr,
    ) -> Vec<String> {
        let channels = if count == 1 {
            Channels::Mono
        } else {
            Channels::Stereo
        };
        let factor = 48000 / rate;
        let size = 48 * duration / factor;
        let config = EncoderConfig {
            sample_rate: crate::SampleRate::from_hz(rate as u32).unwrap(),
            channels,
            bitrate: 64_000,
            frame_size: size,
        };
        let mut encoder = Encoder::new_auto(config).unwrap();
        // libopus's lookahead: Fs/400 + Fs/250.
        assert_eq!(encoder.lookahead(), rate / 400 + rate / 250);
        let mut packets = Vec::new();
        let mut source = Vec::new();
        let mut schedule = Vec::new();
        for frame in 0..32 {
            let control = EncoderControl {
                mode: if (4..12).contains(&frame) {
                    EncoderMode::Hybrid
                } else if (16..24).contains(&frame) {
                    EncoderMode::Auto
                } else {
                    EncoderMode::Celt
                },
                bitrate: if (4..12).contains(&frame) {
                    32_000
                } else {
                    64_000
                },
                bandwidth: Bandwidth::Fullband,
            };
            let stereo = candidate_hybrid_shape(
                if shape == 4 { 3 } else { shape },
                frame,
                size * factor,
                media,
            );
            let pcm: Vec<_> = stereo
                .as_chunks::<2>()
                .0
                .iter()
                .step_by(factor)
                .flat_map(|pair| {
                    let gain = if shape == 4 { 0.01 } else { 1.0 };
                    if count == 1 {
                        vec![gain * f32::midpoint(pair[0], pair[1])]
                    } else {
                        vec![gain * pair[0], gain * pair[1]]
                    }
                })
                .collect();
            encoder.set_control(control).unwrap();
            let packet = encoder.encode(&pcm).unwrap();
            assert_eq!(packet[0] & 4 != 0, count == 2, "actual TOC channels");
            assert!(packet.len() <= control.bitrate as usize * size * factor / 384_000);
            schedule.push((control.mode, control.bitrate));
            source.extend(pcm);
            packets.push(packet);
        }
        let tail = encoder.finish().unwrap();
        assert_eq!(tail.len(), encoder.lookahead().div_ceil(size));
        assert!(
            tail.iter()
                .all(|p| p.len() <= 64_000 * size * factor / 384_000)
        );
        packets.extend(tail);
        let decoded = decode_candidate_rate(&packets, oracle, count, rate as u32);
        let mut native = crate::Decoder::new(config.sample_rate, channels).unwrap();
        for (packet, expected) in packets.iter().zip(decoded.chunks_exact(size * count)) {
            let mut output = vec![0_i16; size * count];
            assert_eq!(
                native.decode(Some(packet), &mut output, false).unwrap(),
                size
            );
            for (&a, &b) in output.iter().zip(expected) {
                assert!((f32::from(a) / 32768.0 - b).abs() <= 1.0 / 32768.0);
            }
        }
        let source: Vec<f32> = source.iter().map(|&x| public_pcm_reference(x)).collect();
        let lookahead = encoder.lookahead();
        let aligned = &decoded[lookahead * count..lookahead * count + source.len()];
        let reference = reference_public_hybrid(
            oracle,
            [rate, count, size],
            Bandwidth::Fullband,
            &schedule,
            &source,
        );
        let mut failures = Vec::new();
        for (begin, end) in [(4, 6), (6, 12), (12, 14), (16, 18), (18, 24), (24, 26)] {
            let range = begin * size * count..end * size * count;
            let energy = |output: &[f32]| -> (f64, f64) {
                let signal: f64 = source[range.clone()]
                    .iter()
                    .map(|&x| f64::from(x).powi(2))
                    .sum();
                let error: f64 = source[range.clone()]
                    .iter()
                    .zip(&output[range.clone()])
                    .map(|(&a, &b)| f64::from(a - b).powi(2))
                    .sum();
                (signal, error)
            };
            let (signal, error) = energy(aligned);
            let (_, reference_error) = energy(&reference);
            let silent = signal <= 1e-12;
            let (native_value, reference_value) = if silent {
                let rms = |e: f64| (e / range.len() as f64).sqrt() * 32768.0;
                (rms(error), rms(reference_error))
            } else {
                (
                    10.0 * (signal / error).log10(),
                    10.0 * (signal / reference_error).log10(),
                )
            };
            let verdict = public_region_verdict(silent, native_value, reference_value);
            eprintln!(
                "layout rate={rate} channels={count} duration={duration} shape={shape} boundary={begin} native={native_value} reference={reference_value} basis={} pass={}",
                verdict.basis, verdict.pass
            );
            if !verdict.pass {
                failures.push(format!(
                    "{rate}/{count}/{duration}/shape{shape}/boundary{begin}: native {native_value} C {reference_value}"
                ));
            }
        }
        failures
    }
}
