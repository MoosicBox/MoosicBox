#![cfg(all(feature = "files", feature = "range", feature = "encoder-mp3"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Failing regression tests for known defects in the legacy server audio paths
//! (spec/audio-pipeline, "Known Defects"). Each test is `#[ignore]`d with its defect
//! id until the phase that fixes it un-ignores it.

use futures::StreamExt;
use moosicbox_files::{files::track::get_audio_bytes, range::parse_range};
use moosicbox_music_api::models::TrackSource;
use moosicbox_music_models::{ApiSource, AudioFormat, TrackApiSource};

fn fixture(name: &str) -> String {
    format!(
        "{}/../audio_pipeline/test_fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn local(path: String, format: AudioFormat) -> TrackSource {
    TrackSource::LocalFilePath {
        path,
        format,
        track_id: None,
        source: TrackApiSource::Api(ApiSource::library()),
    }
}

async fn collect(bytes: moosicbox_files::files::track::TrackBytes) -> Vec<u8> {
    let mut stream = bytes.stream;
    let mut out = vec![];
    while let Some(item) = stream.next().await {
        out.extend_from_slice(&item.unwrap().unwrap());
    }
    out
}

/// HTTP `Range` semantics (RFC 9110 §14.1.2) applied through the legacy
/// `parse_range` → `get_audio_bytes` composition used by `track_endpoint`.
async fn http_range(header_value: &str) -> Vec<u8> {
    let path = fixture("sine_s16_44100_stereo.flac");
    let range = parse_range(header_value).unwrap();
    let bytes = get_audio_bytes(
        local(path, AudioFormat::Flac),
        AudioFormat::Source,
        None,
        range.start.map(|x| x as u64),
        range.end.map(|x| x as u64),
    )
    .await
    .unwrap();
    collect(bytes).await
}

/// K3: `bytes=0-9` is inclusive and must return 10 bytes.
#[test_log::test(switchy_async::test(real_fs))]
#[ignore = "K3: inclusive HTTP range end is treated as exclusive (returns 9 bytes)"]
async fn k3_inclusive_range_end_returns_all_requested_bytes() {
    let file = std::fs::read(fixture("sine_s16_44100_stereo.flac")).unwrap();
    assert_eq!(http_range("0-9").await, file[0..=9]);
}

/// K3: `bytes=-5` is a suffix range: the last 5 bytes.
#[test_log::test(switchy_async::test(real_fs))]
#[ignore = "K3: suffix ranges are read as 0..5 instead of the last 5 bytes"]
async fn k3_suffix_range_returns_last_bytes() {
    let file = std::fs::read(fixture("sine_s16_44100_stereo.flac")).unwrap();
    assert_eq!(http_range("-5").await, file[file.len() - 5..]);
}

/// K2: a byte range on a transcode must either be honoured exactly or be rejected;
/// it must never silently return the whole encode.
#[test_log::test(switchy_async::test(real_fs))]
#[ignore = "K2: start/end are ignored on the transcode path"]
async fn k2_transcode_does_not_ignore_byte_range() {
    let result = get_audio_bytes(
        local(fixture("sine_s16_44100_stereo.flac"), AudioFormat::Flac),
        AudioFormat::Mp3,
        None,
        Some(100),
        Some(200),
    )
    .await;
    if let Ok(bytes) = result {
        let size = bytes.size;
        let body = collect(bytes).await;
        assert_eq!(
            body.len(),
            100,
            "transcode ignored the range (size={size:?})"
        );
    }
}

/// K1: a transcode must start streaming before the source has been fully decoded.
///
/// The source is a FIFO that delivers 1 s of WAV audio and then stalls without
/// closing. A streaming transcode returns and yields its first bytes; the legacy
/// implementation awaits the whole encode and never returns.
#[cfg(unix)]
#[test_log::test(switchy_async::test(real_fs, real_time))]
#[ignore = "K1: get_audio_bytes awaits the complete transcode before returning"]
async fn k1_transcode_streams_before_source_ends() {
    use std::io::Write as _;

    let dir = std::env::temp_dir().join(format!("moosicbox_k1_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let fifo = dir.join("source.wav");
    let _ = std::fs::remove_file(&fifo);
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );

    let writer_path = fifo.clone();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        let mut pipe = std::fs::OpenOptions::new()
            .write(true)
            .open(&writer_path)
            .unwrap();
        let rate: u32 = 44_100;
        let mut header = vec![];
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&u32::MAX.to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes()); // PCM
        header.extend_from_slice(&2u16.to_le_bytes()); // channels
        header.extend_from_slice(&rate.to_le_bytes());
        header.extend_from_slice(&(rate * 4).to_le_bytes());
        header.extend_from_slice(&4u16.to_le_bytes());
        header.extend_from_slice(&16u16.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&(u32::MAX - 36).to_le_bytes());
        pipe.write_all(&header).unwrap();
        pipe.write_all(&vec![0u8; rate as usize * 4]).unwrap();
        pipe.flush().unwrap();
        // Stall with the pipe open until the test finishes.
        let _ = stop_rx.recv();
    });

    let source = local(fifo.to_str().unwrap().to_string(), AudioFormat::Source);
    let first_chunk = switchy_async::time::timeout(std::time::Duration::from_secs(10), async {
        let bytes = get_audio_bytes(source, AudioFormat::Mp3, None, None, None)
            .await
            .unwrap();
        let mut stream = bytes.stream;
        stream.next().await.map(|item| item.unwrap().unwrap().len())
    })
    .await;

    let _ = stop_tx.send(());
    let _ = writer.join();
    let _ = std::fs::remove_dir_all(&dir);

    let first_chunk = first_chunk.expect("no transcoded bytes within 10 s of 1 s of input");
    assert!(first_chunk.is_some_and(|len| len > 0));
}

/// K20: the waveform for a buffer must have one value per decoded frame, not per
/// allocated frame of capacity.
#[test_log::test]
#[ignore = "K20: visualize sizes its output by capacity() instead of frames()"]
fn k20_visualize_uses_frame_count_not_capacity() {
    use symphonia::core::audio::{AudioBuffer, AudioSpec, layouts::CHANNEL_LAYOUT_STEREO};

    let mut buffer = AudioBuffer::<f32>::new(AudioSpec::new(44_100, CHANNEL_LAYOUT_STEREO), 1024);
    buffer.render_silence(Some(10));
    let values = moosicbox_files::files::track::visualize(&buffer);
    assert_eq!(values.len(), 10);
}
