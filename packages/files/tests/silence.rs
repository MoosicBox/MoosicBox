#![cfg(all(feature = "files", feature = "encoder-flac", feature = "encoder-mp3"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Generated silence on the audio pipeline (spec/audio-pipeline Phase 7): the requested
//! length in the requested format, with encode errors reported rather than lost (K19).

use std::io::Cursor;

use futures::StreamExt as _;
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::CaptureSink};
use moosicbox_files::files::track::{GetSilenceBytesError, get_silence_bytes};
use moosicbox_music_models::AudioFormat;
use symphonia::core::formats::probe::Hint;

async fn decode(format: AudioFormat, extension: &str) -> Vec<f32> {
    let mut stream = get_silence_bytes(format, 1).unwrap().stream;
    let mut bytes = vec![];
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.unwrap().unwrap());
    }
    let mut hint = Hint::new();
    hint.with_extension(extension);
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    captured.take_interleaved()
}

#[test_log::test(switchy_async::test(real_time))]
async fn silence_has_the_requested_length() {
    let flac = decode(AudioFormat::Flac, "flac").await;
    assert_eq!(flac.len(), 44_100 * 2);
    assert!(flac.iter().all(|sample| *sample == 0.0));

    let mp3 = decode(AudioFormat::Mp3, "mp3").await;
    assert!(mp3.len() >= 44_100 * 2);
    assert!(mp3.iter().all(|sample| sample.abs() < 1e-3));
}

#[test_log::test(switchy_async::test(real_time))]
async fn silence_without_a_format_is_refused() {
    assert!(matches!(
        get_silence_bytes(AudioFormat::Source, 1),
        Err(GetSilenceBytesError::InvalidSource)
    ));
    assert!(matches!(
        get_silence_bytes(AudioFormat::Flac, u64::MAX),
        Err(GetSilenceBytesError::DurationTooLarge)
    ));
}
