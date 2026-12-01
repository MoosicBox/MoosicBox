//! Exact captured cold-entry prefix qualification (test-only).
use super::*;

pub(super) fn trace_trial(
    (trial, pressure, bits, budget): (i32, u32, u64, usize),
    indices: &[i32],
    inputs: &[Vec<i32>],
    quantized: &[SharedQuantizedFrame],
) {
    let error: i128 = inputs
        .iter()
        .zip(quantized)
        .map(|(input, frame)| {
            let pcm = &frame.2;
            input
                .iter()
                .zip(pcm)
                .map(|(&target, &sample)| (i128::from(target) - i128::from(sample)).pow(2))
                .sum::<i128>()
        })
        .sum();
    eprintln!(
        "SILK_TRIAL trial={trial} pressure={pressure} bits={bits} budget={budget} fit={} error={error} indices={indices:?}",
        bits as usize <= budget
    );
}

#[test]
fn quantizer_cache_uses_exact_channel_and_spectral_identity() {
    let mut cache = QuantizerCache::default();
    let first = cache.model_id(0, &[17, -29], None);
    assert_eq!(first, cache.model_id(0, &[17, -29], None));
    assert_ne!(first, cache.model_id(1, &[17, -29], None));
    assert_ne!(first, cache.model_id(0, &[17, -28], None));
    assert_ne!(first, cache.model_id(0, &[17, -29, 0], None));
    assert_eq!(cache.models.len(), 4);
}

#[test]
fn standalone_public_silence_one_lsb() {
    for rate in [SampleRate::Hz8000, SampleRate::Hz12000, SampleRate::Hz16000] {
        for channels in [crate::Channels::Mono, crate::Channels::Stereo] {
            let count = super::super::channel_count(channels);
            let config = EncoderConfig {
                sample_rate: rate,
                channels,
                frame_size: rate as usize / 50,
                bitrate: if count == 1 { 48_000 } else { 96_000 },
            };
            let mut encoder = super::super::Encoder::new_silk(config).unwrap();
            let mut decoder = crate::Decoder::new(rate, channels).unwrap();
            for frame in 0..12 {
                let packet = encoder
                    .encode(&vec![0.0; config.frame_size * count])
                    .unwrap();
                let mut output = vec![0_i16; config.frame_size * count];
                assert_eq!(
                    decoder.decode(Some(&packet), &mut output, false).unwrap(),
                    config.frame_size
                );
                let maximum = output.iter().map(|x| x.unsigned_abs()).max().unwrap();
                assert!(
                    maximum <= 1,
                    "silence {config:?} frame={frame} maximum={maximum}"
                );
            }
        }
    }
}

#[test]
fn pair_row_heap_matches_reference_order() {
    let frame = Rc::new((vec![0_i16; 16], [0_i32; 16], vec![0_i16; 16]));
    for left_len in 1..=9 {
        for right_len in 1..=9 {
            for step in 0..=3 {
                let candidates: Vec<Vec<_>> = [left_len, right_len]
                    .into_iter()
                    .enumerate()
                    .map(|(channel, len)| {
                        (0..len)
                            .map(|i| (i128::from(i / 2 * step), (channel, i, 0, false), &frame))
                            .collect()
                    })
                    .collect();
                REFERENCE_PAIRS.set(true);
                let mut old = PairQueue::new(&candidates);
                REFERENCE_PAIRS.set(false);
                let mut new = PairQueue::new(&candidates);
                while let Some(expected) = old.pop(&candidates) {
                    assert_eq!(new.pop(&candidates), Some(expected));
                }
                assert_eq!(new.pop(&candidates), None);
            }
        }
    }
}

#[test]
fn pulse_program_matches_direct_range_states() {
    for size in [80, 120, 160, 240, 320] {
        for voiced in [false, true] {
            for magnitude in [0_i16, 1, 8, 127] {
                let pulses: Vec<_> = (0..size)
                    .map(|i| if i % 3 == 0 { magnitude } else { -magnitude })
                    .collect();
                let mut program = SilkProgram::default();
                encode_pulses(&mut program, &pulses, voiced).unwrap();
                for capacity in [0, 1, 8, 128, 1275] {
                    let mut direct = RangeEncoder::new(capacity).unwrap();
                    let _ = direct.ec_enc_bit_logp(true, 3);
                    let mut replay = direct.clone();
                    assert_eq!(
                        encode_pulses(&mut direct, &pulses, voiced).is_ok(),
                        program.replay(&mut replay).is_ok()
                    );
                    assert_eq!(direct.tell(), replay.tell());
                    assert_eq!(direct.range(), replay.range());
                    assert_eq!(direct.finish(), replay.finish());
                }
            }
        }
    }
}
