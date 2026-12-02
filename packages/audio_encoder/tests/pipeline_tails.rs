#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(feature = "aac", feature = "flac", feature = "mp3"))]
//! Short and batched input through the pipeline's AAC, FLAC, and MP3 encoders: input
//! shorter than one codec block is held until the end of stream and then encoded once,
//! several batches make one stream, and every tail decodes with both channels intact
//! and the frame counts pinned here (raw, without gapless trimming).

use std::io::Cursor;

use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_encoder::pipeline::encoder;
use moosicbox_audio_pipeline::{
    Chain, Data, Item, StreamEvent,
    models::{ChannelLayout, Codec, OutputFormat, PortKind, SampleFormat, StreamSpec},
    nodes::{CaptureSink, MemorySource},
};
use symphonia::core::formats::probe::Hint;

/// Stereo sine planes (left at a quarter, right at minus an eighth, as the legacy encoder
/// tests used).
fn planes(frames: usize) -> Vec<Vec<f32>> {
    [0.25, -0.125]
        .into_iter()
        .map(|gain| {
            #[allow(clippy::cast_precision_loss)]
            (0..frames).map(|i| (i as f32 * 0.1).sin() * gain).collect()
        })
        .collect()
}

/// Encodes `frames` frames at `rate` in blocks of `block` frames, checking that the
/// encoder ends the stream once and a second finish adds nothing.
fn encode(codec: Codec, rate: u32, frames: usize, block: usize) -> Vec<u8> {
    let spec = StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::F32);
    let source = MemorySource::new(spec, planes(frames))
        .unwrap()
        .with_block_frames(block);
    let mut chain = Chain::new(source);
    chain.push_boxed(encoder(&OutputFormat::new(codec)).unwrap());
    let (sink, captured) = CaptureSink::new(PortKind::Bytes);
    let mut segment = chain.into_segment(sink).unwrap();
    segment.run_to_end().unwrap();
    segment.finish().unwrap();
    let mut bytes = vec![];
    let mut ends = 0;
    for item in captured.take() {
        match item {
            Item::Data(Data::Bytes(chunk)) => {
                assert_eq!(ends, 0, "{codec:?}: bytes after the end of stream");
                assert_eq!(chunk.offset, bytes.len() as u64, "{codec:?}: contiguous");
                bytes.extend_from_slice(&chunk.data);
            }
            Item::Event(StreamEvent::EndOfStream) => ends += 1,
            _ => {}
        }
    }
    assert_eq!(ends, 1, "{codec:?}: one end of stream");
    assert!(!bytes.is_empty(), "{codec:?}: emitted no stream");
    bytes
}

/// Decodes without gapless trimming; returns the rate and the planes.
fn decode(bytes: Vec<u8>, extension: &str) -> (u32, [Vec<f32>; 2]) {
    let mut hint = Hint::new();
    hint.with_extension(extension);
    let mut options = DecodeOptions::default();
    options.decoder.gapless = false;
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::new(options));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    let mut rate = 0;
    let mut planes = [vec![], vec![]];
    for item in captured.take() {
        if let Item::Data(Data::Pcm(block)) = item {
            rate = block.spec().sample_rate;
            assert_eq!(block.channels(), 2, "{extension}: stereo");
            for (plane, samples) in planes.iter_mut().zip(block.planes()) {
                plane.extend_from_slice(samples);
            }
        }
    }
    for (channel, plane) in planes.iter().enumerate() {
        assert!(
            plane.iter().any(|s| s.abs() > 0.001),
            "{extension}: channel {channel} decoded only silence"
        );
    }
    (rate, planes)
}

const fn extension(codec: Codec) -> &'static str {
    match codec {
        Codec::Aac => "aac",
        Codec::Flac => "flac",
        _ => "mp3",
    }
}

/// Two 512 frame batches at 48 kHz, less than one block of any of these codecs: held,
/// then encoded once at the end of stream, at the input rate (the legacy encoders
/// resampled to 44.1 kHz, K6, so their frame counts differ). FLAC is exact; the lossy
/// codecs pad to whole codec frames plus their priming.
#[test]
fn pending_tails_round_trip_at_the_input_rate() {
    for (codec, frames) in [
        (Codec::Aac, 3_072),
        (Codec::Flac, 1_024),
        (Codec::Mp3, 2_304),
    ] {
        let bytes = encode(codec, 48_000, 1_024, 512);
        if codec == Codec::Flac {
            assert_eq!(bytes.windows(4).filter(|w| w == b"fLaC").count(), 1);
        }
        let (rate, planes) = decode(bytes, extension(codec));
        assert_eq!(rate, 48_000, "{codec:?}");
        assert_eq!(planes[0].len(), frames, "{codec:?}: tail framing");
        if codec == Codec::Flac {
            let worst = planes
                .iter()
                .zip(self::planes(1_024))
                .flat_map(|(decoded, input)| {
                    decoded
                        .iter()
                        .zip(input)
                        .map(|(a, b)| (a - b).abs())
                        .collect::<Vec<_>>()
                })
                .fold(0.0, f32::max);
            assert!(
                worst <= 1.0 / 32_767.0,
                "lossless to 16 bits: off by {worst}"
            );
        }
    }
}

/// A 37 frame stream at a rate both codecs take natively: FLAC keeps exactly 37 frames,
/// MP3 two 1152 frame frames (LAME's priming and the padded tail).
///
/// The legacy MP3 encoder decoded to one frame more (3456 here, 6912 below): it let LAME
/// write its VBR/LAME tag frame, which a stream can never go back to fill in, so it
/// stayed an empty frame decoding to 1152 frames of silence. The pipeline encoder turns
/// the tag off; with the tag on, this same LAME setup decodes to 3456 frames again.
#[test]
fn native_rate_sub_block_tails() {
    for (codec, frames) in [(Codec::Flac, 37), (Codec::Mp3, 2_304)] {
        let (rate, planes) = decode(encode(codec, 44_100, 37, 37), extension(codec));
        assert_eq!(rate, 44_100, "{codec:?}");
        assert_eq!(planes[0].len(), frames, "{codec:?}");
    }
}

/// Eight 512 frame batches at 44.1 kHz finalize once into one MP3 stream of five
/// frames (the legacy encoder's six included its empty tag frame; see above).
#[test]
fn mp3_several_batches_finalize_once() {
    let (rate, planes) = decode(encode(Codec::Mp3, 44_100, 4_096, 512), "mp3");
    assert_eq!(rate, 44_100);
    assert_eq!(planes[0].len(), 5_760);
}
