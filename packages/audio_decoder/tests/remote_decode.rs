#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Decoding over HTTP through the pipeline (spec/audio-pipeline Phase 5): an async ranged
//! HTTP source feeding a demuxer through a blocking reader, with time seeks turning into
//! range requests. Replaces the legacy `RemoteByteStream` path (K8).

use std::{path::PathBuf, time::Duration};

use bytes::Bytes;
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{
    ErrorKind, PipelineBuilder, PipelineOptions,
    models::PortKind,
    nodes::{Hasher, NullSink},
};
use moosicbox_stream_utils::{http_range_source::HttpRangeSource, remote_bytestream::HttpFetcher};
use switchy_thread::sync::{Arc, Mutex};
use symphonia::core::formats::probe::Hint;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Serves a fixture's bytes from any offset in 4 KiB chunks, recording every range start;
/// optionally drops the connection after `fail_after` bytes of a response.
#[derive(Clone)]
struct FixtureFetcher {
    data: Bytes,
    ranges: Arc<Mutex<Vec<u64>>>,
    fail_after: Option<usize>,
}

#[async_trait::async_trait]
impl HttpFetcher for FixtureFetcher {
    async fn fetch_range(
        &self,
        _url: &str,
        start: u64,
        _end: Option<u64>,
    ) -> Result<Box<dyn futures::Stream<Item = Result<Bytes, BoxError>> + Send + Unpin>, BoxError>
    {
        self.ranges.lock().unwrap().push(start);
        let mut body = self.data.slice(usize::try_from(start).unwrap()..);
        let mut items: Vec<Result<Bytes, BoxError>> = vec![];
        let mut sent = 0;
        while !body.is_empty() {
            let take = body.len().min(4_096);
            if self.fail_after.is_some_and(|limit| sent + take > limit) {
                items.push(Err("connection reset by peer".into()));
                break;
            }
            items.push(Ok(body.split_to(take)));
            sent += take;
        }
        Ok(Box::new(futures::stream::iter(items)))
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
    let frames = line
        .split(' ')
        .find_map(|part| part.strip_prefix("frames="))
        .unwrap()
        .parse()
        .unwrap();
    let hash = line
        .split(' ')
        .find_map(|part| part.strip_prefix("hash="))
        .unwrap()
        .to_string();
    (frames, hash)
}

struct Remote {
    handle: moosicbox_audio_pipeline::PipelineHandle,
    totals: moosicbox_audio_pipeline::nodes::Totals,
    ranges: Arc<Mutex<Vec<u64>>>,
}

fn remote(name: &str, fail_after: Option<usize>, options: PipelineOptions) -> Remote {
    let data = fixture(name);
    let ranges = Arc::new(Mutex::new(vec![]));
    let fetcher = FixtureFetcher {
        data: data.clone(),
        ranges: Arc::clone(&ranges),
        fail_after,
    };
    let source = HttpRangeSource::with_fetcher(
        format!("https://example.test/{name}"),
        Some(data.len() as u64),
        fetcher,
    );
    let mut builder = PipelineBuilder::new_async(source).with_options(options);
    let mut hint = Hint::new();
    hint.with_extension(name.rsplit('.').next().unwrap());
    builder.reader(16 * 1024, move |reader| {
        SymphoniaDemuxer::from_reader(reader, hint)
    });
    builder.push(SymphoniaDecoder::default());
    let (hasher, totals) = Hasher::new(PortKind::Pcm);
    builder.push(hasher);
    let handle = builder.start(NullSink::new(PortKind::Pcm)).unwrap();
    Remote {
        handle,
        totals,
        ranges,
    }
}

fn runtime() -> switchy_async::runtime::Runtime {
    switchy_async::runtime::Builder::new()
        .flavor(switchy_async::RuntimeFlavor::MultiThread)
        .build()
        .unwrap()
}

#[test]
fn decoding_over_http_matches_decoding_the_file() {
    let runtime = runtime();
    for name in [
        "sine_s16_44100_stereo.flac",
        "sine_44100_stereo_cbr320.mp3",
        "sine_44100_stereo.m4a",
        "chirp_s16_44100_stereo.wav",
    ] {
        runtime.block_on(async {
            let remote = remote(name, None, PipelineOptions::default());
            remote.handle.finished().await.unwrap();
            remote.handle.stop().await;
            let (frames, hash) = golden(&format!("{name} gapless=true seek=none"));
            assert_eq!(remote.totals.frames(), frames, "{name}");
            assert_eq!(format!("{:016x}", remote.totals.hash()), hash, "{name}");
        });
    }
}

#[test]
fn time_seeks_become_range_requests() {
    let runtime = runtime();
    runtime.block_on(async {
        let name = "sine_s16_44100_stereo.flac";
        let remote = remote(
            name,
            None,
            PipelineOptions {
                start_paused: true,
                ..PipelineOptions::default()
            },
        );
        // Far forward (read ahead), then back near the start: a new range request.
        remote
            .handle
            .seek(Duration::from_millis(1_500))
            .await
            .unwrap();
        let landed = remote
            .handle
            .seek(Duration::from_millis(500))
            .await
            .unwrap();
        assert_eq!(landed.frames(), 22_050);
        remote.handle.resume();
        remote.handle.finished().await.unwrap();
        remote.handle.stop().await;

        // Paused until after both seeks, so exactly the 0.5 s seek's audio was decoded.
        let (frames, hash) = golden(&format!("{name} gapless=true seek=0.500"));
        assert_eq!(remote.totals.frames(), frames);
        assert_eq!(format!("{:016x}", remote.totals.hash()), hash);
        let ranges = remote.ranges.lock().unwrap().clone();
        assert!(ranges.len() >= 2, "{ranges:?}");
        assert!(ranges[1..].iter().all(|start| *start > 0), "{ranges:?}");
    });
}

#[test]
fn a_connection_dropped_mid_stream_fails_the_pipeline_instead_of_hanging() {
    let runtime = runtime();
    runtime.block_on(async {
        let remote = remote(
            "sine_s16_44100_stereo.flac",
            Some(40_000),
            PipelineOptions::default(),
        );
        let outcome =
            switchy_async::time::timeout(Duration::from_secs(10), remote.handle.finished())
                .await
                .expect("the pipeline hung after the connection dropped");
        let error = outcome.unwrap_err();
        assert!(
            matches!(error.kind, ErrorKind::Io | ErrorKind::Decode),
            "{error}"
        );
        assert!(error.to_string().contains("connection reset"), "{error}");
        remote.handle.stop().await;
    });
}
