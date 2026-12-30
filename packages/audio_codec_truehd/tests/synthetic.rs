#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Streams that a small encoder in here makes, with what public streams lack: noise channels,
//! checked blocks, restricted parameter changes, outputs in another order, attenuation.

use moosicbox_audio_codec_truehd::{Checks, Decoder, Splitter, TrueHdDecoderFactory, TrueHdError};
use moosicbox_audio_pipeline::{
    ErrorKind,
    models::{ChannelLayout, Codec, PacketFormat, SampleFormat, StreamSpec},
    nodes::{AudioDecoderFactory, DecodedAudio},
};
use pretty_assertions::assert_eq;

const CHANNELS: usize = 8;
const SAMPLES: usize = 40;

type Samples = [[i32; SAMPLES]; CHANNELS];

#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    bits: usize,
}

impl Writer {
    fn put(&mut self, value: u32, width: usize) {
        assert!(
            width == 32 || value >> width == 0,
            "{value} in {width} bits"
        );
        for bit in (0..width).rev() {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if value >> bit & 1 != 0 {
                *self.bytes.last_mut().unwrap() |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }
    }

    fn put_signed(&mut self, value: i32, width: usize) {
        let limit = 1 << (width - 1);
        assert!((-limit..limit).contains(&value), "{value} in {width} bits");
        self.put(value.cast_unsigned() & ((1 << width) - 1), width);
    }

    fn align(&mut self) {
        while !self.bits.is_multiple_of(16) {
            self.put(0, 1);
        }
    }

    /// The remainder of the bits from `start` on.
    fn remainder(&self, start: usize, polynomial: u32, width: usize) -> u32 {
        (start..self.bits).fold(0, |remainder, position| {
            let bit = u32::from(self.bytes[position / 8]) >> (7 - position % 8) & 1;
            let next = remainder << 1 | bit;
            if next >> width & 1 == 0 {
                next
            } else {
                next ^ (1 << width | polynomial)
            }
        })
    }
}

struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    /// A number of `width` bits.
    fn signed(&mut self, width: u32) -> i32 {
        self.next().cast_signed() >> (32 - width)
    }
}

/// The description of a 7.1 stream in three substreams, for 2, 6, and 8 channels.
fn truehd_sync() -> Vec<u8> {
    let mut sync = Writer::default();
    sync.put(0xf872_6fba, 32);
    sync.put(0, 4 + 8);
    // L R, C, LFE, Ls Rs, and for 8 channels Lb Rb.
    sync.put(0b1111, 5);
    sync.put(0, 2);
    sync.put(0b100_1111, 13);
    sync.put(0xb752, 16);
    sync.put(0, 16 + 16);
    sync.put(0, 16);
    sync.put(3, 4);
    sync.put(0, 4);
    sync.put(0b111_1100, 8);
    finish_sync(sync)
}

fn mlp_sync(rates: u32) -> Vec<u8> {
    let mut sync = Writer::default();
    sync.put(0xf872_6fbb, 32);
    sync.put(0x00, 8);
    sync.put(rates, 8);
    sync.put(0, 11);
    sync.put(1, 5);
    sync.put(0xb752, 16);
    sync.put(0, 32);
    sync.put(0, 16);
    sync.put(1, 4);
    sync.put(0, 4 + 8);
    finish_sync(sync)
}

fn finish_sync(mut sync: Writer) -> Vec<u8> {
    sync.put(0, 32);
    sync.put(0, 32);
    let check = sync.remainder(0, 0x2d, 16);
    sync.put(check, 16);
    assert_eq!(sync.bytes.len(), 28);
    sync.bytes
}

fn parity(data: &[u8]) -> u8 {
    data.iter().fold(0, |parity, byte| parity ^ byte)
}

/// Puts an access unit together.
fn unit(sync: Option<&[u8]>, substreams: &[Vec<u8>]) -> Vec<u8> {
    let mut directory = vec![];
    let mut audio = vec![];
    for substream in substreams {
        let checked = Writer {
            bits: substream.len() * 8,
            bytes: substream.clone(),
        };
        // The initial value is as good as the remainder of a byte before the data.
        let mut seeded = Writer::default();
        seeded.put(0xa2, 8);
        seeded.bytes.extend(&checked.bytes);
        seeded.bits += checked.bits;
        audio.extend(substream);
        audio.push(parity(substream) ^ 0xa9);
        audio.push(seeded.remainder(0, 0x63, 8).to_le_bytes()[0]);
        let end = u16::try_from(audio.len() / 2).unwrap();
        let restart = if sync.is_some() { 0 } else { 0x4000 };
        directory.extend((0x2000 | restart | end).to_be_bytes());
    }
    let sync = sync.unwrap_or_default();
    let size = 4 + sync.len() + directory.len() + audio.len();
    let mut unit = u16::try_from(size / 2).unwrap().to_be_bytes().to_vec();
    unit.extend([0x12, 0x34]);
    let check = parity(&unit) ^ parity(&directory);
    unit[0] |= ((check ^ check >> 4) & 0xf ^ 0xf) << 4;
    unit.extend(sync);
    unit.extend(directory);
    unit.extend(audio);
    unit
}

/// The filters of a channel, with 8 bits after the binary point.
#[derive(Clone, Copy, Default)]
struct Filters {
    prediction: &'static [i32],
    feedback: &'static [i32],
    outputs: [i64; 8],
    differences: [i64; 4],
}

impl Filters {
    fn encode(&mut self, sample: i32) -> i32 {
        let sum: i64 = (self.prediction.iter().zip(&self.outputs))
            .chain(self.feedback.iter().zip(&self.differences))
            .map(|(&coefficient, value)| i64::from(coefficient) * value)
            .sum();
        let prediction = sum >> 8;
        self.outputs.rotate_right(1);
        self.outputs[0] = sample.into();
        self.differences.rotate_right(1);
        self.differences[0] = i64::from(sample) - prediction;
        i32::try_from(i64::from(sample) - prediction).unwrap()
    }
}

const FIRST: [usize; 4] = [0, 2, 6, 8];
/// The channel of the presentation behind each coded channel.
const ORDER: [usize; CHANNELS] = [1, 0, 2, 3, 6, 7, 5, 4];
const SHIFTS: [i32; CHANNELS] = [0, 0, 3, 0, 0, -1, 0, 2];
/// What the matrix adds to coded channel 1, from all others and the noise.
const MIX: [i32; CHANNELS + 2] = [0x1000, 0, -0x0800, 0, 0, 0, 0x2000, 0, 0x4000, -0x2000];
const SEED: u32 = 0x12_3456;
const NOISE_SHIFT: u32 = 3;

struct Encoder {
    filters: [Filters; CHANNELS],
    noise: u32,
    check: u32,
    count: usize,
}

impl Encoder {
    fn new() -> Self {
        Self {
            filters: [Filters::default(); CHANNELS],
            noise: 0,
            check: 0,
            count: 0,
        }
    }

    fn noise(&mut self) -> [i32; 2] {
        let byte = |value: u32| i32::from(value.to_le_bytes()[0].cast_signed()) << NOISE_SHIFT;
        let noise = [byte(self.noise >> 15), byte(self.noise >> 7)];
        // Multiplied by x sixteen times, modulo x^23 + x^5 + 1.
        for _ in 0..16 {
            let carry = self.noise >> 22;
            self.noise = (self.noise << 1 & 0x7f_ffff) ^ (carry * 0x21);
        }
        noise
    }

    /// Encodes an access unit. Every fourth is one that decoding can start with.
    fn encode(&mut self, samples: &Samples, end: Option<u32>) -> Vec<u8> {
        let restart = self.count.is_multiple_of(4);
        self.count += 1;
        let check = self
            .check
            .to_le_bytes()
            .into_iter()
            .fold(0, |check, byte| check ^ byte);
        if restart {
            self.filters = [Filters::default(); CHANNELS];
            self.filters[3].prediction = &[300, -77, 5];
            self.filters[3].feedback = &[-40, 9];
            self.filters[4].feedback = &[100];
            self.filters[7].prediction = &[128; 8];
            self.noise = SEED;
            self.check = 0;
        }

        // Undo what the decoder does last, first.
        let mut coded = [[0; SAMPLES]; CHANNELS];
        for (channel, coded) in coded.iter_mut().enumerate() {
            let shift = SHIFTS[channel];
            for (coded, &sample) in coded.iter_mut().zip(&samples[ORDER[channel]]) {
                *coded = if shift < 0 {
                    sample << -shift
                } else {
                    assert_eq!(sample >> shift << shift, sample);
                    sample >> shift
                };
                self.check ^= (sample.cast_unsigned() & 0xff_ffff) << channel;
            }
        }
        #[allow(clippy::needless_range_loop)] // across channels
        for sample in 0..SAMPLES {
            let noise = self.noise();
            let mixed: i64 = coded
                .iter()
                .map(|channel| channel[sample])
                .chain(noise)
                .zip(MIX)
                .map(|(value, factor)| i64::from(value) * i64::from(factor))
                .sum();
            coded[1][sample] -= i32::try_from(mixed >> 14).unwrap();
        }
        for (coded, filters) in coded.iter_mut().zip(&mut self.filters) {
            for sample in coded {
                *sample = filters.encode(*sample);
            }
        }

        let substreams = [0, 1, 2].map(|index| {
            let mut out = Writer::default();
            let own = FIRST[index]..FIRST[index + 1];
            let blocks = if index == 1 {
                &[24, 8, 8][..]
            } else {
                &[16, 24]
            };
            let mut start = 0;
            for (block, &length) in blocks.iter().enumerate() {
                let is_restart = restart && block == 0;
                let changes_length = is_restart || block < 2;
                out.put(u32::from(changes_length), 1);
                if changes_length {
                    out.put(u32::from(is_restart), 1);
                    if is_restart {
                        write_restart(&mut out, index, if index == 2 { check } else { 0 });
                    }
                    self.write_parameters(&mut out, index, is_restart, length);
                }
                let length = usize::try_from(length).unwrap();
                if index == 2 {
                    // This substream checks its blocks.
                    out.put(u32::try_from(length * own.len() * 24).unwrap(), 16);
                }
                #[allow(clippy::needless_range_loop)] // across channels
                for sample in start..start + length {
                    for channel in own.clone() {
                        // The offset of a code without a book makes it two's complement.
                        out.put_signed(coded[channel][sample], 24);
                        let last = out.bits - 24;
                        out.bytes[last / 8] ^= 0x80 >> (last % 8);
                    }
                }
                if index == 2 {
                    out.put(0x5a, 8);
                }
                start += length;
                out.put(u32::from(start == SAMPLES), 1);
            }
            out.align();
            if let Some(padding) = end {
                out.put(0xd234, 16);
                out.put(0b111, 3);
                out.put(padding, 13);
            }
            out.bytes
        });
        unit(restart.then(truehd_sync).as_deref(), &substreams)
    }

    fn write_parameters(&self, out: &mut Writer, index: usize, is_restart: bool, length: u32) {
        let channels = FIRST[index + 1];
        if is_restart {
            // From here on, only the block length and the filters' shapes can change.
            out.put(1, 1);
            out.put(0b1110_1100, 8);
        }
        out.put(1, 1);
        out.put(length, 9);
        // Matrices.
        out.put(u32::from(is_restart && index == 2), 1);
        if is_restart && index == 2 {
            out.put(1, 4);
            out.put(1, 4);
            out.put(14, 4);
            out.put(0, 1);
            for (channel, &factor) in MIX.iter().enumerate() {
                let factor = if channel == 1 { 1 << 14 } else { factor };
                out.put(u32::from(factor != 0), 1);
                if factor != 0 {
                    out.put_signed(factor, 16);
                }
            }
        }
        // Output shifts.
        out.put(u32::from(is_restart), 1);
        if is_restart {
            for &shift in &SHIFTS[..channels] {
                out.put_signed(shift, 4);
            }
        }
        for filters in &self.filters[FIRST[index]..channels] {
            out.put(u32::from(is_restart), 1);
            if is_restart {
                for coefficients in [filters.prediction, filters.feedback] {
                    out.put(1, 1);
                    out.put(coefficients.len().try_into().unwrap(), 4);
                    if !coefficients.is_empty() {
                        out.put(8, 4);
                        out.put(10, 5);
                        out.put(0, 3);
                        for &coefficient in coefficients {
                            out.put_signed(coefficient, 10);
                        }
                        out.put(0, 1);
                    }
                }
                // No code book, 24 bits.
                out.put(0, 2);
                out.put(24, 5);
            }
        }
    }
}

fn write_restart(out: &mut Writer, index: usize, check: u8) {
    let start = out.bits;
    let channels = FIRST[index + 1];
    out.put(0x31ea, 14);
    out.put(0, 16);
    out.put(FIRST[index].try_into().unwrap(), 4);
    out.put((channels - 1).try_into().unwrap(), 4);
    out.put((channels - 1).try_into().unwrap(), 4);
    out.put(NOISE_SHIFT, 4);
    out.put(SEED, 23);
    out.put(7, 4);
    out.put(0, 15);
    out.put(u32::from(index == 2), 1);
    out.put(check.into(), 8);
    out.put(0, 16);
    for (channel, &output) in ORDER[..channels].iter().enumerate() {
        // Only the last substream needs the order.
        let output = if index == 2 { output } else { channel };
        out.put(output.try_into().unwrap(), 6);
    }
    out.put(out.remainder(start, 0x1d, 8), 8);
}

fn random_samples(random: &mut Random) -> Samples {
    std::array::from_fn(|output| {
        let channel = ORDER.iter().position(|&other| other == output).unwrap();
        std::array::from_fn(|_| random.signed(20) >> 3 << 3 << SHIFTS[channel].max(0))
    })
}

/// A stream with what was encoded.
fn stream(units: usize) -> (Vec<Vec<u8>>, Vec<Samples>) {
    let mut random = Random(7);
    let mut encoder = Encoder::new();
    (0..units)
        .map(|_| {
            let samples = random_samples(&mut random);
            (encoder.encode(&samples, None), samples)
        })
        .unzip()
}

/// The channels in the pipeline's order: the back pair before the side pair.
fn expected(samples: &Samples) -> [&[i32]; CHANNELS] {
    [0, 1, 2, 3, 6, 7, 4, 5].map(|channel| &samples[channel][..])
}

#[test]
fn every_coding_round_trips() {
    let (units, samples) = stream(9);
    let mut decoder = Decoder::new();
    for (unit, samples) in units.iter().zip(&samples) {
        let frame = decoder.decode(unit).unwrap().unwrap();
        assert_eq!(frame.sample_rate, 48_000);
        assert_eq!(frame.resolution, 24);
        assert_eq!(frame.samples, SAMPLES);
        assert_eq!(frame.layout, ChannelLayout::Surround7_1);
        assert_eq!(frame.planes(), expected(samples));
    }
    assert_eq!(
        decoder.checks(),
        Checks {
            passed: 2,
            failed: 0
        }
    );
}

#[test]
fn a_wrong_check_is_counted() {
    let mut encoder = Encoder::new();
    let samples = [[0; SAMPLES]; CHANNELS];
    let mut decoder = Decoder::new();
    for count in 0..5 {
        let unit = encoder.encode(&samples, None);
        encoder.check ^= u32::from(count == 2);
        assert!(decoder.decode(&unit).unwrap().is_some());
    }
    assert_eq!(
        decoder.checks(),
        Checks {
            passed: 0,
            failed: 1
        }
    );
}

#[test]
fn padding_at_the_end_is_dropped() {
    let mut random = Random(3);
    let samples = random_samples(&mut random);
    let unit = Encoder::new().encode(&samples, Some(13));
    let mut decoder = Decoder::new();
    let frame = decoder.decode(&unit).unwrap().unwrap();
    assert_eq!(frame.samples, SAMPLES - 13);
    assert_eq!(
        frame.planes(),
        expected(&samples).map(|plane| &plane[..SAMPLES - 13])
    );
}

#[test]
fn decoding_starts_where_the_stream_allows_it() {
    let (units, samples) = stream(9);
    let mut decoder = Decoder::new();
    let starts = |decoder: &mut Decoder, from: usize| {
        for unit in &units[from..4] {
            assert!(decoder.decode(unit).unwrap().is_none());
        }
        for (unit, samples) in units.iter().zip(&samples).skip(4) {
            let frame = decoder.decode(unit).unwrap().unwrap();
            assert_eq!(frame.planes(), expected(samples));
        }
    };
    starts(&mut decoder, 1);
    decoder.reset();
    starts(&mut decoder, 2);
    // The same after damage.
    decoder.reset();
    decoder.decode(&units[0]).unwrap().unwrap();
    decoder.decode(&units[1][..40]).unwrap_err();
    starts(&mut decoder, 2);
    assert_eq!(decoder.checks().failed, 0);
}

#[test]
fn every_flipped_bit_is_noticed() {
    let (units, _) = stream(2);
    let mut decoder = Decoder::new();
    for (index, unit) in units.iter().enumerate() {
        let first = index == 0;
        for bit in 0..unit.len() * 8 {
            decoder.reset();
            if !first {
                decoder.decode(&units[0]).unwrap().unwrap();
            }
            let mut damaged = unit.clone();
            damaged[bit / 8] ^= 0x80 >> (bit % 8);
            // A unit that seems to be none to start with is not played either.
            assert!(
                !matches!(decoder.decode(&damaged), Ok(Some(_))),
                "bit {bit}"
            );
        }
    }
}

/// Damage that the checksums miss must not panic either.
#[test]
fn damage_behind_valid_checksums_never_panics() {
    let (units, samples) = stream(5);
    let mut random = Random(99);
    let mut decoder = Decoder::new();
    let below = |random: &mut Random, limit: usize| random.next() as usize % limit;
    for _ in 0..3000 {
        for unit_data in &units[..3] {
            let header = if unit_data[4..].starts_with(&[0xf8, 0x72]) {
                32
            } else {
                4
            };
            let mut start = header + 6;
            let mut substreams = vec![];
            for index in 0..3 {
                let entry = &unit_data[header + index * 2..][..2];
                let size = usize::from(u16::from_be_bytes([entry[0], entry[1]]) & 0xfff) * 2;
                let end = header + 6 + size;
                substreams.push(unit_data[start..end - 2].to_vec());
                start = end;
            }
            for _ in 0..below(&mut random, 4) {
                let substream = &mut substreams[below(&mut random, 3)];
                // Mostly the parameters at the start.
                let size = if random.next() & 1 == 0 {
                    substream.len().min(64)
                } else {
                    substream.len()
                };
                substream[below(&mut random, size)] ^= 1 << below(&mut random, 8);
            }
            let sync = (header > 4).then(|| &unit_data[4..header]);
            let _ = decoder.decode(&unit(sync, &substreams));
        }
    }
    // An intact unit plays again.
    decoder.reset();
    let frame = decoder.decode(&units[0]).unwrap().unwrap();
    assert_eq!(frame.planes(), expected(&samples[0]));
}

#[test]
fn unsupported_streams_say_so() {
    let mut substream = Writer::default();
    substream.put(0b11, 2);
    write_restart(&mut substream, 0, 0);
    substream.align();
    let substreams = [substream.bytes];
    // 48 and 96 kHz.
    let different = unit(Some(&mlp_sync(0x01)), &substreams);
    assert_eq!(
        Decoder::new().decode(&different).unwrap_err(),
        TrueHdError::Unsupported("channels with different rates")
    );
    let reserved = unit(Some(&mlp_sync(0x4f)), &substreams);
    assert!(matches!(
        Decoder::new().decode(&reserved),
        Err(TrueHdError::Invalid(_))
    ));
}

#[test]
fn the_splitter_finds_units_between_other_data() {
    let (units, _) = stream(10);
    let mut data = units[1].clone();
    let garbage = data.len();
    data.extend(units[..3].concat());
    // A hole in a unit can cost the one it runs into, up to the next sync.
    data.extend(&units[3][..50]);
    data.extend(units[4..].concat());

    for piece in [1, 7, 1000, data.len()] {
        let mut splitter = Splitter::new();
        let mut found = vec![];
        for piece in data.chunks(piece) {
            splitter.push(piece);
            while let Some(unit) = splitter.next_unit() {
                found.push(unit.to_vec());
            }
        }
        assert_eq!(found[..3], units[..3]);
        assert_eq!(found[found.len() - 2..], units[8..]);
        assert!(splitter.skipped() >= garbage as u64);
    }
}

fn format(codec: Codec) -> PacketFormat {
    PacketFormat {
        codec,
        spec: StreamSpec::new(48_000, ChannelLayout::Surround7_1, SampleFormat::S24),
        frames_per_packet: None,
    }
}

#[test]
fn packets_hold_any_number_of_units() {
    let (units, samples) = stream(5);
    let mut decoder = TrueHdDecoderFactory
        .open(&format(Codec::TrueHd), None)
        .unwrap();
    let mut output = DecodedAudio::new();
    decoder.decode(&units[..3].concat(), &mut output).unwrap();
    assert_eq!(output.spec(), Some(format(Codec::TrueHd).spec));
    assert_eq!(output.frames(), 3 * SAMPLES);
    #[allow(clippy::cast_precision_loss)] // 24 bits fit
    let float = |sample: i32| sample as f32 / 8_388_608.0;
    let first = output.planes()[0].iter().map(|sample| sample.to_bits());
    let encoded = samples[..3].iter().flat_map(|unit| unit[0]);
    assert!(first.eq(encoded.map(|sample| float(sample).to_bits())));
}

#[test]
fn silence_replaces_what_cannot_be_decoded_after_damage() {
    let (units, _) = stream(5);
    let mut decoder = TrueHdDecoderFactory
        .open(&format(Codec::TrueHd), None)
        .unwrap();
    let mut output = DecodedAudio::new();
    decoder.decode(&units[0], &mut output).unwrap();
    output.clear();
    let error = decoder.decode(&units[1][..60], &mut output).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Decode);

    output.clear();
    decoder.decode(&units[2], &mut output).unwrap();
    assert_eq!(output.frames(), SAMPLES);
    assert!(
        output
            .planes()
            .iter()
            .flatten()
            .all(|&sample| sample == 0.0)
    );
    output.clear();
    decoder.decode(&units[4], &mut output).unwrap();
    assert!(
        output
            .planes()
            .iter()
            .flatten()
            .any(|&sample| sample != 0.0)
    );

    // After a seek there is no time to keep.
    decoder.reset();
    output.clear();
    decoder.decode(&units[2], &mut output).unwrap();
    assert_eq!(output.frames(), 0);
}

#[test]
fn the_factory_takes_only_its_codec() {
    assert!(TrueHdDecoderFactory.supports(&format(Codec::TrueHd)));
    let error = TrueHdDecoderFactory
        .open(&format(Codec::Ac3), None)
        .map(|_| ())
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
}
