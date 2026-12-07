#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(all(feature = "opus", feature = "aac"))]
//! YouTube's audio-only formats through the pipeline over [`HttpRangeSource`]
//! (spec/youtube Phase 0 spike, building on the spec/media Phase 0 container spike in
//! `video_containers.rs`).
//!
//! The fixtures are the unmodified bytes googlevideo served for itag 140 (AAC-LC in
//! fragmented MP4) and itag 251 (Opus in WebM) of short Creative Commons videos; see
//! `packages/youtube/tests/fixtures/media/README.md`. They are served through a fetcher
//! that answers range requests the way googlevideo does (`206` with the requested bytes),
//! so time seeks turn into range requests exactly as they would against YouTube.
//!
//! What holds today:
//!
//! * itag 140 decodes in full and seeks (to the exact frame) through
//!   [`HttpRangeSource`], whose requests are all open-ended (`bytes=N-`). Seeking back
//!   into an earlier fragment (YouTube cuts audio into ~10 s `moof`/`mdat` fragments,
//!   indexed by a `sidx` box) issues a new range request that starts at the sample's
//!   byte offset.
//! * itag 251 probes and selects its track, then the Opus decoder rejects symphonia's
//!   Matroska channel description (`Channels::Discrete`). spec/media Phase 2 fixes
//!   `moosicbox_opus`; when it lands, `itag_251_is_rejected_by_the_opus_decoder` turns
//!   into a decode and seek test like the itag 140 ones.

use std::{path::PathBuf, time::Duration};

use bytes::Bytes;
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{
    ErrorKind, PipelineBuilder, PipelineHandle, PipelineOptions,
    models::PortKind,
    nodes::{Hasher, NullSink, Totals},
};
use moosicbox_stream_utils::{http_fetcher::HttpFetcher, http_range_source::HttpRangeSource};
use pretty_assertions::assert_eq;
use switchy_thread::sync::{Arc, Mutex};
use symphonia::core::formats::probe::Hint;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// itag 140: 333 AAC frames of 1024 samples at 44.1 kHz. FFmpeg decodes the same
/// count (`ffmpeg -i sine_sweep_140.m4a -f s16le -` is 1 363 968 bytes of stereo s16).
const ITAG_140_FRAMES: u64 = 340_992;
/// Where a seek to 4 s lands in itag 140 (44.1 kHz).
const ITAG_140_SEEK_4S: u64 = 176_400;
/// Frames decoded after that seek: everything from 4 s to the end.
const ITAG_140_FRAMES_AFTER_4S: u64 = ITAG_140_FRAMES - ITAG_140_SEEK_4S;

/// `smpte_bars_140.m4a`: 1 111 AAC frames at 44.1 kHz in three fragments, starting at
/// bytes 791, 162 461, and 324 085. FFmpeg decodes the same count (4 550 656 bytes of
/// stereo s16).
const BARS_140_FRAMES: u64 = 1_137_664;
/// Where a seek to 5 s lands in it (inside the first fragment).
const BARS_140_SEEK_5S: u64 = 220_500;
/// The bytes of its first fragment's `mdat` box (header included).
const BARS_140_FIRST_MDAT: std::ops::Range<u64> = 2_607..162_461;

/// The `Range` requests a fetcher answered: `(start, end)` with an exclusive end, or
/// `None` for "to the end".
type Ranges = Arc<Mutex<Vec<(u64, Option<u64>)>>>;

/// Answers range requests from a fixture's bytes in 16 KiB chunks, like googlevideo's
/// `206 Partial Content` responses, and records each request.
#[derive(Clone)]
struct GooglevideoFixture {
    data: Bytes,
    ranges: Ranges,
}

#[async_trait::async_trait]
impl HttpFetcher for GooglevideoFixture {
    async fn fetch_range(
        &self,
        _url: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<Box<dyn futures::Stream<Item = Result<Bytes, BoxError>> + Send + Unpin>, BoxError>
    {
        self.ranges.lock().unwrap().push((start, end));
        let len = self.data.len() as u64;
        if start >= len {
            // googlevideo: `416 Requested range not satisfiable`, `Content-Range: bytes */len`.
            return Err(format!("416 Requested range not satisfiable: bytes */{len}").into());
        }
        let end = end.map_or(len, |end| end.min(len));
        let mut body = self
            .data
            .slice(usize::try_from(start).unwrap()..usize::try_from(end).unwrap());
        let mut chunks: Vec<Result<Bytes, BoxError>> = vec![];
        while !body.is_empty() {
            chunks.push(Ok(body.split_to(body.len().min(16 * 1024))));
        }
        Ok(Box::new(futures::stream::iter(chunks)))
    }

    async fn resource_len(&self, _url: &str) -> Result<Option<u64>, BoxError> {
        Ok(Some(self.data.len() as u64))
    }
}

fn fixture(name: &str) -> Bytes {
    Bytes::from(
        std::fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../youtube/tests/fixtures/media")
                .join(name),
        )
        .unwrap(),
    )
}

struct Remote {
    handle: PipelineHandle,
    totals: Totals,
    ranges: Ranges,
}

/// Plays `name` from a googlevideo-like server through [`HttpRangeSource`], with the
/// extension hint the server would derive from the format's container.
fn remote(name: &str, options: PipelineOptions) -> Remote {
    let data = fixture(name);
    let ranges = Ranges::default();
    let source = HttpRangeSource::with_fetcher(
        format!("https://rr1---sn-test.googlevideo.com/videoplayback?itag={name}"),
        Some(data.len() as u64),
        GooglevideoFixture {
            data,
            ranges: Arc::clone(&ranges),
        },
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

#[test_log::test]
fn itag_140_decodes_in_full_over_http() {
    runtime().block_on(async {
        let remote = remote("sine_sweep_140.m4a", PipelineOptions::default());
        remote.handle.finished().await.unwrap();
        remote.handle.stop().await;
        assert_eq!(remote.totals.frames(), ITAG_140_FRAMES);
        // The demuxer rewinds to the start once after probing; every request is
        // open-ended ("bytes=N-"), which googlevideo throttles above ~11.5 MiB.
        let ranges = remote.ranges.lock().unwrap().clone();
        assert_eq!(ranges, [(0, None), (0, None)]);
    });
}

#[test_log::test]
fn itag_140_seeks_to_the_exact_frame_over_http() {
    runtime().block_on(async {
        let remote = remote(
            "sine_sweep_140.m4a",
            PipelineOptions {
                start_paused: true,
                ..PipelineOptions::default()
            },
        );
        // Forward near the end, then back to 4 s.
        remote
            .handle
            .seek(Duration::from_millis(7_000))
            .await
            .unwrap();
        let landed = remote.handle.seek(Duration::from_secs(4)).await.unwrap();
        assert_eq!(landed.frames(), ITAG_140_SEEK_4S);
        remote.handle.resume();
        remote.handle.finished().await.unwrap();
        remote.handle.stop().await;

        // Paused until after both seeks, so exactly the audio from 4 s on was decoded.
        assert_eq!(remote.totals.frames(), ITAG_140_FRAMES_AFTER_4S);
        // This short video is one MP4 fragment (`moof` + `mdat`) that the demuxer holds
        // after the probe, so both seeks land inside it without another request.
        let ranges = remote.ranges.lock().unwrap().clone();
        assert_eq!(ranges, [(0, None), (0, None)]);
    });
}

#[test_log::test]
fn itag_251_is_rejected_by_the_opus_decoder() {
    runtime().block_on(async {
        let remote = remote("sine_sweep_251.webm", PipelineOptions::default());
        let outcome =
            switchy_async::time::timeout(Duration::from_secs(10), remote.handle.finished())
                .await
                .expect("the pipeline hung on the rejected track");
        let error = outcome.unwrap_err();
        remote.handle.stop().await;
        // The WebM probes and its Opus track is selected; the decoder turns down the
        // `Channels::Discrete` layout symphonia's Matroska reader reports.
        assert_eq!(error.kind, ErrorKind::Unsupported, "{error}");
        assert!(
            error
                .to_string()
                .contains("Opus channel positions do not match header"),
            "{error}"
        );
        assert_eq!(remote.totals.frames(), 0);
    });
}

#[test_log::test]
fn itag_140_seeks_back_across_fragments_with_a_new_range_request() {
    runtime().block_on(async {
        let full = remote("smpte_bars_140.m4a", PipelineOptions::default());
        full.handle.finished().await.unwrap();
        full.handle.stop().await;
        assert_eq!(full.totals.frames(), BARS_140_FRAMES);

        let remote = remote(
            "smpte_bars_140.m4a",
            PipelineOptions {
                start_paused: true,
                ..PipelineOptions::default()
            },
        );
        // Into the last fragment, then back into the first one.
        remote.handle.seek(Duration::from_secs(22)).await.unwrap();
        let landed = remote.handle.seek(Duration::from_secs(5)).await.unwrap();
        assert_eq!(landed.frames(), BARS_140_SEEK_5S);
        remote.handle.resume();
        remote.handle.finished().await.unwrap();
        remote.handle.stop().await;

        assert_eq!(remote.totals.frames(), BARS_140_FRAMES - BARS_140_SEEK_5S);
        let ranges = remote.ranges.lock().unwrap().clone();
        assert!(ranges.iter().all(|(_, end)| end.is_none()), "{ranges:?}");
        // The seek back reads the first fragment's index (already held) and requests
        // the bytes of the sample at 5 s directly, inside that fragment's `mdat`.
        let last = ranges.last().unwrap().0;
        assert!(BARS_140_FIRST_MDAT.contains(&last), "{ranges:?}");
    });
}
