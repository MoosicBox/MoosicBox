#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "opus")]
//! Real Ogg Opus through the pipeline decode nodes (`SymphoniaDemuxer ->
//! SymphoniaDecoder`): nonzero stateful SILK and hybrid sequences decode to the pinned
//! C reference PCM exactly, one block per packet, with one end of stream; a mono stream
//! keeps its mono layout, and a decoder reset (a seek) reproduces the same output.
//!
//! The streams are built here page by page, so the decoder sees exactly the packets of
//! the reference fixtures (see `tests/fixtures/README.md`).

use std::{io::Cursor, time::Duration};

use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_pipeline::{
    Chain, Data, Item, Pull, SeekTarget, Segment, StreamEvent,
    models::{ChannelLayout, Epoch, PortKind},
    nodes::{CaptureHandle, CaptureSink},
};
use symphonia::core::formats::probe::Hint;

fn page(sequence: u32, flags: u8, granule: u64, packet: &[u8]) -> Vec<u8> {
    let mut page = b"OggS\0".to_vec();
    page.push(flags);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&42_u32.to_le_bytes());
    page.extend_from_slice(&sequence.to_le_bytes());
    page.extend_from_slice(&[0; 4]);
    let mut remaining = packet.len();
    let mut lacing = Vec::new();
    while remaining >= 255 {
        lacing.push(255);
        remaining -= 255;
    }
    lacing.push(u8::try_from(remaining).unwrap());
    page.push(u8::try_from(lacing.len()).unwrap());
    page.extend_from_slice(&lacing);
    page.extend_from_slice(packet);
    let mut crc = 0_u32;
    for byte in &page {
        crc ^= u32::from(*byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

const WB_PACKETS: [&[u8]; 4] = [
    include_bytes!("fixtures/wb_sequence_0.packet"),
    include_bytes!("fixtures/wb_sequence_1.packet"),
    include_bytes!("fixtures/wb_sequence_2.packet"),
    include_bytes!("fixtures/wb_sequence_3.packet"),
];

const HYBRID_PACKETS: [&[u8]; 4] = [
    include_bytes!("fixtures/hybrid_sequence_0.packet"),
    include_bytes!("fixtures/hybrid_sequence_1.packet"),
    include_bytes!("fixtures/hybrid_sequence_2.packet"),
    include_bytes!("fixtures/hybrid_sequence_3.packet"),
];

/// A mono Ogg Opus stream (mapping family 0) of `packets`, 960 frames each.
fn stream(gain: i16, pre_skip: u16, packets: &[&[u8]]) -> Vec<u8> {
    let mut head = b"OpusHead\x01\x01".to_vec();
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&48000_u32.to_le_bytes());
    head.extend_from_slice(&gain.to_le_bytes());
    head.push(0);
    let mut bytes = page(0, 2, 0, &head);
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&[0; 8]);
    bytes.extend(page(1, 0, 0, &tags));
    for (i, p) in packets.iter().enumerate() {
        bytes.extend(page(
            u32::try_from(i + 2).unwrap(),
            if i + 1 == packets.len() { 4 } else { 0 },
            u64::try_from((i + 1) * 960).unwrap(),
            p,
        ));
    }
    bytes
}

fn options(gapless: bool) -> DecodeOptions {
    let mut options = DecodeOptions::default();
    options.decoder.gapless = gapless;
    options.decoder.verify = true;
    options
}

/// Little-endian 16-bit reference PCM as f32, scaled by an output gain in Q7.8 dB.
fn reference(pcm: &[u8], gain: i16) -> Vec<f32> {
    let scale = 10_f32.powf(f32::from(gain) / (256.0 * 20.0));
    pcm.as_chunks::<2>()
        .0
        .iter()
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0 * scale)
        .collect()
}

/// What reached the sink.
#[derive(Debug, Default)]
struct Decoded {
    /// Frames per block.
    frames: Vec<usize>,
    samples: Vec<f32>,
    end_of_streams: usize,
}

fn collect(items: Vec<Item>) -> Decoded {
    let mut decoded = Decoded::default();
    for item in items {
        match item {
            Item::Data(Data::Pcm(block)) => {
                assert_eq!(block.spec().sample_rate, 48_000);
                assert_eq!(block.spec().channels, ChannelLayout::Mono);
                decoded.frames.push(block.frames());
                decoded.samples.extend_from_slice(block.plane(0));
            }
            Item::Event(StreamEvent::EndOfStream) => decoded.end_of_streams += 1,
            _ => {}
        }
    }
    decoded
}

fn segment(bytes: Vec<u8>, options: DecodeOptions) -> (Segment, CaptureHandle) {
    let mut hint = Hint::new();
    hint.with_extension("opus");
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::new(options));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    (chain.into_segment(sink).unwrap(), captured)
}

fn decode(bytes: Vec<u8>, options: DecodeOptions) -> Decoded {
    let (mut segment, captured) = segment(bytes, options);
    segment.run_to_end().unwrap();
    collect(captured.take())
}

#[test]
fn silk_ogg_pcm_is_nonzero_stateful_exact_and_ends_once() {
    let pcm = include_bytes!("fixtures/wb_sequence.api48.pcm");
    for gain in [0, 1536] {
        let decoded = decode(stream(gain, 0, &WB_PACKETS), options(false));
        assert_eq!(decoded.frames, [960; 4], "gain {gain}");
        assert_eq!(decoded.end_of_streams, 1, "gain {gain}");
        assert_eq!(decoded.samples, reference(pcm, gain), "gain {gain}");
        assert!(decoded.samples.iter().any(|x| *x != 0.0));
    }
    // With no declared delay, gapless trimming changes nothing.
    let gapless = decode(stream(0, 0, &WB_PACKETS), options(true));
    assert_eq!(gapless.samples, reference(pcm, 0));
    // Gapless off keeps the raw samples even with a declared container delay.
    let raw = decode(stream(0, 312, &WB_PACKETS), options(false));
    assert_eq!(raw.frames, [960; 4]);
    assert_eq!(raw.samples, reference(pcm, 0));
}

#[test]
fn hybrid_ogg_is_stateful_exact_and_ends_once() {
    let expected = reference(include_bytes!("fixtures/hybrid_sequence.pcm"), 0);
    assert!(expected.iter().any(|x| *x != 0.0));
    let decoded = decode(stream(0, 0, &HYBRID_PACKETS), options(false));
    assert_eq!(decoded.frames, [960; 4]);
    assert_eq!(decoded.end_of_streams, 1);
    assert_eq!(decoded.samples, expected);
}

/// Symphonia's stock Ogg probe labels a mono Opus track `FRONT_LEFT`; the decoder keeps
/// it mono through decoding and through the reset a seek performs, after which it
/// decodes the same samples again.
#[test]
fn stock_ogg_probe_mono_label_survives_decode_and_reset() {
    let bytes = stream(0, 0, &WB_PACKETS);
    let first = decode(bytes.clone(), options(false));
    assert_eq!(first.frames, [960; 4]);
    assert!(first.samples.iter().any(|x| *x != 0.0));

    let (mut segment, captured) = segment(bytes, options(false));
    segment.start().unwrap();
    while collect(captured.take()).frames.is_empty() {
        assert_eq!(segment.step().unwrap(), Pull::More, "nothing decoded");
    }
    segment
        .seek(SeekTarget::Time(Duration::ZERO), Epoch(1))
        .unwrap();
    segment.run_to_end().unwrap();
    let again = collect(captured.take());
    assert_eq!(again.frames, first.frames);
    assert_eq!(again.samples, first.samples);
    assert_eq!(again.end_of_streams, 1);
}
