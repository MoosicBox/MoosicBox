#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Decoding a stream split across several HTTP resources, as DASH and HLS deliver audio:
//! the segments read in order are the file, so decoding and seeking them must match
//! decoding the file.

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use bytes::Bytes;
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{
    ErrorKind, PipelineBuilder, PipelineOptions,
    models::PortKind,
    nodes::{Hasher, NullSink},
};
use moosicbox_stream_utils::{
    http_fetcher::HttpFetcher, http_range_source::HttpRangeSource,
    segmented_http_source::SegmentedHttpSource,
};
use moosicbox_stream_utils_models::{ByteRange, Container, Segment, SegmentedStream};
use switchy_thread::sync::{Arc, Mutex};
use symphonia::core::formats::probe::Hint;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Serves resources by URL, honoring ranges (with an exclusive `end`), and
/// records every request.
#[derive(Clone)]
struct Resources {
    resources: Arc<BTreeMap<String, Bytes>>,
    requests: Arc<Mutex<Vec<(String, u64)>>>,
    /// Bodies cut off after this many bytes.
    cut_after: Option<usize>,
    /// Whether the server says how big a resource is.
    sizes: bool,
}

#[async_trait::async_trait]
impl HttpFetcher for Resources {
    async fn fetch_range(
        &self,
        url: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<Box<dyn futures::Stream<Item = Result<Bytes, BoxError>> + Send + Unpin>, BoxError>
    {
        self.requests.lock().unwrap().push((url.to_string(), start));
        let data = self.resources.get(url).ok_or("no such resource")?;
        let end = end.map_or(data.len(), |x| usize::try_from(x).unwrap());
        let mut body = data.slice(usize::try_from(start).unwrap()..end);
        if let Some(limit) = self.cut_after {
            body.truncate(limit);
        }
        let mut items: Vec<Result<Bytes, BoxError>> = vec![];
        while !body.is_empty() {
            let take = body.len().min(4_096);
            items.push(Ok(body.split_to(take)));
        }
        Ok(Box::new(futures::stream::iter(items)))
    }

    async fn resource_len(&self, url: &str) -> Result<Option<u64>, BoxError> {
        Ok(self
            .sizes
            .then(|| self.resources.get(url).map(|x| x.len() as u64))
            .flatten())
    }
}

fn fixture(name: &str) -> Bytes {
    Bytes::from(
        std::fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../audio_pipeline/test_fixtures")
                .join(name),
        )
        .unwrap(),
    )
}

fn golden(key: &str) -> (u64, String) {
    let golden = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/characterization.golden"),
    )
    .unwrap();
    let line = golden.lines().find(|line| line.starts_with(key)).unwrap();
    let part = |name: &str| {
        line.split(' ')
            .find_map(|part| part.strip_prefix(name))
            .unwrap()
            .to_string()
    };
    (part("frames=").parse().unwrap(), part("hash="))
}

/// How a file is split into segments.
#[derive(Clone, Copy)]
enum Split {
    /// Each segment its own resource, the first one standing for an
    /// initialization segment.
    Resources,
    /// Each segment a byte range of the one file.
    Ranges,
}

/// `data` cut into segments of about `size` bytes, served by `resources`.
fn segmented(
    name: &str,
    data: &Bytes,
    size: usize,
    split: Split,
) -> (SegmentedStream, BTreeMap<String, Bytes>) {
    let mut resources = BTreeMap::new();
    let mut segments: Vec<Segment> = vec![];
    let whole = format!("https://example.test/{name}");
    for (index, start) in (0..data.len()).step_by(size).enumerate() {
        let end = (start + size).min(data.len());
        let segment = match split {
            Split::Resources => {
                let url = format!("https://example.test/{name}/{index}");
                resources.insert(url.clone(), data.slice(start..end));
                Segment::new(url)
            }
            Split::Ranges => Segment::new(&whole).with_byte_range(ByteRange {
                start: start as u64,
                end: end as u64 - 1,
            }),
        };
        segments.push(segment);
    }
    if matches!(split, Split::Ranges) {
        resources.insert(whole, data.clone());
    }
    let init = segments.remove(0);
    (
        SegmentedStream {
            container: Container::Mp4,
            init: Some(init),
            segments,
        },
        resources,
    )
}

struct Run {
    handle: moosicbox_audio_pipeline::PipelineHandle,
    totals: moosicbox_audio_pipeline::nodes::Totals,
    requests: Arc<Mutex<Vec<(String, u64)>>>,
}

fn run(
    name: &str,
    split: Split,
    fetcher: impl FnOnce(BTreeMap<String, Bytes>) -> Resources,
    options: PipelineOptions,
) -> Result<Run, moosicbox_audio_pipeline::PipelineError> {
    let data = fixture(name);
    let (stream, resources) = segmented(name, &data, 7_000, split);
    let fetcher = fetcher(resources);
    let requests = Arc::clone(&fetcher.requests);
    let mut builder =
        PipelineBuilder::new_async(SegmentedHttpSource::with_fetcher(stream, fetcher))
            .with_options(options);
    let mut hint = Hint::new();
    hint.with_extension(name.rsplit('.').next().unwrap());
    builder.reader(16 * 1024, move |reader| {
        SymphoniaDemuxer::from_reader(reader, hint)
    });
    builder.push(SymphoniaDecoder::default());
    let (hasher, totals) = Hasher::new(PortKind::Pcm);
    builder.push(hasher);
    let handle = builder.start(NullSink::new(PortKind::Pcm))?;
    Ok(Run {
        handle,
        totals,
        requests,
    })
}

/// Decodes `name` as one resource, for comparison.
async fn decode_whole(name: &str) -> (u64, u64) {
    let data = fixture(name);
    let url = format!("https://example.test/{name}");
    let source = HttpRangeSource::with_fetcher(
        url.clone(),
        Some(data.len() as u64),
        serving(BTreeMap::from([(url, data)])),
    );
    let mut builder = PipelineBuilder::new_async(source);
    let mut hint = Hint::new();
    hint.with_extension(name.rsplit('.').next().unwrap());
    builder.reader(16 * 1024, move |reader| {
        SymphoniaDemuxer::from_reader(reader, hint)
    });
    builder.push(SymphoniaDecoder::default());
    let (hasher, totals) = Hasher::new(PortKind::Pcm);
    builder.push(hasher);
    let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
    handle.finished().await.unwrap();
    handle.stop().await;
    (totals.frames(), totals.hash())
}

fn serving(resources: BTreeMap<String, Bytes>) -> Resources {
    Resources {
        resources: Arc::new(resources),
        requests: Arc::new(Mutex::new(vec![])),
        cut_after: None,
        sizes: true,
    }
}

fn runtime() -> switchy_async::runtime::Runtime {
    switchy_async::runtime::Builder::new()
        .flavor(switchy_async::RuntimeFlavor::MultiThread)
        .build()
        .unwrap()
}

#[test]
fn decoding_segments_matches_decoding_the_file() {
    let runtime = runtime();
    for split in [Split::Resources, Split::Ranges] {
        for name in [
            "sine_s16_44100_stereo.flac",
            "sine_44100_stereo_cbr320.mp3",
            "sine_44100_stereo.m4a",
            "chirp_s16_44100_stereo.wav",
        ] {
            runtime.block_on(async {
                let run = run(name, split, serving, PipelineOptions::default()).unwrap();
                run.handle.finished().await.unwrap();
                run.handle.stop().await;
                let segmented = (run.totals.frames(), run.totals.hash());

                assert_eq!(segmented, decode_whole(name).await, "{name}");
            });
        }
    }
}

#[test]
fn decoding_segments_matches_the_golden_decode() {
    let runtime = runtime();
    // The fixtures whose goldens decoding over plain HTTP matches too
    for name in ["sine_s16_44100_stereo.flac", "chirp_s16_44100_stereo.wav"] {
        runtime.block_on(async {
            let run = run(name, Split::Resources, serving, PipelineOptions::default()).unwrap();
            run.handle.finished().await.unwrap();
            run.handle.stop().await;
            let (frames, hash) = golden(&format!("{name} gapless=true seek=none"));
            assert_eq!(run.totals.frames(), frames, "{name}");
            assert_eq!(format!("{:016x}", run.totals.hash()), hash, "{name}");
        });
    }
}

#[test]
fn time_seeks_land_in_the_right_segment() {
    let runtime = runtime();
    for split in [Split::Resources, Split::Ranges] {
        runtime.block_on(async {
            let name = "sine_s16_44100_stereo.flac";
            let run = run(
                name,
                split,
                serving,
                PipelineOptions {
                    start_paused: true,
                    ..PipelineOptions::default()
                },
            )
            .unwrap();
            // Far forward, then back near the start
            run.handle.seek(Duration::from_millis(1_500)).await.unwrap();
            let landed = run.handle.seek(Duration::from_millis(500)).await.unwrap();
            assert_eq!(landed.frames(), 22_050);
            run.handle.resume();
            run.handle.finished().await.unwrap();
            run.handle.stop().await;

            let (frames, hash) = golden(&format!("{name} gapless=true seek=0.500"));
            assert_eq!(run.totals.frames(), frames);
            assert_eq!(format!("{:016x}", run.totals.hash()), hash);
            // A seek restarts reading mid-segment, not from the start
            let requests = run.requests.lock().unwrap().clone();
            assert!(requests.iter().any(|(_, start)| *start > 0), "{requests:?}");
        });
    }
}

#[test]
fn segments_of_unknown_size_are_refused() {
    let runtime = runtime();
    runtime.block_on(async {
        let run = run(
            "sine_s16_44100_stereo.flac",
            Split::Resources,
            |resources| Resources {
                sizes: false,
                ..serving(resources)
            },
            PipelineOptions::default(),
        );
        let error = match run {
            Ok(run) => {
                let error = run.handle.finished().await.unwrap_err();
                run.handle.stop().await;
                error
            }
            Err(error) => error,
        };
        assert!(error.to_string().contains("size of segment"), "{error}");
    });
}

#[test]
fn a_segment_that_ends_early_fails_instead_of_hanging() {
    let runtime = runtime();
    runtime.block_on(async {
        let run = run(
            "sine_s16_44100_stereo.flac",
            Split::Resources,
            |resources| Resources {
                cut_after: Some(5_000),
                ..serving(resources)
            },
            PipelineOptions::default(),
        )
        .unwrap();
        let outcome = switchy_async::time::timeout(Duration::from_secs(10), run.handle.finished())
            .await
            .expect("the pipeline hung after a segment ended early");
        let error = outcome.unwrap_err();
        assert!(
            matches!(error.kind, ErrorKind::Io | ErrorKind::Decode),
            "{error}"
        );
        assert!(error.to_string().contains("closed after"), "{error}");
        run.handle.stop().await;
    });
}
