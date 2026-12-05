#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(feature = "aac", feature = "flac", feature = "mp3"))]
//! Encoding through the pipeline (spec/audio-pipeline Phase 6): every encoder's output
//! decodes back to the input signal, at any input rate and layout the codec supports.
//! Converters are inserted where the codec needs them (K6), FLAC is one stream rather than
//! one per batch (K5), and Ogg Opus ends with an end-of-stream page (K25).

use std::io::Cursor;

use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_encoder::pipeline::{encoder, supports};
use moosicbox_audio_pipeline::{
    Chain, ErrorKind, Item, StreamEvent,
    models::{
        ChannelLayout, Codec, Container, Format, OutputFormat, PortKind, RateControl, SampleFormat,
        StreamSpec,
    },
    nodes::{CaptureSink, Signal, ToneSource},
};
use symphonia::core::formats::probe::Hint;

const FREQUENCY: f64 = 1_000.0;
const AMPLITUDE: f64 = 0.5;

/// Encodes `frames` of a 1 kHz tone in `spec` as `format`; returns the encoded bytes.
fn encode(format: &OutputFormat, spec: StreamSpec, frames: u64) -> Vec<u8> {
    let source = ToneSource::new(
        spec,
        Signal::Sine {
            frequency: FREQUENCY,
            amplitude: AMPLITUDE,
        },
        frames,
    )
    .unwrap()
    .with_block_frames(1_000);
    let mut chain = Chain::new(source);
    chain.push_boxed(encoder(format).unwrap());
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    let mut segment = chain.into_segment(sink).unwrap();
    segment.run_to_end().unwrap();
    let items = captured.take();
    assert!(
        matches!(items.last(), Some(Item::Event(StreamEvent::EndOfStream))),
        "the encoder forwards the end of stream"
    );
    let mut bytes = vec![];
    let mut next_offset = 0;
    for item in items {
        if let Item::Data(moosicbox_audio_pipeline::Data::Bytes(chunk)) = item {
            assert_eq!(chunk.offset, next_offset, "chunks are contiguous");
            next_offset += chunk.data.len() as u64;
            bytes.extend_from_slice(&chunk.data);
        }
    }
    bytes
}

struct Decoded {
    spec: StreamSpec,
    /// Interleaved samples.
    samples: Vec<f32>,
}

impl Decoded {
    fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.spec.channels.count())
    }

    /// One channel's samples.
    fn channel(&self, channel: usize) -> Vec<f32> {
        let channels = usize::from(self.spec.channels.count());
        self.samples
            .iter()
            .skip(channel)
            .step_by(channels)
            .copied()
            .collect()
    }
}

fn decode(bytes: Vec<u8>, extension: &str) -> Decoded {
    let mut hint = Hint::new();
    hint.with_extension(extension);
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    let summary = segment.run_to_end().unwrap();
    let spec = summary
        .description
        .edges
        .iter()
        .rev()
        .find_map(|edge| match &edge.format {
            Some(Format::Pcm(spec)) => Some(*spec),
            _ => None,
        })
        .unwrap();
    Decoded {
        spec,
        samples: captured.take_interleaved(),
    }
}

/// The RMS of `samples`, skipping `skip` at each end (codec warm-up and tail).
fn rms(samples: &[f32], skip: usize) -> f64 {
    let body = &samples[skip.min(samples.len())..samples.len().saturating_sub(skip)];
    (body.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / body.len() as f64).sqrt()
}

/// The dominant frequency of `samples` at `rate`, from zero crossings.
fn frequency(samples: &[f32], rate: u32) -> f64 {
    let crossings = samples
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count();
    crossings as f64 * f64::from(rate) / samples.len() as f64
}

/// A lossy codec kept the tone: right pitch, right level.
fn assert_tone(decoded: &Decoded, input_seconds: u64) {
    let rate = decoded.spec.sample_rate;
    // Lossy codecs add priming and pad the last frame, but never drop audio (a flush that
    // leaves buffered samples unencoded would).
    assert!(
        decoded.frames() as u64 >= input_seconds * u64::from(rate),
        "{} frames decoded from {input_seconds} s at {rate} Hz",
        decoded.frames()
    );
    for channel in 0..usize::from(decoded.spec.channels.count()) {
        let samples = decoded.channel(channel);
        let level = rms(&samples, 4_096);
        assert!(
            (level - AMPLITUDE / 2f64.sqrt()).abs() < 0.05,
            "channel {channel} RMS {level}"
        );
        let pitch = frequency(&samples[4_096..samples.len() - 4_096], rate);
        assert!(
            (pitch - FREQUENCY).abs() < 10.0,
            "channel {channel} at {pitch} Hz"
        );
    }
}

fn spec(rate: u32, channels: ChannelLayout, format: SampleFormat) -> StreamSpec {
    StreamSpec::new(rate, channels, format)
}

#[test]
fn flac_is_lossless_and_one_stream() {
    for (input, bits) in [
        (spec(44_100, ChannelLayout::Stereo, SampleFormat::S16), 16),
        (spec(96_000, ChannelLayout::Stereo, SampleFormat::S24), 24),
        (
            spec(48_000, ChannelLayout::Surround5_1, SampleFormat::S16),
            16,
        ),
    ] {
        let frames = u64::from(input.sample_rate) * 3 / 2;
        let bytes = encode(&OutputFormat::new(Codec::Flac), input, frames);
        // K5: exactly one stream header, however many blocks were encoded.
        assert_eq!(bytes.windows(4).filter(|w| w == b"fLaC").count(), 1);
        let decoded = decode(bytes, "flac");
        assert_eq!(decoded.spec.sample_rate, input.sample_rate);
        assert_eq!(decoded.spec.channels, input.channels);
        assert_eq!(decoded.frames() as u64, frames);

        let reference = encode_reference(input, frames);
        let step = 1.0 / f64::from((1u32 << (bits - 1)) - 1);
        let worst = decoded
            .samples
            .iter()
            .zip(&reference)
            .map(|(a, b)| (f64::from(*a) - f64::from(*b)).abs())
            .fold(0.0, f64::max);
        assert!(
            worst <= step,
            "{input:?}: off by {worst} (one step is {step})"
        );
    }
}

/// The tone a [`ToneSource`] generates, interleaved.
fn encode_reference(input: StreamSpec, frames: u64) -> Vec<f32> {
    let source = ToneSource::new(
        input,
        Signal::Sine {
            frequency: FREQUENCY,
            amplitude: AMPLITUDE,
        },
        frames,
    )
    .unwrap();
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    Chain::new(source)
        .into_segment(sink)
        .unwrap()
        .run_to_end()
        .unwrap();
    captured.take_interleaved()
}

#[test]
fn wav_is_lossless() {
    let input = spec(48_000, ChannelLayout::Stereo, SampleFormat::F32);
    let bytes = encode(
        &OutputFormat::new(Codec::Pcm(SampleFormat::S24)),
        input,
        48_000,
    );
    assert_eq!(&bytes[..4], b"RIFF");
    let decoded = decode(bytes, "wav");
    assert_eq!(decoded.frames(), 48_000);
    let reference = encode_reference(input, 48_000);
    let worst = decoded
        .samples
        .iter()
        .zip(&reference)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f32::max);
    assert!(worst < 2.0 / 8_388_607.0, "off by {worst}");
}

#[test]
fn mp3_keeps_the_tone_and_takes_any_input_rate() {
    // 96 kHz is beyond MP3: the pipeline resamples for it (K6).
    for input in [
        spec(44_100, ChannelLayout::Stereo, SampleFormat::S16),
        spec(48_000, ChannelLayout::Mono, SampleFormat::S16),
        spec(96_000, ChannelLayout::Stereo, SampleFormat::S24),
    ] {
        let bytes = encode(
            &OutputFormat::new(Codec::Mp3),
            input,
            u64::from(input.sample_rate),
        );
        let decoded = decode(bytes, "mp3");
        assert!(decoded.spec.sample_rate <= 48_000);
        assert_eq!(decoded.spec.channels, input.channels);
        assert_tone(&decoded, 1);
    }
}

#[test]
fn aac_keeps_the_tone_and_downmixes_surround() {
    for (input, expected) in [
        (
            spec(44_100, ChannelLayout::Stereo, SampleFormat::S16),
            ChannelLayout::Stereo,
        ),
        (
            spec(48_000, ChannelLayout::Mono, SampleFormat::S16),
            ChannelLayout::Mono,
        ),
        // AAC here is mono or stereo: the pipeline maps 5.1 down (K6).
        (
            spec(48_000, ChannelLayout::Surround5_1, SampleFormat::S16),
            ChannelLayout::Stereo,
        ),
    ] {
        let format = OutputFormat::new(Codec::Aac);
        assert_eq!(format.container, Container::Adts);
        let bytes = encode(&format, input, u64::from(input.sample_rate));
        let decoded = decode(bytes, "aac");
        assert_eq!(decoded.spec.sample_rate, input.sample_rate);
        assert_eq!(decoded.spec.channels, expected);
        if input.channels != ChannelLayout::Surround5_1 {
            assert_tone(&decoded, 1);
        }
    }
}

#[cfg(feature = "opus")]
#[test]
fn ogg_opus_ends_with_an_end_of_stream_page() {
    let input = spec(44_100, ChannelLayout::Stereo, SampleFormat::S16);
    let bytes = encode(&OutputFormat::new(Codec::Opus), input, 44_100);
    // Walk the Ogg pages; K25: the last one carries the end-of-stream flag.
    let mut offset = 0;
    let mut last_flags = None;
    while offset + 27 <= bytes.len() {
        assert_eq!(&bytes[offset..offset + 4], b"OggS", "page at {offset}");
        let segments = usize::from(bytes[offset + 26]);
        let body: usize = bytes[offset + 27..offset + 27 + segments]
            .iter()
            .map(|len| usize::from(*len))
            .sum();
        last_flags = Some(bytes[offset + 5]);
        offset += 27 + segments + body;
    }
    assert_eq!(offset, bytes.len(), "the stream is whole pages");
    assert_eq!(last_flags.map(|flags| flags & 0x04), Some(0x04));
}

#[test]
fn unsupported_formats_are_errors_not_panics() {
    let mut format = OutputFormat::new(Codec::Flac);
    format.container = Container::Ogg;
    assert!(!supports(&format));
    let error = encoder(&format).err().unwrap();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(encoder(&OutputFormat::new(Codec::Pcm(SampleFormat::U8))).is_err());
}

#[test]
fn every_flac_compression_level_is_lossless_and_higher_levels_are_smaller() {
    let input = spec(44_100, ChannelLayout::Stereo, SampleFormat::S16);
    let frames = 44_100;
    let reference = encode_reference(input, frames);
    let step = 1.0 / f64::from(i16::MAX);
    let mut sizes = vec![];
    for level in 0..=8 {
        let mut format = OutputFormat::new(Codec::Flac);
        format.params.compression_level = Some(level);
        let bytes = encode(&format, input, frames);
        sizes.push(bytes.len());
        let decoded = decode(bytes, "flac");
        assert_eq!(decoded.frames() as u64, frames, "level {level}");
        let worst = decoded
            .samples
            .iter()
            .zip(&reference)
            .map(|(a, b)| (f64::from(*a) - f64::from(*b)).abs())
            .fold(0.0, f64::max);
        assert!(worst <= step, "level {level}: off by {worst}");
    }
    assert!(sizes[8] < sizes[0], "sizes by level: {sizes:?}");
}

#[test]
fn flac_compression_levels_above_8_are_rejected() {
    let mut format = OutputFormat::new(Codec::Flac);
    format.params.compression_level = Some(9);
    let error = encoder(&format).err().unwrap();
    assert_eq!(error.kind, ErrorKind::Encode);
}

/// The encoded size of three seconds of tone as `codec` at `kbps` (`None` for the
/// encoder's default).
fn encoded_size(codec: Codec, kbps: Option<u32>) -> usize {
    let mut format = OutputFormat::new(codec);
    format.params.rate_control = kbps.map(|kbps| RateControl::ConstantBitrate {
        bits_per_second: kbps * 1_000,
    });
    encode(
        &format,
        spec(48_000, ChannelLayout::Stereo, SampleFormat::S16),
        3 * 48_000,
    )
    .len()
}

#[test]
fn mp3_encodes_at_the_bitrate_asked_for() {
    for kbps in [128, 192, 256, 320] {
        let bytes = encoded_size(Codec::Mp3, Some(kbps));
        // Three seconds at `kbps`, give or take the encoder's start and end frames.
        let expected = (3 * kbps * 1_000 / 8) as usize;
        assert!(
            bytes.abs_diff(expected) < expected / 10,
            "{kbps} kbps: {bytes} bytes, expected about {expected}"
        );
    }
    assert_eq!(
        encoded_size(Codec::Mp3, None),
        encoded_size(Codec::Mp3, Some(320))
    );
}

#[test]
fn aac_and_opus_spend_fewer_bytes_at_lower_bitrates() {
    #[allow(unused_mut)]
    let mut codecs = vec![Codec::Aac];
    #[cfg(feature = "opus")]
    codecs.push(Codec::Opus);
    for codec in codecs {
        let low = encoded_size(codec, Some(64));
        let high = encoded_size(codec, Some(256));
        assert!(
            low < high,
            "{codec:?}: {low} bytes at 64 kbps, {high} at 256 kbps"
        );
    }
}
