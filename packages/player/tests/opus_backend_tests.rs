#![cfg(feature = "decoder-opus")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
//! The player's Opus decoding on the audio pipeline: gapless pre-skip and end trim,
//! output gain, seeks, a nonzero granule origin, a transcode re-entering the player, the
//! frozen stateful reference PCM, and failures that must not end playback as if it had
//! succeeded.

mod opus_common;

use std::{io::Cursor, time::Duration};

use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
#[cfg(feature = "encoder-opus")]
use moosicbox_audio_encoder::pipeline::opus::{OpusEncoder, OpusSettings};
use moosicbox_audio_pipeline::{
    Chain, Item, SeekTarget, StreamEvent,
    models::{Epoch, PortKind},
    nodes::{CaptureSink, StartAt},
};
#[cfg(feature = "encoder-opus")]
use moosicbox_music_models::AudioFormat;
use opus_common::{
    assert_output_failure_propagates, decode_memory, planes, play, play_blocks,
    player_decode_options, recrc,
};
#[cfg(feature = "encoder-opus")]
use opus_common::{blocks, play_into};
use symphonia::core::{
    formats::probe::Hint,
    io::{MediaSourceStream, MediaSourceStreamOptions},
};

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
    let end = page.len();
    recrc(&mut page, 0, end);
    page
}

fn stream(gain: i16, pre_skip: u16) -> Vec<u8> {
    let mut head = b"OpusHead\x01\x01".to_vec();
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&48000_u32.to_le_bytes());
    head.extend_from_slice(&gain.to_le_bytes());
    head.push(0);
    let mut bytes = page(0, 2, 0, &head);
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&[0; 8]);
    bytes.extend(page(1, 0, 0, &tags));
    let packets: [&[u8]; 4] = [
        include_bytes!("../../audio_decoder/tests/fixtures/wb_sequence_0.packet"),
        include_bytes!("../../audio_decoder/tests/fixtures/wb_sequence_1.packet"),
        include_bytes!("../../audio_decoder/tests/fixtures/wb_sequence_2.packet"),
        include_bytes!("../../audio_decoder/tests/fixtures/wb_sequence_3.packet"),
    ];
    for (i, p) in packets.iter().enumerate() {
        bytes.extend(page(
            u32::try_from(i + 2).unwrap(),
            if i == 3 { 4 } else { 0 },
            u64::try_from((i + 1) * 960).unwrap(),
            p,
        ));
    }
    bytes
}

/// The frozen stateful reference decode of the four packets, with `gain` applied.
fn expected(gain: i16) -> Vec<f32> {
    let factor = 10_f32.powf(f32::from(gain) / 5120.0);
    include_bytes!("../../audio_decoder/tests/fixtures/wb_sequence.api48.pcm")
        .chunks_exact(2)
        .map(|s| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0 * factor)
        .collect()
}

/// The start offsets of every Ogg page in `bytes`.
fn pages(bytes: &[u8]) -> Vec<usize> {
    bytes
        .windows(4)
        .enumerate()
        .filter_map(|(i, w)| (w == b"OggS").then_some(i))
        .collect()
}

#[test_log::test]
fn player_gapless_preskip_tail_gain_and_seek() {
    for gain in [0, 1536] {
        for seek in [None, Some(0.025)] {
            let mut bytes = stream(gain, 312);
            // Last page contains the fourth packet; truncate its audible tail by 111.
            let last = bytes.windows(4).rposition(|w| w == b"OggS").unwrap();
            bytes[last + 6..last + 14].copy_from_slice(&3729_u64.to_le_bytes());
            let end = bytes.len();
            recrc(&mut bytes, last, end);
            let reference = expected(gain);
            let start = 312 + if seek.is_some() { 1200 } else { 0 };
            let played = play(&bytes, seek);
            assert_eq!(played.len(), 1);
            assert_eq!(
                played[0],
                reference[start..3729],
                "gain={gain} seek={seek:?}"
            );
        }
    }
}

#[test_log::test]
fn nonzero_granule_origin_normalizes_player_seek() {
    let mut bytes = stream(0, 312);
    let starts = pages(&bytes);
    for (index, start) in starts.iter().copied().enumerate().skip(2) {
        let end = starts.get(index + 1).copied().unwrap_or(bytes.len());
        let granule = u64::from_le_bytes(bytes[start + 6..start + 14].try_into().unwrap()) + 10_000;
        bytes[start + 6..start + 14].copy_from_slice(&granule.to_le_bytes());
        recrc(&mut bytes, start, end);
    }
    let mut reader = moosicbox_audio_decoder::create_format_probe()
        .probe(
            &Hint::new(),
            MediaSourceStream::new(
                Box::new(Cursor::new(bytes.clone())),
                MediaSourceStreamOptions::default(),
            ),
            symphonia::core::formats::FormatOptions::default(),
            symphonia::core::meta::MetadataOptions::default(),
        )
        .unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().pts.get(), -312);
    for seek in [None, Some(0.025)] {
        let played = play(&bytes, seek);
        assert_eq!(
            played[0],
            expected(0)[312 + if seek.is_some() { 1200 } else { 0 }..],
            "seek={seek:?}"
        );
    }
}

#[cfg(feature = "encoder-opus")]
#[test_log::test]
fn transcode_reenters_gapless_player() {
    // Decoded, encoded again by the pipeline's Opus encoder, and played: the encoded
    // stream keeps the decoded clock exactly.
    let ogg = opus_common::transcode(
        stream(0, 312),
        vec![],
        OpusEncoder::new(OpusSettings::default().output_format()),
    )
    .unwrap();
    assert!(ogg.windows(4).filter(|w| *w == b"OggS").count() > 2);
    let played = play(&ogg, None);
    assert_eq!(played.len(), 1);
    assert_eq!(played[0].len(), 3840 - 312);
    assert!(played[0].iter().any(|x| x.abs() > 0.001));

    // The player's own in-process transcode (a playback quality other than the file's):
    // decode, encode, decode, with the same exact clock.
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    play_into(&stream(0, 312), None, sink, AudioFormat::Opus).unwrap();
    let transcoded = planes(&blocks(captured.take()));
    assert_eq!(transcoded.len(), 1);
    assert_eq!(transcoded[0].len(), 3840 - 312);
    assert!(transcoded[0].iter().any(|x| x.abs() > 0.001));
}

#[test_log::test]
fn player_pcm_matches_frozen_stateful_reference() {
    for gain in [0, 1536] {
        let blocks = play_blocks(&stream(gain, 0), None);
        assert!(blocks.iter().all(|(channels, _)| *channels == 1));
        assert_eq!(
            blocks.iter().map(|(_, pcm)| pcm.len()).collect::<Vec<_>>(),
            [960; 4],
            "one block per packet"
        );
        let reference = expected(gain);
        assert!(reference.iter().any(|s| s.abs() > 0.001));
        assert_eq!(planes(&blocks)[0], reference, "gain={gain}");
    }
}

#[test_log::test]
fn pipeline_decode_from_memory_matches_frozen_reference_and_ends() {
    for gain in [0, 1536] {
        let decoded = decode_memory(stream(gain, 0)).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0], expected(gain), "gain={gain}");
    }
}

#[test_log::test]
fn player_propagates_output_failure_without_success_end() {
    assert_output_failure_propagates(&stream(0, 0));
}

struct NoSeek(Cursor<Vec<u8>>);
impl std::io::Read for NoSeek {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buffer)
    }
}
impl std::io::Seek for NoSeek {
    fn seek(&mut self, _: std::io::SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::other("product seek failed"))
    }
}
impl symphonia::core::io::MediaSource for NoSeek {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.0.get_ref().len() as u64)
    }
}

fn no_seek_demuxer() -> SymphoniaDemuxer {
    SymphoniaDemuxer::new(Box::new(NoSeek(Cursor::new(stream(0, 0)))), Hint::new())
}

#[test_log::test]
fn seek_failure_is_not_silent_eof() {
    // Opened from a position, as the player opens a track to seek it.
    let mut chain = Chain::new(StartAt::new(no_seek_demuxer(), Duration::from_millis(25)));
    chain.push(SymphoniaDecoder::new(player_decode_options()));
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let error = chain
        .into_segment(sink)
        .unwrap()
        .run_to_end()
        .expect_err("a failed start position must not play from elsewhere or end silently");
    assert!(error.message.contains("product seek failed"), "{error}");
    assert!(
        !captured
            .take()
            .iter()
            .any(|item| matches!(item, Item::Data(_) | Item::Event(StreamEvent::EndOfStream))),
        "nothing was played and the track did not end"
    );

    // Seeking a running track.
    let mut chain = Chain::new(no_seek_demuxer());
    chain.push(SymphoniaDecoder::new(player_decode_options()));
    let (sink, _captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    let error = segment
        .seek(SeekTarget::Time(Duration::from_millis(25)), Epoch(1))
        .expect_err("a failed seek must be reported");
    assert!(error.message.contains("product seek failed"), "{error}");
}
