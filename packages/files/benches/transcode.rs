//! Legacy transcode baseline (spec/audio-pipeline Phase 0.3).
//!
//! Measures, for a 2.0 s 44.1 kHz stereo FLAC fixture transcoded through
//! `get_audio_bytes`, the time to the first body chunk (`ttfb`) and to the end of the body
//! (`total`). With the legacy implementation the two are nearly equal because the whole
//! encode finishes before the first byte is returned (K1); the replacement must make `ttfb`
//! roughly one decode block.
//!
//! Run: `cargo bench -p moosicbox_files --bench transcode`

use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use futures::StreamExt;
use moosicbox_files::files::track::get_audio_bytes;
use moosicbox_music_api::models::TrackSource;
use moosicbox_music_models::{ApiSource, AudioFormat, TrackApiSource};

fn source() -> TrackSource {
    TrackSource::LocalFilePath {
        path: format!(
            "{}/../audio_pipeline/test_fixtures/sine_s16_44100_stereo.flac",
            env!("CARGO_MANIFEST_DIR")
        ),
        format: AudioFormat::Flac,
        track_id: None,
        source: TrackApiSource::Api(ApiSource::library()),
    }
}

/// Returns (time to first chunk, time to end of body).
async fn transcode(format: AudioFormat) -> (Duration, Duration) {
    let start = Instant::now();
    let bytes = get_audio_bytes(source(), format, None, None, None)
        .await
        .unwrap();
    let mut stream = bytes.stream;
    let mut first = None;
    while let Some(item) = stream.next().await {
        item.unwrap().unwrap();
        first.get_or_insert_with(|| start.elapsed());
    }
    (first.unwrap(), start.elapsed())
}

fn bench(c: &mut Criterion) {
    let runtime = switchy_async::runtime::Builder::new()
        .flavor(switchy_async::RuntimeFlavor::MultiThread)
        .build()
        .unwrap();
    let mut group = c.benchmark_group("transcode/sine_s16_44100_stereo.flac");
    group.sample_size(20);
    for format in [AudioFormat::Aac, AudioFormat::Mp3, AudioFormat::Opus] {
        for (label, pick) in [("ttfb", 0usize), ("total", 1usize)] {
            group.bench_function(BenchmarkId::new(label, format), |b| {
                b.iter_custom(|iters| {
                    let mut sum = Duration::ZERO;
                    for _ in 0..iters {
                        let (ttfb, total) = runtime.block_on(transcode(format));
                        sum += if pick == 0 { ttfb } else { total };
                    }
                    sum
                });
            });
        }
    }
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
