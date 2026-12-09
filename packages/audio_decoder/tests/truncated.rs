#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! K11 (spec/audio-pipeline): the end of a container is recognized by its error kind, not
//! by comparing error strings, so a file that ends early decodes what it has and ends
//! cleanly instead of failing or hanging.

use std::io::Cursor;

use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::CaptureSink};
use symphonia::core::formats::probe::Hint;

fn decoded_frames(bytes: Vec<u8>, extension: &str) -> usize {
    let mut hint = Hint::new();
    hint.with_extension(extension);
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain
        .into_segment(sink)
        .unwrap()
        .run_to_end()
        .expect("a file that ends early still decodes to its end");
    captured.take_interleaved().len() / 2
}

#[test]
fn a_file_cut_short_decodes_what_it_has_and_ends() {
    let mut files = vec![
        ("sine_s16_44100_stereo.flac", "flac"),
        ("sine_44100_stereo_cbr320.mp3", "mp3"),
        ("chirp_s16_44100_stereo.wav", "wav"),
    ];
    // Symphonia decodes the others; Opus needs the crate's own decoder.
    if cfg!(feature = "opus") {
        files.push(("sine_48000_stereo.opus", "opus"));
    }
    for (name, extension) in files {
        let bytes = std::fs::read(format!(
            "{}/../audio_pipeline/test_fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let full = decoded_frames(bytes.clone(), extension);
        let cut = bytes[..bytes.len() * 3 / 5].to_vec();
        let partial = decoded_frames(cut, extension);
        assert!(
            partial > full / 3 && partial < full,
            "{name}: {partial} of {full} frames"
        );
    }
}
