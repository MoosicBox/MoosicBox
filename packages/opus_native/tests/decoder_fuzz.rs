//! Property-based fuzzing of the public decoders.
//!
//! Every sequence of packets, losses, FEC requests, gain changes and resets
//! must decode or fail cleanly: no panic, no write past the reported sample
//! count, and no partial output on error. Packets are either arbitrary bytes or
//! mutations of real native encoder output (CELT, SILK, hybrid and mode
//! transitions with redundancy), which reach deep into the codec paths that
//! random bytes rarely get past.
//!
//! The default case count keeps `cargo test` fast. Set `PROPTEST_CASES` for a
//! longer run, e.g. `PROPTEST_CASES=20000 cargo test --release -p
//! moosicbox_opus_native --test decoder_fuzz`.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use moosicbox_opus_native::multistream::{self, MultistreamDecoder, MultistreamLayout};
use moosicbox_opus_native::{Channels, Decoder, SampleRate, framing};
use proptest::prelude::*;

/// 120 ms at 48 kHz, the longest duration a single packet can carry.
const MAX_SAMPLES: usize = 5760;
const CANARY: i16 = 0x1234;
const GUARD: usize = 16;

#[derive(Debug, Clone)]
enum Op {
    Packet(Vec<u8>),
    Fec(Vec<u8>),
    Float(Vec<u8>),
    /// Loss using the previous packet's duration.
    Lost,
    /// Loss of an explicit (possibly invalid) duration in 2.5 ms quanta.
    LossQuanta(usize),
    Gain(i16),
    Reset,
}

const RATES: [SampleRate; 5] = [
    SampleRate::Hz8000,
    SampleRate::Hz12000,
    SampleRate::Hz16000,
    SampleRate::Hz24000,
    SampleRate::Hz48000,
];

fn rate() -> impl Strategy<Value = SampleRate> {
    prop::sample::select(RATES.to_vec())
}

fn channels() -> impl Strategy<Value = Channels> {
    prop_oneof![Just(Channels::Mono), Just(Channels::Stereo)]
}

/// Arbitrary bytes with an arbitrary TOC, weighted toward short payloads and
/// toward each framing code so code 1/2/3 headers are exercised.
fn raw_packet() -> impl Strategy<Value = Vec<u8>> {
    (
        any::<u8>(),
        prop_oneof![
            4 => prop::collection::vec(any::<u8>(), 0..48),
            2 => prop::collection::vec(any::<u8>(), 48..400),
            1 => prop::collection::vec(any::<u8>(), 400..1600),
        ],
    )
        .prop_map(|(toc, mut body)| {
            body.insert(0, toc);
            body
        })
}

#[derive(Debug, Clone)]
enum Mutation {
    FlipBit(usize),
    SetByte(usize, u8),
    Truncate(usize),
    Toc(u8),
    /// Keep the TOC's mode/bandwidth/size but change the framing code.
    Code(u8),
    Splice(usize, usize),
    Append(Vec<u8>),
}

fn mutation() -> impl Strategy<Value = Mutation> {
    prop_oneof![
        4 => any::<usize>().prop_map(Mutation::FlipBit),
        2 => (any::<usize>(), any::<u8>()).prop_map(|(at, byte)| Mutation::SetByte(at, byte)),
        2 => any::<usize>().prop_map(Mutation::Truncate),
        1 => any::<u8>().prop_map(Mutation::Toc),
        1 => (0..4_u8).prop_map(Mutation::Code),
        1 => (any::<usize>(), any::<usize>()).prop_map(|(a, b)| Mutation::Splice(a, b)),
        1 => prop::collection::vec(any::<u8>(), 1..16).prop_map(Mutation::Append),
    ]
}

fn mutate(packet: &mut Vec<u8>, mutation: &Mutation, other: &[u8]) {
    if packet.is_empty() {
        packet.push(0);
    }
    let len = packet.len();
    match mutation {
        Mutation::FlipBit(bit) => packet[(bit / 8) % len] ^= 1 << (bit % 8),
        Mutation::SetByte(at, byte) => packet[at % len] = *byte,
        Mutation::Truncate(at) => packet.truncate(1 + at % len),
        Mutation::Toc(toc) => packet[0] = *toc,
        Mutation::Code(code) => packet[0] = (packet[0] & !3) | code,
        Mutation::Splice(at, from) => {
            if !other.is_empty() {
                packet.truncate(1 + at % len);
                packet.extend_from_slice(&other[from % other.len()..]);
            }
        }
        Mutation::Append(bytes) => packet.extend_from_slice(bytes),
    }
}

/// Real encoder output for every mode the enabled features can encode,
/// including auto-mode transitions that carry CELT redundancy.
#[cfg(feature = "celt")]
mod corpus {
    use moosicbox_opus_native::{Channels, Encoder, EncoderConfig, SampleRate};
    use std::sync::LazyLock;

    #[allow(clippy::cast_precision_loss)]
    fn input(frame: usize, size: usize, channels: Channels, rate: SampleRate) -> Vec<f32> {
        let channels = channels as usize;
        let rate = rate as usize as f32;
        (0..size)
            .flat_map(|i| {
                let t = (frame * size + i) as f32 / rate;
                let low = (std::f32::consts::TAU * 330.0 * t).sin();
                let high = (std::f32::consts::TAU * 2_750.0 * t).sin();
                let tone = 0.1_f32.mul_add(high, 0.25 * low);
                (0..channels).map(move |c| if c == 0 { tone } else { -0.5 * tone })
            })
            .collect()
    }

    fn encode(mut encoder: Encoder, config: EncoderConfig, frames: usize, out: &mut Vec<Vec<u8>>) {
        for frame in 0..frames {
            let pcm = input(
                frame,
                config.frame_size,
                config.channels,
                config.sample_rate,
            );
            out.push(encoder.encode(&pcm).unwrap());
        }
    }

    const fn config(
        sample_rate: SampleRate,
        channels: Channels,
        bitrate: u32,
        frame_size: usize,
    ) -> EncoderConfig {
        EncoderConfig {
            sample_rate,
            channels,
            bitrate,
            frame_size,
        }
    }

    pub static PACKETS: LazyLock<Vec<Vec<u8>>> = LazyLock::new(|| {
        let mut packets = Vec::new();
        for config in [
            config(SampleRate::Hz48000, Channels::Stereo, 96_000, 960),
            config(SampleRate::Hz48000, Channels::Mono, 24_000, 480),
            config(SampleRate::Hz48000, Channels::Stereo, 64_000, 120),
            config(SampleRate::Hz16000, Channels::Mono, 32_000, 1_920),
        ] {
            encode(Encoder::new(config).unwrap(), config, 4, &mut packets);
        }
        #[cfg(feature = "silk")]
        for config in [
            config(SampleRate::Hz16000, Channels::Mono, 20_000, 320),
            config(SampleRate::Hz8000, Channels::Stereo, 16_000, 320),
            config(SampleRate::Hz48000, Channels::Mono, 24_000, 480),
        ] {
            encode(Encoder::new_silk(config).unwrap(), config, 4, &mut packets);
        }
        #[cfg(feature = "hybrid")]
        {
            use moosicbox_opus_native::Bandwidth;
            use moosicbox_opus_native::encoder::{EncoderControl, EncoderMode};

            for config in [
                config(SampleRate::Hz48000, Channels::Stereo, 64_000, 960),
                config(SampleRate::Hz48000, Channels::Mono, 32_000, 480),
            ] {
                encode(
                    Encoder::new_hybrid(config).unwrap(),
                    config,
                    4,
                    &mut packets,
                );
            }
            // Mode switches make the encoder emit redundant CELT frames.
            let config = config(SampleRate::Hz48000, Channels::Stereo, 64_000, 960);
            let mut encoder = Encoder::new_auto(config).unwrap();
            let mut frame = 0;
            for mode in [
                EncoderMode::Hybrid,
                EncoderMode::Celt,
                EncoderMode::Hybrid,
                EncoderMode::Silk,
                EncoderMode::Celt,
                EncoderMode::Silk,
            ] {
                let bandwidth = if mode == EncoderMode::Silk {
                    Bandwidth::Wideband
                } else {
                    Bandwidth::Fullband
                };
                if encoder
                    .set_control(EncoderControl {
                        bitrate: config.bitrate,
                        bandwidth,
                        mode,
                    })
                    .is_err()
                {
                    continue;
                }
                for _ in 0..3 {
                    let pcm = input(frame, 960, Channels::Stereo, SampleRate::Hz48000);
                    packets.push(encoder.encode(&pcm).unwrap());
                    frame += 1;
                }
            }
        }
        packets.retain(|packet| !packet.is_empty());
        packets
    });
}

#[cfg(feature = "celt")]
fn corpus_packet() -> impl Strategy<Value = Vec<u8>> {
    let count = corpus::PACKETS.len();
    (0..count, 0..count, prop::collection::vec(mutation(), 0..4)).prop_map(
        |(index, other, mutations)| {
            let mut packet = corpus::PACKETS[index].clone();
            for mutation in &mutations {
                mutate(&mut packet, mutation, &corpus::PACKETS[other]);
            }
            packet
        },
    )
}

#[cfg(not(feature = "celt"))]
fn corpus_packet() -> impl Strategy<Value = Vec<u8>> {
    (
        raw_packet(),
        prop::collection::vec(mutation(), 0..4),
        raw_packet(),
    )
        .prop_map(|(mut packet, mutations, other)| {
            for mutation in &mutations {
                mutate(&mut packet, mutation, &other);
            }
            packet
        })
}

fn packet() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![2 => raw_packet(), 3 => corpus_packet()]
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        12 => packet().prop_map(Op::Packet),
        2 => packet().prop_map(Op::Fec),
        1 => packet().prop_map(Op::Float),
        2 => Just(Op::Lost),
        2 => (0..50_usize).prop_map(Op::LossQuanta),
        1 => any::<i16>().prop_map(Op::Gain),
        1 => Just(Op::Reset),
    ]
}

/// Checks the output contract of one decode call into a canary-filled buffer.
fn check(result: &moosicbox_opus_native::Result<usize>, audio: &[i16], channels: usize) {
    match result {
        Ok(samples) => {
            assert!(*samples <= MAX_SAMPLES, "{samples} samples exceed 120 ms");
            assert!(
                audio[samples * channels..].iter().all(|&x| x == CANARY),
                "decode wrote past its reported {samples} samples"
            );
        }
        Err(_) => assert!(
            audio.iter().all(|&x| x == CANARY),
            "failed decode published partial PCM"
        ),
    }
}

fn run(decoder: &mut Decoder, op: &Op, rate: SampleRate, channels: usize, capacity: usize) {
    let mut buffer = vec![CANARY; capacity * channels + GUARD];
    let (audio, guard) = buffer.split_at_mut(capacity * channels);
    match op {
        Op::Packet(packet) => {
            let result = decoder.decode(Some(packet), audio, false);
            check(&result, audio, channels);
        }
        Op::Fec(packet) => {
            let result = decoder.decode(Some(packet), audio, true);
            check(&result, audio, channels);
        }
        Op::Float(packet) => {
            let mut pcm = vec![f32::NAN; capacity * channels];
            match decoder.decode_float(Some(packet), &mut pcm, false) {
                Ok(samples) => {
                    assert!(
                        pcm[..samples * channels]
                            .iter()
                            .all(|x| (-1.0..1.0).contains(x))
                    );
                    assert!(pcm[samples * channels..].iter().all(|x| x.is_nan()));
                }
                Err(_) => assert!(
                    pcm.iter().all(|x| x.is_nan()),
                    "failed float decode published partial PCM"
                ),
            }
        }
        Op::Lost => {
            let result = decoder.decode(None, audio, false);
            check(&result, audio, channels);
        }
        Op::LossQuanta(quanta) => {
            let samples = quanta * rate as usize / 400;
            let result = decoder.decode_loss(audio, samples);
            if let Ok(decoded) = result {
                assert_eq!(decoded, samples);
            }
            check(&result, audio, channels);
        }
        Op::Gain(gain) => decoder.set_gain(*gain),
        Op::Reset => decoder.reset_state().unwrap(),
    }
    assert_eq!(guard, &[CANARY; GUARD], "decode overran its output buffer");
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|cases| cases.parse().ok())
            .unwrap_or(96),
        ..ProptestConfig::default()
    })]

    #[test]
    fn decoder_never_panics(
        rate in rate(),
        channels in channels(),
        small_buffer in prop::bool::weighted(0.1),
        ops in prop::collection::vec(op(), 1..24),
    ) {
        let mut decoder = Decoder::new(rate, channels).unwrap();
        // 120 ms at the output rate, or occasionally a buffer too small for
        // most packets, which must be rejected before any synthesis.
        let full = MAX_SAMPLES * rate as usize / 48_000;
        let capacity = if small_buffer { full / 7 } else { full };
        for op in &ops {
            run(&mut decoder, op, rate, channels as usize, capacity);
        }
        // Clones and resets must stay usable after any history.
        let mut clone = decoder.clone();
        clone.reset_state().unwrap();
        decoder.reset_state().unwrap();
    }

    #[test]
    fn framing_never_panics(packet in packet()) {
        if let Ok(frames) = framing::parse_frames(&packet) {
            prop_assert!(frames.len() <= 48);
            prop_assert!(frames.iter().all(|frame| frame.len() <= 1275));
        }
    }

    #[test]
    fn multistream_never_panics(
        rate in rate(),
        streams in 1..4_u8,
        coupled_seed in any::<u8>(),
        parts in prop::collection::vec(packet(), 1..4),
        fec in any::<bool>(),
        loss_first in any::<bool>(),
    ) {
        let coupled = coupled_seed % (streams + 1);
        let coded = streams + coupled;
        let mapping = (0..coded).collect::<Vec<_>>();
        let layout = MultistreamLayout::new(streams, coupled, mapping).unwrap();
        let channels = layout.channels();
        let mut decoder = MultistreamDecoder::new(rate, layout).unwrap();
        // Join arbitrary elementary packets, then mutate the joined stream's
        // self-delimited framing by dropping or truncating its tail.
        let joined = multistream::join_packets(&parts).unwrap_or_else(|_| parts.concat());
        let _ = multistream::split_packet(&joined, streams);
        let capacity = MAX_SAMPLES * rate as usize / 48_000;
        let mut output = vec![CANARY; capacity * channels + GUARD];
        if loss_first {
            let _ = decoder.decode(None, &mut output[..capacity * channels], capacity / 3, false);
            prop_assert_eq!(&output[capacity * channels..], &[CANARY; GUARD]);
        }
        for packet in [&joined[..], &joined[..joined.len() / 2]] {
            if packet.is_empty() {
                continue;
            }
            output.fill(CANARY);
            let (audio, guard) = output.split_at_mut(capacity * channels);
            match decoder.decode(Some(packet), audio, capacity, fec) {
                Ok(samples) => {
                    prop_assert!(samples <= capacity);
                    prop_assert!(
                        audio[samples * channels..].iter().all(|&x| x == CANARY),
                        "multistream decode wrote past its reported samples"
                    );
                }
                Err(_) => prop_assert!(
                    audio.iter().all(|&x| x == CANARY),
                    "failed multistream decode published partial PCM"
                ),
            }
            prop_assert_eq!(&*guard, &[CANARY; GUARD]);
        }
        decoder.reset_state().unwrap();
    }
}
