//! Final transcode validation (spec/audio-pipeline Phase 11, architecture §14).
//!
//! Generates a 5 minute 44.1 kHz stereo FLAC, then transcodes it to AAC, MP3, and Opus
//! through the legacy `get_audio_bytes` and through the pipeline (`track_stream`),
//! measuring for each the time to the first body chunk, the time to the end of the body,
//! and the peak heap growth while it ran (counted by this binary's global allocator). The
//! pipeline is also measured starting from the middle of the track (a time seek).
//!
//! Prints a Markdown table. Run:
//! `cargo bench -p moosicbox_files --bench final_table`

#![allow(clippy::cast_precision_loss)]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use futures::StreamExt;
use moosicbox_audio_pipeline::{
    Chain, Data, Item,
    models::{ChannelLayout, Codec, OutputFormat, PortKind, SampleFormat, StreamSpec},
    nodes::{CaptureSink, Signal, ToneSource},
};
use moosicbox_files::files::{
    track::{TrackBytes, get_audio_bytes},
    track_stream::{TranscodeOptions, transcode},
};
use moosicbox_music_api::models::TrackSource;
use moosicbox_music_models::{ApiSource, AudioFormat, TrackApiSource};

struct Tracking;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size >= layout.size() {
            let live = LIVE.fetch_add(new_size - layout.size(), Ordering::Relaxed) + new_size
                - layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        } else {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Tracking = Tracking;

const SECONDS: u64 = 300;

/// A 5 minute FLAC of a sine sweep-free tone, written to a temporary file.
fn long_flac() -> String {
    let path = std::env::temp_dir().join("moosicbox_final_table_5min.flac");
    if !path.exists() {
        let spec = StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::S16);
        let tone = ToneSource::new(
            spec,
            Signal::Sine {
                frequency: 441.0,
                amplitude: 0.5,
            },
            44_100 * SECONDS,
        )
        .unwrap()
        .with_block_frames(4_096);
        let mut chain = Chain::new(tone);
        chain.push_boxed(
            moosicbox_audio_encoder::pipeline::encoder(&OutputFormat::new(Codec::Flac)).unwrap(),
        );
        let (sink, captured) = CaptureSink::new(PortKind::Bytes);
        chain.into_segment(sink).unwrap().run_to_end().unwrap();
        let mut bytes = vec![];
        for item in captured.take() {
            if let Item::Data(Data::Bytes(chunk)) = item {
                bytes.extend_from_slice(&chunk.data);
            }
        }
        std::fs::write(&path, bytes).unwrap();
    }
    path.to_string_lossy().into_owned()
}

fn source(path: &str) -> TrackSource {
    TrackSource::LocalFilePath {
        path: path.to_string(),
        format: AudioFormat::Flac,
        track_id: None,
        source: TrackApiSource::Api(ApiSource::library()),
    }
}

struct Measured {
    ttfb: Duration,
    total: Duration,
    bytes: u64,
    peak: usize,
}

async fn measure(open: impl std::future::Future<Output = TrackBytes>) -> Measured {
    measure_with_pause(open, Duration::ZERO).await
}

/// [`measure`] with a client that reads the first chunk and then pauses for `pause` (a
/// slow or paused player): what the server holds for it meanwhile is the peak.
async fn measure_with_pause(
    open: impl std::future::Future<Output = TrackBytes>,
    pause: Duration,
) -> Measured {
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let start = Instant::now();
    let track = open.await;
    let mut stream = track.stream;
    let mut ttfb = None;
    let mut bytes = 0;
    while let Some(item) = stream.next().await {
        bytes += item.unwrap().unwrap().len() as u64;
        if ttfb.is_none() && !pause.is_zero() {
            switchy_async::time::sleep(pause).await;
        }
        ttfb.get_or_insert_with(|| start.elapsed());
    }
    Measured {
        ttfb: ttfb.unwrap_or_default(),
        total: start.elapsed(),
        bytes,
        peak: PEAK.load(Ordering::Relaxed).saturating_sub(base),
    }
}

fn row(path: &str, format: AudioFormat, what: &str, m: &Measured) {
    let _ = path;
    println!(
        "| {format} | {what} | {:.1} ms | {:.0} ms | {:.2} MiB | {:.2} MiB |",
        m.ttfb.as_secs_f64() * 1_000.0,
        m.total.as_secs_f64() * 1_000.0,
        m.peak as f64 / 1_048_576.0,
        m.bytes as f64 / 1_048_576.0,
    );
}

fn main() {
    if std::env::args().any(|arg| arg == "--list") {
        return;
    }
    let runtime = switchy_async::runtime::Builder::new()
        .flavor(switchy_async::RuntimeFlavor::MultiThread)
        .build()
        .unwrap();
    let path = long_flac();
    println!(
        "5 minute 44.1 kHz stereo FLAC ({:.1} MiB)\n",
        std::fs::metadata(&path).unwrap().len() as f64 / 1_048_576.0
    );
    println!("(TTFB of a pausing client includes its pause.)\n");
    println!("| Output | Path | TTFB | Total | Peak heap growth | Encoded |");
    println!("| --- | --- | --- | --- | --- | --- |");
    for format in [AudioFormat::Aac, AudioFormat::Mp3, AudioFormat::Opus] {
        let legacy = runtime.block_on(measure(async {
            get_audio_bytes(source(&path), format, None, None, None)
                .await
                .unwrap()
        }));
        row(&path, format, "legacy", &legacy);
        let pipeline = runtime.block_on(measure(async {
            transcode(&source(&path), format, &TranscodeOptions::default())
                .await
                .unwrap()
        }));
        row(&path, format, "pipeline", &pipeline);
        let seek = runtime.block_on(measure(async {
            transcode(
                &source(&path),
                format,
                &TranscodeOptions {
                    seek: Some(Duration::from_secs(SECONDS / 2)),
                    ..TranscodeOptions::default()
                },
            )
            .await
            .unwrap()
        }));
        row(&path, format, "pipeline, from 2:30", &seek);
        let pause = Duration::from_secs(3);
        let legacy = runtime.block_on(measure_with_pause(
            async {
                get_audio_bytes(source(&path), format, None, None, None)
                    .await
                    .unwrap()
            },
            pause,
        ));
        row(&path, format, "legacy, client pauses 3 s", &legacy);
        let pipeline = runtime.block_on(measure_with_pause(
            async {
                transcode(&source(&path), format, &TranscodeOptions::default())
                    .await
                    .unwrap()
            },
            pause,
        ));
        row(&path, format, "pipeline, client pauses 3 s", &pipeline);
    }
}
