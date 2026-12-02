#![cfg(feature = "encoder-opus")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
//! The player on independent logical Ogg sections (chained streams) and family one
//! surround routing, with streams encoded by the pipeline's Opus encoder.

mod opus_common;

use moosicbox_audio_encoder::{
    opus_stream::{MultistreamLayout, OpusMultistreamEncodeConfig},
    pipeline::opus::{OpusEncoder, OpusSettings},
};
use opus_common::{Block, assert_output_failure_propagates, encode_result, play_blocks, spec};

const FRAMES: usize = 2457;

fn encode(channels: usize, phase: f32, surround: bool) -> Vec<u8> {
    let planes = (0..channels)
        .map(|channel| {
            (0..FRAMES)
                .map(|frame| {
                    #[allow(clippy::cast_precision_loss)]
                    let x = frame as f32 * (channel + 1) as f32;
                    x.mul_add(0.03, phase).sin() * 0.1
                })
                .collect()
        })
        .collect();
    let spec = spec(48_000, channels);
    if surround {
        let (streams, coupled, mapping) = match channels {
            3 => (2, 1, vec![0, 2, 1]),
            6 => (4, 2, vec![0, 4, 1, 2, 3, 5]),
            8 => (5, 3, vec![0, 6, 1, 2, 3, 4, 5, 7]),
            _ => unreachable!(),
        };
        let encoder = OpusEncoder::multistream(OpusMultistreamEncodeConfig {
            sample_rate: 48_000,
            frame_size: 960,
            layout: MultistreamLayout::new(streams, coupled, mapping).unwrap(),
            bitrates: vec![64_000; usize::from(streams)],
            mapping_family: 1,
        });
        encode_result(spec, planes, 480, vec![], encoder).unwrap()
    } else {
        let encoder = OpusEncoder::new(OpusSettings::default().output_format());
        encode_result(spec, planes, 480, vec![], encoder).unwrap()
    }
}

fn new_serial(bytes: &mut [u8], serial: u32) {
    let mut offset = 0;
    while offset < bytes.len() {
        let segments = usize::from(bytes[offset + 26]);
        let body: usize = bytes[offset + 27..offset + 27 + segments]
            .iter()
            .map(|&value| usize::from(value))
            .sum();
        let end = offset + 27 + segments + body;
        bytes[offset + 14..offset + 18].copy_from_slice(&serial.to_le_bytes());
        opus_common::recrc(bytes, offset, end);
        offset = end;
    }
}

fn playback(bytes: &[u8]) -> Vec<Block> {
    play_blocks(bytes, None)
}

#[test_log::test]
fn chained_independent_sections_preserve_pcm_same_and_changed_headers() {
    for second_channels in [1, 2] {
        let first = encode(1, 0.0, false);
        let mut second = encode(second_channels, 0.7, false);
        new_serial(&mut second, 42);
        let mut expected = playback(&first);
        expected.extend(playback(&second));
        let mut chained = first;
        chained.extend(second);
        assert_eq!(
            playback(&chained),
            expected,
            "second channels={second_channels}"
        );
    }
}

#[test_log::test]
fn chained_player_seek_crosses_section_boundary_without_losing_tail() {
    for channels in [1, 2] {
        let first = encode(1, 0.0, false);
        let mut second = encode(channels, 0.7, false);
        new_serial(&mut second, 42);
        let second_pcm: Vec<f32> = playback(&second)
            .into_iter()
            .flat_map(|(_, pcm)| pcm)
            .collect();
        assert_eq!(second_pcm.len(), FRAMES * channels);
        let mut chained = first;
        chained.extend(second);
        // 60 ms is frame 2880 on the concatenated audible clock, i.e. 423
        // frames into the second independently primed logical section.
        let sought = play_blocks(&chained, Some(0.06));
        assert!(sought.iter().all(|(count, _)| *count == channels));
        let actual: Vec<f32> = sought.into_iter().flat_map(|(_, pcm)| pcm).collect();
        assert_eq!(actual.len(), (FRAMES - 423) * channels);
        assert_eq!(actual, second_pcm[423 * channels..]);
    }
}

#[test_log::test]
fn player_propagates_output_failure_without_decoding_remaining_sections() {
    let mut bytes = encode(1, 0.0, false);
    let mut second = encode(2, 0.7, false);
    new_serial(&mut second, 42);
    bytes.extend(second);
    assert_output_failure_propagates(&bytes);
}

// Distinct channels are told apart by exact inequality.
#[allow(clippy::float_cmp)]
#[test_log::test]
fn family1_surround_reaches_player_with_distinct_channel_routing() {
    for channels in [3, 6, 8] {
        let actual = playback(&encode(channels, 0.0, true));
        assert!(actual.iter().all(|(count, _)| *count == channels));
        assert_eq!(
            actual
                .iter()
                .map(|(_, pcm)| pcm.len() / channels)
                .sum::<usize>(),
            FRAMES
        );
        let pcm: Vec<_> = actual.into_iter().flat_map(|(_, pcm)| pcm).collect();
        for channel in 0..channels {
            assert!(
                pcm.chunks_exact(channels)
                    .any(|frame| frame[channel].abs() > 0.001),
                "channels={channels} channel={channel}"
            );
        }
        assert!(
            pcm.chunks_exact(channels)
                .any(|frame| frame[0] != frame[1] && frame[1] != frame[2])
        );
    }
}
