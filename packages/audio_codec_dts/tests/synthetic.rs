#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Streams put together by the tests, which know what they must decode to.

use std::f64::consts::PI;

use moosicbox_audio_codec_dts::{Decoder, DtsDecoderFactory, DtsError, Splitter};
use moosicbox_audio_pipeline::{
    ErrorKind,
    models::{ChannelLayout, Codec, PacketFormat, SampleFormat, StreamSpec},
    nodes::{AudioDecoderFactory, DecodedAudio},
};
use pretty_assertions::assert_eq;

/// Bits, first one first.
#[derive(Debug, Clone, Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn put(&mut self, value: u32, count: u32) {
        assert!(count == 32 || value < 1 << count);
        self.0
            .extend((0..count).rev().map(|bit| value >> bit & 1 == 1));
    }

    /// Fills up with zeros to a whole number of `unit` bits.
    fn align(&mut self, unit: usize) {
        self.0.resize(self.0.len().next_multiple_of(unit), false);
    }

    fn bytes(&self) -> Vec<u8> {
        self.0
            .chunks(8)
            .map(|byte| {
                byte.iter()
                    .enumerate()
                    .fold(0, |sum, (n, &bit)| sum | u8::from(bit) << (7 - n))
            })
            .collect()
    }

    /// The bytes with a check word over those from `start` on.
    fn checked(mut self, start: usize) -> Vec<u8> {
        self.align(8);
        let mut bytes = self.bytes();
        let mut crc = 0xffff_u16;
        for &byte in &bytes[start..] {
            crc ^= u16::from(byte) << 8;
            for _ in 0..8 {
                crc = crc << 1 ^ if crc & 0x8000 == 0 { 0 } else { 0x1021 };
            }
        }
        bytes.extend(crc.to_be_bytes());
        bytes
    }
}

fn size(bytes: usize) -> u32 {
    u32::try_from(bytes).unwrap()
}

/// How [`lossless_frame`] codes.
#[derive(Debug, Clone, Copy)]
struct Coding {
    /// The residual's codes: Rice codes with this many low bits, or linear ones.
    rice: Option<u32>,
    /// Whether single large samples are kept out of the Rice codes.
    isolated: bool,
    /// Whether the channels share the parameters.
    common: bool,
    /// Order of the fixed prediction.
    fixed: u32,
    /// The first channel is subtracted from the second, times this many eighths.
    pair: i32,
    /// Bits split off into the low part.
    low: u32,
}

const PLAIN: Coding = Coding {
    rice: None,
    isolated: false,
    common: false,
    fixed: 0,
    pair: 0,
    low: 0,
};

const SEGMENTS: usize = 2;
const SEGMENT_LOG2: u32 = 8;
const LENGTH: usize = SEGMENTS << SEGMENT_LOG2;

const fn fold(value: i32) -> u32 {
    if value < 0 {
        ((-(value + 1)) as u32) << 1 | 1
    } else {
        (value as u32) << 1
    }
}

/// A lossless frame of two 24-bit channels at 48 kHz that need no core.
fn lossless_frame(channels: [&[i32]; 2], coding: Coding) -> Vec<u8> {
    const LINEAR: u32 = 26;

    let mut high = channels.map(|samples| {
        samples
            .iter()
            .map(|sample| sample >> coding.low)
            .collect::<Vec<_>>()
    });
    let [basis, target] = &mut high;
    for (target, &basis) in target.iter_mut().zip(&*basis) {
        let product = i64::from(basis) * i64::from(coding.pair);
        *target -= i32::try_from((product + 4) >> 3).unwrap();
    }
    for samples in &mut high {
        for _ in 0..coding.fixed {
            for n in (1..samples.len()).rev() {
                samples[n] -= samples[n - 1];
            }
        }
    }

    let low_size = (LENGTH / SEGMENTS * 2 * coding.low as usize).div_ceil(8);
    let mut set = Bits::default();
    set.put(1, 4); // two channels
    set.put(0b11, 2); // without core
    set.put(23, 5);
    set.put(23, 5);
    set.put(12, 4);
    set.put(0, 2 + 2);
    set.put(0b1_0_1_1, 4); // primary, no downmix, hierarchical, with a mask:
    set.put(0b000_0110, 7);
    set.put(u32::from(coding.pair != 0), 1);
    if coding.pair != 0 {
        set.put(0b01, 2); // the original order
        set.put(1, 1);
        set.put(fold(coding.pair), 7);
    }
    set.put(0, 2 * 4);
    set.put(coding.fixed << 2 | coding.fixed, 2 * 2);
    if coding.low > 0 {
        set.put(size(low_size), 16);
        set.put(coding.low << 4 | coding.low, 2 * 4);
        set.put(0, 2 * 4);
    }
    let set = {
        let length = (set.0.len() + 10).div_ceil(8) + 2;
        let mut whole = Bits::default();
        whole.put(size(length - 1), 10);
        whole.0.extend(set.0);
        whole.checked(0)
    };

    let mut data = Vec::new();
    let mut table = Bits::default();
    for segment in 0..SEGMENTS {
        let span = segment << SEGMENT_LOG2..(segment + 1) << SEGMENT_LOG2;
        let mut bits = Bits::default();
        if segment > 0 {
            bits.put(1, 1); // the same parameters
        } else {
            bits.put(u32::from(coding.common), 1);
            let count = if coding.common { 1 } else { 2 };
            for _ in 0..count {
                bits.put(u32::from(coding.rice.is_some()), 1);
                if !coding.common && coding.rice.is_some() {
                    bits.put(u32::from(coding.isolated), 1);
                    if coding.isolated {
                        bits.put(LINEAR - 1, 5);
                    }
                }
            }
            for _ in 0..count {
                bits.put(0, 5);
                bits.put(coding.rice.unwrap_or(LINEAR - 1), 5);
            }
        }
        for samples in &high {
            let codes = samples[span.clone()].iter().map(|&sample| fold(sample));
            let Some(width) = coding.rice else {
                codes.for_each(|code| bits.put(code, LINEAR));
                continue;
            };
            let large = |code: &u32| coding.isolated && code >> width > 20;
            if coding.isolated {
                let positions = codes
                    .clone()
                    .zip(0..)
                    .filter(|(code, _)| large(code))
                    .collect::<Vec<_>>();
                bits.put(size(positions.len()), SEGMENT_LOG2);
                for (_, position) in positions {
                    bits.put(position, SEGMENT_LOG2);
                }
            }
            for code in codes {
                if large(&code) {
                    bits.put(code, LINEAR);
                } else {
                    bits.0
                        .resize(bits.0.len() + (code >> width) as usize, false);
                    bits.put(1, 1);
                    bits.put(code & ((1 << width) - 1), width);
                }
            }
        }
        bits.align(8);
        if coding.low > 0 {
            for samples in channels {
                for &sample in &samples[span.clone()] {
                    bits.put(sample.cast_unsigned() & ((1 << coding.low) - 1), coding.low);
                }
            }
            bits.align(8);
        }
        let bytes = bits.bytes();
        table.put(size(bytes.len() - 1), 16);
        data.extend(bytes);
    }
    let table = table.checked(0);

    let mut header = Bits::default();
    header.put(0x41a2_9547, 32);
    header.put(0, 4);
    header.put(15, 8);
    header.put(23, 5);
    header.put(size(16 + set.len() + table.len() + data.len() - 1), 24);
    header.put(0, 4);
    header.put(1, 4);
    header.put(SEGMENT_LOG2, 4);
    header.put(15, 5);
    header.put(0, 2);
    header.put(u32::from(coding.low > 0), 1);
    header.put(6, 5);
    header.put(0, 4);
    header.0.resize(14 * 8, false);
    [header.checked(4), set, table, data].concat()
}

/// An extension substream with nothing but `data` of a lossless component, and where its first
/// sync word is and how many frames to buffer.
fn substream(data: &[u8], sync: Option<(usize, u32)>) -> Vec<u8> {
    const HEADER: usize = 28;
    let mut bits = Bits::default();
    bits.put(0x6458_2025, 32);
    bits.put(0, 8 + 2 + 1);
    bits.put(size(HEADER - 1), 8);
    let total = (HEADER + data.len()).next_multiple_of(4);
    bits.put(size(total - 1), 16);
    bits.put(0, 1);
    bits.put(size(total - HEADER - 1), 16);
    bits.put(0, 9 + 3 + 2);
    bits.put(1, 2); // only lossless
    bits.put(size(data.len() - 1), 16);
    bits.put(u32::from(sync.is_some()), 1);
    if let Some((offset, delay)) = sync {
        bits.put(0, 4);
        bits.put(4, 5);
        bits.put(delay, 5);
        bits.put(size(offset), 16);
    }
    bits.put(0, 3);
    bits.0.resize((HEADER - 2) * 8, false);
    let mut bytes = bits.checked(5);
    bytes.extend(data);
    bytes.resize(total, 0);
    bytes
}

/// Two channels with a tone, noise and a few clicks.
#[allow(clippy::cast_possible_truncation)]
fn signal(seed: u32) -> [Vec<i32>; 2] {
    let mut noise = seed;
    let left = (0..LENGTH)
        .map(|n| {
            noise = noise.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let tone = ((n as f64 * 0.05).sin() * 200_000.0) as i32;
            let click = if n % 97 == 13 { 5_000_000 } else { 0 };
            tone + click + (noise >> 20) as i32 - 2048
        })
        .collect::<Vec<_>>();
    let right = left.iter().map(|sample| -sample / 2 + 3).collect();
    [left, right]
}

fn assert_decodes_to(decoder: &mut Decoder, data: &[u8], signal: &[Vec<i32>; 2]) {
    let frame = decoder.decode(data).unwrap().expect("a frame");
    assert!(frame.lossless);
    assert_eq!((frame.sample_rate, frame.samples), (48_000, LENGTH));
    assert_eq!(frame.layout, ChannelLayout::Stereo);
    for (plane, expected) in frame.planes.iter().zip(signal) {
        assert_eq!(&plane.samples().collect::<Vec<_>>(), expected);
    }
}

#[test]
fn every_lossless_coding_round_trips() {
    for coding in [
        PLAIN,
        Coding {
            common: true,
            ..PLAIN
        },
        Coding {
            rice: Some(12),
            ..PLAIN
        },
        Coding {
            rice: Some(14),
            common: true,
            ..PLAIN
        },
        Coding {
            rice: Some(12),
            isolated: true,
            ..PLAIN
        },
        Coding { fixed: 1, ..PLAIN },
        Coding {
            rice: Some(10),
            isolated: true,
            fixed: 2,
            pair: -4,
            ..PLAIN
        },
        Coding {
            rice: Some(8),
            isolated: true,
            low: 5,
            pair: 11,
            ..PLAIN
        },
    ] {
        let signal = signal(1);
        let frame = lossless_frame([&signal[0], &signal[1]], coding);
        let data = substream(&frame, Some((0, 0)));
        assert_decodes_to(&mut Decoder::new(), &data, &signal);
    }
}

/// Large frames can start in the substream before.
#[test]
fn frames_spread_over_substreams_are_put_together() {
    let signals = [signal(1), signal(2), signal(3)];
    let frames = signals
        .each_ref()
        .map(|[left, right]| lossless_frame([left, right], PLAIN));
    let stream = frames.concat();
    let first = frames[0].len();
    let cuts = [0, first - 700, 2 * first - 700, 3 * first - 700, 3 * first];
    let packets = cuts
        .windows(2)
        .map(|cut| {
            let sync = frames[0].len() - cut[0] % frames[0].len();
            let sync = if cut[0] == 0 { (0, 1) } else { (sync, 1) };
            substream(&stream[cut[0]..cut[1]], Some(sync))
        })
        .collect::<Vec<_>>();

    let mut decoder = Decoder::new();
    assert!(decoder.decode(&packets[0]).unwrap().is_none());
    for (packet, signal) in packets[1..].iter().zip(&signals) {
        assert_decodes_to(&mut decoder, packet, signal);
    }

    // Starting later, the decoder waits for a frame it has whole.
    decoder.reset();
    assert!(decoder.decode(&packets[1]).unwrap().is_none());
    assert_decodes_to(&mut decoder, &packets[2], &signals[1]);
}

#[test]
fn a_damaged_lossless_frame_without_a_core_is_an_error() {
    let signal = signal(1);
    let frame = lossless_frame([&signal[0], &signal[1]], PLAIN);
    let mut decoder = Decoder::new();
    let mut damaged = frame.clone();
    damaged[18] ^= 0x10;
    let error = decoder
        .decode(&substream(&damaged, Some((0, 0))))
        .unwrap_err();
    assert_eq!(error, DtsError::Invalid("channel set header"));
    assert_eq!(decoder.decode(&frame[..64]).unwrap_err(), DtsError::NoSync);
    // It recovers.
    assert_decodes_to(&mut decoder, &substream(&frame, Some((0, 0))), &signal);
}

/// A mono core frame of 512 samples with `samples` in one subband, or silent.
fn core_frame(subband: usize, samples: Option<[i32; 16]>) -> Vec<u8> {
    const SIZE: usize = 512;
    let coded = |band: usize| samples.is_some() && band == subband;
    let mut bits = Bits::default();
    bits.put(0x7ffe_8001, 32);
    bits.put(0b111_1110, 7);
    bits.put(15, 7);
    bits.put(size(SIZE - 1), 14);
    bits.put(0, 6); // mono
    bits.put(13, 4); // 48 kHz
    bits.put(0x1f, 5);
    bits.put(0, 5 + 3 + 1 + 1);
    bits.put(0, 2 + 1);
    bits.put(1, 1);
    bits.put(7, 4);
    bits.put(0, 2);
    bits.put(6, 3); // 24 bits
    bits.put(0, 2 + 4);

    bits.put(0, 4 + 3); // one subframe, one channel
    bits.put(30, 5);
    bits.put(31, 5);
    bits.put(0, 3 + 2);
    bits.put(6, 3);
    bits.put(6, 3);
    bits.put(1, 1);
    bits.put(0xff, 4 * 2);
    bits.put(0x7fff, 5 * 3);
    bits.put(1, 2); // two subsubframes
    bits.put(0, 3);
    bits.put(0, 32);
    for band in 0..32 {
        bits.put(if coded(band) { 18 } else { 0 }, 5);
    }
    if let Some(samples) = samples {
        bits.put(0, 1); // no transient
        bits.put(90, 7);
        for sample in samples {
            bits.put(sample.cast_unsigned() & 0x7fff, 15);
        }
    }
    bits.put(0xffff, 16);
    let mut frame = bits.bytes();
    frame.resize(SIZE, 0);
    frame
}

#[test]
fn a_subband_of_the_core_plays_at_its_frequency() {
    const SUBBAND: usize = 5;
    let tone = |n: usize| if n % 4 < 2 { 12_000 } else { -12_000 };
    let mut decoder = Decoder::new();
    let mut output = Vec::new();
    for _ in 0..8 {
        let data = core_frame(SUBBAND, Some(std::array::from_fn(tone)));
        let frame = decoder.decode(&data).unwrap().unwrap();
        assert_eq!(frame.layout, ChannelLayout::Mono);
        assert_eq!((frame.sample_rate, frame.samples), (48_000, 512));
        assert!(!frame.lossless);
        output.extend(frame.planes[0].samples().map(f64::from));
    }
    // Energy by subbands of 750 Hz, once the filter bank is full.
    let output = &output[1024..1024 + 2048];
    let mut energy = [0.0; 32];
    for bin in 1..1024 {
        let (mut re, mut im) = (0.0, 0.0);
        for (n, sample) in output.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let (sin, cos) = (2.0 * PI * (n * bin % 2048) as f64 / 2048.0).sin_cos();
            re += sample * cos;
            im += sample * sin;
        }
        energy[bin / 32] += re.mul_add(re, im * im);
    }
    let total = energy.iter().sum::<f64>();
    assert!(total > 1e12);
    assert!(energy[SUBBAND] / total > 0.99, "{energy:?}");
}

#[test]
fn a_silent_core_is_silent_and_a_cut_one_is_an_error() {
    let mut decoder = Decoder::new();
    let frame = core_frame(0, None);
    let silence = decoder.decode(&frame).unwrap().unwrap();
    assert!(silence.planes[0].samples().all(|sample| sample == 0));
    assert_eq!(
        decoder.decode(&frame[..500]).unwrap_err(),
        DtsError::Truncated
    );
    assert_eq!(decoder.decode(&[]).unwrap_err(), DtsError::NoSync);
}

/// Damage in a lossless part leaves the core.
#[test]
fn the_core_takes_over_from_a_damaged_lossless_part() {
    let signal = signal(1);
    let mut frame = lossless_frame([&signal[0], &signal[1]], PLAIN);
    let core = core_frame(0, None);
    let intact = [core.clone(), substream(&frame, Some((0, 0)))].concat();
    frame[18] ^= 0x10;
    let damaged = [core, substream(&frame, Some((0, 0)))].concat();
    let mut decoder = Decoder::new();
    assert_decodes_to(&mut decoder, &intact, &signal);
    let frame = decoder.decode(&damaged).unwrap().unwrap();
    assert!(!frame.lossless);
    assert_eq!(frame.layout, ChannelLayout::Mono);
    assert_decodes_to(&mut decoder, &intact, &signal);
}

#[test]
fn packets_hold_any_number_of_frames() {
    let spec = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::S24);
    let format = |codec| PacketFormat {
        codec,
        spec,
        frames_per_packet: None,
    };
    let factory = DtsDecoderFactory;
    assert!(factory.supports(&format(Codec::Dts)));
    let error = factory.open(&format(Codec::Ac3), None).err().unwrap();
    assert_eq!(error.kind, ErrorKind::Unsupported);

    let signal = signal(1);
    let data = substream(
        &lossless_frame([&signal[0], &signal[1]], PLAIN),
        Some((0, 0)),
    );
    let mut decoder = factory.open(&format(Codec::Dts), None).unwrap();
    let mut output = DecodedAudio::new();
    decoder
        .decode(&[&data[..], &data, &[0; 5]].concat(), &mut output)
        .unwrap();
    assert_eq!(output.spec(), Some(spec));
    assert_eq!(output.frames(), 2 * LENGTH);
    #[allow(clippy::cast_precision_loss)] // 24 bits fit
    let expected = signal[1].iter().map(|&sample| sample as f32 / 8_388_608.0);
    assert!(
        output.planes()[1]
            .iter()
            .copied()
            .eq(expected.clone().chain(expected))
    );

    output.clear();
    let error = decoder.decode(b"no sync word", &mut output).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Decode);
    decoder.reset();
    decoder.decode(&data, &mut output).unwrap();
    assert_eq!(output.frames(), LENGTH);
}

#[test]
fn damaged_streams_never_panic() {
    let signal = signal(1);
    let coding = Coding {
        rice: Some(8),
        isolated: true,
        low: 5,
        pair: 11,
        ..PLAIN
    };
    let lossless = lossless_frame([&signal[0], &signal[1]], coding);
    let frame = [
        core_frame(3, Some([9000; 16])),
        substream(&lossless, Some((0, 0))),
    ]
    .concat();
    let mut decoder = Decoder::new();
    let mut state = 1_u32;
    for _ in 0..400 {
        let mut damaged = frame.clone();
        for _ in 0..3 {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            // Headers are more interesting than samples.
            let position = (state >> 8) as usize % 1024;
            damaged[position] ^= 1 << (state >> 28 & 7);
        }
        let _ = decoder.decode(&damaged);
        let mut splitter = Splitter::new();
        splitter.push(&damaged);
        while let Some(frame) = splitter.next_frame(true) {
            let _ = decoder.decode(frame);
        }
    }
    assert!(decoder.decode(&frame).unwrap().unwrap().lossless);
}
