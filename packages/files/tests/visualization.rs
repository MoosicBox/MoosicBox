#![cfg(feature = "files")]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Track visualizations decoded on the audio pipeline (spec/audio-pipeline Phase 7): one
//! level per decoded frame (K20), any channel count, and no panic on flat or empty audio.

use moosicbox_files::files::{
    track::{get_or_init_track_visualization, shape_visualization, stream_track_visualization},
    track_stream::frame_levels,
};
use moosicbox_music_api::models::{MediaRef, MediaStreamSource, StreamFormat};
use moosicbox_music_models::{ApiSource, TrackApiSource};

fn local(name: &str) -> MediaStreamSource {
    MediaStreamSource::LocalFilePath {
        path: format!(
            "{}/../audio_pipeline/test_fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ),
        format: StreamFormat::unknown_audio(),
        media: MediaRef::track(0, TrackApiSource::Api(ApiSource::library())),
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn every_decoded_frame_has_one_level() {
    let levels = frame_levels(&local("sine_s16_44100_stereo.flac"))
        .await
        .unwrap();
    assert_eq!(levels.len(), 88_200);
    // A steady sine: never silent throughout, never above the 7-bit level range.
    assert!(levels.iter().any(|level| *level > 0));
    assert!(levels.iter().all(|level| *level <= 127));
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn surround_sources_do_not_overflow() {
    let levels = frame_levels(&local("sine_s16_48000_5_1.wav"))
        .await
        .unwrap();
    // 0.5 s at 48 kHz.
    assert_eq!(levels.len(), 24_000);
    assert!(levels.iter().all(|level| *level <= 127));
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_visualization_has_at_most_max_points() {
    let points = get_or_init_track_visualization(&local("chirp_s16_44100_stereo.wav"), 333)
        .await
        .unwrap();
    assert_eq!(points.len(), 333);
    // Stretched to the full range.
    assert_eq!(points.iter().copied().min(), Some(0));
}

#[test_log::test]
fn flat_and_empty_audio_shape_without_panicking() {
    assert!(shape_visualization(&[], 333).is_empty());
    assert_eq!(shape_visualization(&[40; 1_000], 10), vec![0; 10]);
    assert_eq!(shape_visualization(&[1, 2, 3], 0), Vec::<u8>::new());
    // Neighbours differ by at most 50 after smoothing.
    let shaped = shape_visualization(&[0, 127, 0, 127], 4);
    assert!(
        shaped
            .windows(2)
            .all(|pair| (i16::from(pair[0]) - i16::from(pair[1])).abs() <= 50),
        "{shaped:?}"
    );
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_streamed_visualization_ends_with_the_whole_visualization() {
    use futures::StreamExt as _;

    let source = local("chirp_s16_44100_stereo.wav");
    let updates = stream_track_visualization(&source, 333, None)
        .unwrap()
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();

    let (last, partial) = updates.split_last().unwrap();
    assert!(last.done);
    assert_eq!(last.progress, Some(1.0));
    assert_eq!(
        last.points,
        get_or_init_track_visualization(&source, 333).await.unwrap()
    );
    // Any updates before it cover more and more of the track.
    assert!(partial.iter().all(|update| !update.done));
    assert!(
        partial
            .windows(2)
            .all(|pair| pair[0].points.len() < pair[1].points.len())
    );
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_missing_track_fails_before_streaming() {
    assert!(stream_track_visualization(&local("missing.flac"), 333, None).is_err());
}
