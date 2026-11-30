//! Decode baselines for the audio pipeline (spec/audio-pipeline Phase 0.3 + Spike B).
//!
//! For each fixture (held in memory, so no file I/O is measured) this compares:
//!
//! * `decode_only`: demux + decode, no copy out of the decoder (the floor);
//! * `legacy_alloc_copy`: the legacy loop's copy (a new `AudioBuffer` per packet);
//! * `reused_audiobuffer`: one reused `AudioBuffer<f32>` with `copy_to`;
//! * `planar_slice`: one reused contiguous `Vec<f32>` split into planes with
//!   `copy_to_slice_planar` (the candidate for pooled `AudioBlock`s);
//! * `legacy_full`: the whole legacy `decode_media_source_with_options` path with a no-op
//!   output (probe, handler, filters, per-packet allocation);
//! * `pipeline`: the replacement end to end, `SymphoniaDemuxer -> SymphoniaDecoder ->
//!   NullSink` on one pipeline segment (probe, pooled blocks, stats).
//!
//! Before benchmarking, it prints heap allocations per packet for each copy strategy
//! (counted by a global allocator in this binary).
//!
//! Run: `cargo bench -p moosicbox_audio_decoder --bench baseline`

use std::{
    alloc::{GlobalAlloc, Layout, System},
    hint::black_box,
    io::Cursor,
    sync::atomic::{AtomicUsize, Ordering},
};

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use moosicbox_audio_decoder::{
    AudioDecode, AudioDecodeError, AudioDecodeHandler, DecodeOptions, create_format_probe,
    decode_media_source_with_options,
};
use symphonia::core::{
    audio::{AudioBuffer, AudioSpec},
    codecs::{CodecParameters, audio::AudioDecoderOptions, registry::CodecRegistry},
    formats::{FormatOptions, FormatReader, Track, probe::Hint},
    io::{MediaSourceStream, MediaSourceStreamOptions},
    meta::MetadataOptions,
    packet::Packet,
};

struct CountingAllocator;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

#[allow(unsafe_code)]
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

const FIXTURES: &[&str] = &[
    "sine_s16_44100_stereo.flac",
    "chirp_s24_96000_stereo.flac",
    "sine_44100_stereo_cbr320.mp3",
    "sine_44100_stereo.m4a",
    "chirp_s16_44100_stereo.wav",
];

#[derive(Clone, Copy, Debug)]
enum Strategy {
    DecodeOnly,
    LegacyAllocCopy,
    ReusedAudioBuffer,
    PlanarSlice,
}

const STRATEGIES: &[Strategy] = &[
    Strategy::DecodeOnly,
    Strategy::LegacyAllocCopy,
    Strategy::ReusedAudioBuffer,
    Strategy::PlanarSlice,
];

impl Strategy {
    const fn name(self) -> &'static str {
        match self {
            Self::DecodeOnly => "decode_only",
            Self::LegacyAllocCopy => "legacy_alloc_copy",
            Self::ReusedAudioBuffer => "reused_audiobuffer",
            Self::PlanarSlice => "planar_slice",
        }
    }
}

fn load(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/../audio_pipeline/test_fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn hint(name: &str) -> Hint {
    let mut hint = Hint::new();
    if let Some(ext) = name.rsplit('.').next() {
        hint.with_extension(ext);
    }
    hint
}

fn open(name: &str, bytes: &[u8]) -> Box<dyn FormatReader> {
    let mss = MediaSourceStream::new(
        Box::new(Cursor::new(bytes.to_vec())),
        MediaSourceStreamOptions::default(),
    );
    create_format_probe()
        .probe(
            &hint(name),
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .unwrap()
}

struct RunStats {
    frames: u64,
    packets: u64,
}

/// Decode every packet with `strategy`, returning frames and packets decoded.
fn run(name: &str, bytes: &[u8], strategy: Strategy) -> RunStats {
    let mut reader = open(name, bytes);
    let track = reader
        .default_track(symphonia::core::formats::TrackType::Audio)
        .unwrap()
        .clone();
    let params = track
        .codec_params
        .as_ref()
        .and_then(CodecParameters::audio)
        .unwrap();
    let mut registry = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut registry);
    let mut decoder = registry
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .unwrap();

    let mut reused: Option<AudioBuffer<f32>> = None;
    let mut planar: Vec<f32> = vec![];
    let mut stats = RunStats {
        frames: 0,
        packets: 0,
    };

    while let Ok(Some(packet)) = reader.next_packet() {
        if packet.track_id != track.id {
            continue;
        }
        let Ok(decoded) = decoder.decode(&packet) else {
            continue;
        };
        stats.packets += 1;
        let frames = decoded.frames();
        stats.frames += frames as u64;
        match strategy {
            Strategy::DecodeOnly => {
                black_box(&decoded);
            }
            Strategy::LegacyAllocCopy => {
                let mut buf = AudioBuffer::<f32>::new(decoded.spec().clone(), decoded.capacity());
                buf.resize_uninit(frames);
                decoded.copy_to(&mut buf);
                black_box(&buf);
            }
            Strategy::ReusedAudioBuffer => {
                let buf = reused.get_or_insert_with(|| {
                    AudioBuffer::new(decoded.spec().clone(), decoded.capacity())
                });
                buf.clear();
                buf.resize_uninit(frames);
                decoded.copy_to(buf);
                black_box(&*buf);
            }
            Strategy::PlanarSlice => {
                let channels = decoded.spec().channels().count();
                let needed = channels * frames;
                if planar.len() < needed {
                    planar.resize(needed, 0.0);
                }
                let mut planes: [&mut [f32]; 8] = Default::default();
                for (slot, plane) in planes
                    .iter_mut()
                    .zip(planar[..needed].chunks_exact_mut(frames))
                {
                    *slot = plane;
                }
                decoded.copy_to_slice_planar(&mut planes[..channels]);
                black_box(&planes);
            }
        }
    }
    stats
}

struct NoopOutput;

impl AudioDecode for NoopOutput {
    fn decoded(
        &mut self,
        decoded: AudioBuffer<f32>,
        _packet: &Packet,
        _track: &Track,
    ) -> Result<(), AudioDecodeError> {
        black_box(decoded);
        Ok(())
    }
}

fn legacy_full(name: &str, bytes: &[u8]) {
    let mut handler =
        AudioDecodeHandler::new().with_output(Box::new(|_spec: AudioSpec, _duration| {
            Ok(Box::new(NoopOutput))
        }));
    let mss = MediaSourceStream::new(
        Box::new(Cursor::new(bytes.to_vec())),
        MediaSourceStreamOptions::default(),
    );
    decode_media_source_with_options(
        mss,
        &hint(name),
        &mut handler,
        DecodeOptions::default(),
        None,
        None,
    )
    .unwrap();
}

fn pipeline(name: &str, bytes: &[u8]) -> u64 {
    use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::NullSink};
    let demuxer = moosicbox_audio_decoder::pipeline::SymphoniaDemuxer::new(
        Box::new(Cursor::new(bytes.to_vec())),
        hint(name),
    );
    let mut chain = Chain::new(demuxer);
    let decoder = chain.push(moosicbox_audio_decoder::pipeline::SymphoniaDecoder::default());
    let summary = chain
        .into_segment(NullSink::new(PortKind::Pcm))
        .unwrap()
        .run_to_end()
        .unwrap();
    summary.nodes[&decoder].stats.items_out
}

fn report_allocations() {
    eprintln!("allocations per decoded packet (copy strategy only, decode_only subtracted):");
    for name in FIXTURES {
        let bytes = load(name);
        let measure = |strategy| {
            // Warm up so lazily grown buffers do not count.
            run(name, &bytes, strategy);
            let before = ALLOCATIONS.load(Ordering::Relaxed);
            let stats = run(name, &bytes, strategy);
            let allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;
            #[allow(clippy::cast_precision_loss)]
            let per_packet = allocations as f64 / stats.packets as f64;
            per_packet
        };
        let floor = measure(Strategy::DecodeOnly);
        let line = STRATEGIES[1..]
            .iter()
            .map(|s| format!("{}={:.2}", s.name(), measure(*s) - floor))
            .collect::<Vec<_>>()
            .join(" ");
        // The pipeline end to end, per decoded block, with the decoder's own allocations
        // (decode_only) subtracted.
        pipeline(name, &bytes);
        let before = ALLOCATIONS.load(Ordering::Relaxed);
        let blocks = pipeline(name, &bytes);
        let allocations = ALLOCATIONS.load(Ordering::Relaxed) - before;
        #[allow(clippy::cast_precision_loss)]
        let per_block = allocations as f64 / blocks as f64;
        eprintln!(
            "  {name}: decode_only={floor:.2} {line} pipeline={:.2} (total {per_block:.2} per block)",
            per_block - floor
        );
    }
}

fn bench(c: &mut Criterion) {
    report_allocations();
    for name in FIXTURES {
        let bytes = load(name);
        let frames = run(name, &bytes, Strategy::DecodeOnly).frames;
        let mut group = c.benchmark_group(format!("decode/{name}"));
        group.throughput(Throughput::Elements(frames));
        for strategy in STRATEGIES {
            group.bench_with_input(
                BenchmarkId::from_parameter(strategy.name()),
                strategy,
                |b, strategy| b.iter(|| run(name, &bytes, *strategy)),
            );
        }
        group.bench_function(BenchmarkId::from_parameter("legacy_full"), |b| {
            b.iter(|| legacy_full(name, &bytes));
        });
        group.bench_function(BenchmarkId::from_parameter("pipeline"), |b| {
            b.iter(|| pipeline(name, &bytes));
        });
        group.finish();
    }
}

criterion_group!(benches, bench);
criterion_main!(benches);
