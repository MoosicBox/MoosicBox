#![cfg(all(feature = "files", feature = "encoder-mp3"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! A server transcode streams (spec/audio-pipeline Phase 7.3): the first encoded bytes
//! arrive long before the source is decoded, and memory stays within the configured
//! buffers however long the track is (K1).

use std::{io::Write as _, time::Duration};

use moosicbox_audio_encoder::pipeline::encoder;
use moosicbox_audio_pipeline::{
    PipelineOptions,
    models::{Codec, OutputFormat},
    nodes::byte_stream,
};
use moosicbox_files::files::track_stream::{TranscodeOptions, decode_pipeline};
use moosicbox_music_api::models::{MediaRef, MediaStreamSource, StreamFormat};
use moosicbox_music_models::{ApiSource, TrackApiSource};

const RATE: u32 = 44_100;
const SECONDS: u32 = 180;

/// Writes a 3 minute 44.1 kHz stereo WAV of a slow chirp.
fn long_wav(path: &std::path::Path) {
    let frames = RATE * SECONDS;
    let mut file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let data_len = frames * 4;
    file.write_all(b"RIFF").unwrap();
    file.write_all(&(36 + data_len).to_le_bytes()).unwrap();
    file.write_all(b"WAVEfmt ").unwrap();
    file.write_all(&16u32.to_le_bytes()).unwrap();
    file.write_all(&1u16.to_le_bytes()).unwrap();
    file.write_all(&2u16.to_le_bytes()).unwrap();
    file.write_all(&RATE.to_le_bytes()).unwrap();
    file.write_all(&(RATE * 4).to_le_bytes()).unwrap();
    file.write_all(&4u16.to_le_bytes()).unwrap();
    file.write_all(&16u16.to_le_bytes()).unwrap();
    file.write_all(b"data").unwrap();
    file.write_all(&data_len.to_le_bytes()).unwrap();
    for i in 0..frames {
        let t = f64::from(i) / f64::from(RATE);
        let sample =
            (0.4 * (2.0 * std::f64::consts::PI * (200.0 + 10.0 * t) * t).sin() * 32_767.0) as i16;
        file.write_all(&sample.to_le_bytes()).unwrap();
        file.write_all(&sample.to_le_bytes()).unwrap();
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_transcode_streams_from_the_first_block_within_bounded_memory() {
    let dir = std::env::temp_dir().join(format!("moosicbox_streaming_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("long.wav");
    long_wav(&path);
    let source = MediaStreamSource::LocalFilePath {
        path: path.to_str().unwrap().to_string(),
        format: StreamFormat::unknown_audio(),
        media: MediaRef::track(0, TrackApiSource::Api(ApiSource::library())),
    };

    let capacity = 64 * 1024;
    let mut builder = decode_pipeline(
        &source,
        &TranscodeOptions::default(),
        PipelineOptions::default(),
    )
    .unwrap();
    builder.push_boxed(encoder(&OutputFormat::new(Codec::Mp3)).unwrap());
    let (sink, stream) = byte_stream(capacity);
    let handle = builder.start(sink).unwrap();
    let mut stream = stream.with_handle(handle.clone());

    let decoded = |handle: &moosicbox_audio_pipeline::PipelineHandle| {
        handle
            .snapshot()
            .nodes
            .values()
            .find(|node| node.descriptor.name == "symphonia_decoder")
            .map_or(0, |node| node.stats.frames_out)
    };

    // Time to first byte: the first chunk arrives before 1 % of the source is decoded.
    let first = stream.next().await.unwrap().unwrap();
    assert!(!first.is_empty());
    let total = u64::from(RATE * SECONDS);
    let at_first = decoded(&handle);
    assert!(
        at_first < total / 100,
        "{at_first} of {total} frames were decoded before the first byte"
    );

    // A stalled consumer: the transcode waits for it instead of buffering the track.
    switchy_async::time::sleep(Duration::from_secs(2)).await;
    let stalled = decoded(&handle);
    assert!(
        stalled < total / 2,
        "{stalled} of {total} frames were decoded while the consumer read nothing"
    );
    let mut received = first.len() as u64;
    while let Some(chunk) = stream.next().await {
        received += chunk.unwrap().len() as u64;
    }
    let stats = stream.stats();
    assert!(stats.producer_waits > 0, "{stats:?}");
    assert!(
        stats.high_watermark <= capacity + 64 * 1024,
        "the body buffer grew to {} bytes: {stats:?}",
        stats.high_watermark
    );
    for (id, queue) in handle.snapshot().queues {
        assert!(
            queue.high_watermark <= queue.capacity * 2,
            "queue {id:?} grew past its capacity: {queue:?}"
        );
    }
    // 3 minutes of 320 kbps MP3.
    assert!(received > 6_000_000, "{received} bytes");
    handle.finished().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
