#![cfg(all(feature = "files", feature = "encoder-opus"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Explicit Opus transcodes on the served path (`track_stream::transcode_to` with an
//! [`OpusSettings`] output format): every coding mode transcodes and decodes with the
//! source's clock, independent transcodes of one source with different settings each get
//! their own bytes, an invalid configuration ends the body with a terminal error, surround
//! input carries an explicit mapping header, and abandoning a transcode leaves nothing
//! behind for the next one.
//!
//! The served transcode encodes at the source's rate (the fixture is 48 kHz). Cells at
//! other rates run the same decode half (`track_stream::decode_pipeline`) and encoder
//! with a resampler between them.

use std::{io::Cursor, pin::Pin, time::Duration};

use bytes::Bytes;
use futures::{FutureExt as _, Stream, StreamExt as _};
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_encoder::{opus_stream::OpusEncodeMode, pipeline::opus::OpusSettings};
use moosicbox_audio_pipeline::{
    Chain, PipelineOptions, SeekTarget,
    models::{Epoch, Format, PortKind},
    nodes::{CaptureSink, Resample, byte_stream},
};
use moosicbox_files::files::{
    track::TrackBytes,
    track_stream::{self, TranscodeOptions},
};
use moosicbox_music_api::models::{MediaRef, MediaStreamSource, StreamFormat};
use moosicbox_music_models::{ApiSource, AudioFormat, TrackApiSource};
use symphonia::core::formats::probe::Hint;

const SILK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/silk.ogg");
const SURROUND: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../audio_pipeline/test_fixtures/sine_s16_48000_5_1.wav"
);

fn local(path: &str, format: AudioFormat) -> MediaStreamSource {
    MediaStreamSource::LocalFilePath {
        format: StreamFormat::from_audio_format(format).unwrap_or_else(StreamFormat::unknown_audio),
        path: path.to_owned(),
        media: MediaRef::track(0, TrackApiSource::Api(ApiSource::library())),
    }
}

fn source() -> MediaStreamSource {
    local(SILK, AudioFormat::Opus)
}

/// `mode` at `bitrate` with 20 ms packets.
fn settings(mode: OpusEncodeMode, bitrate: Option<u32>) -> OpusSettings {
    OpusSettings {
        mode,
        bitrate,
        ..OpusSettings::default()
    }
}

/// The served transcode of `source` with `settings`.
async fn served(source: &MediaStreamSource, settings: &OpusSettings) -> TrackBytes {
    track_stream::transcode_to(
        source,
        &settings.output_format(),
        AudioFormat::Opus,
        &TranscodeOptions::default(),
    )
    .await
    .unwrap()
}

type Body = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

/// The body of a served transcode, both error layers flattened.
fn body(bytes: TrackBytes) -> Body {
    bytes
        .stream
        .map(|item| match item {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(e)) => Err(e.to_string()),
            Err(e) => Err(format!("{e:?}")),
        })
        .boxed()
}

/// A transcode of the fixture with `settings` encoded at `rate`: the served transcode at
/// the source's own 48 kHz, otherwise its decode half resampled to `rate`.
async fn transcode(settings: OpusSettings, rate: u32) -> Body {
    if rate == 48_000 {
        return body(served(&source(), &settings).await);
    }
    let mut builder = track_stream::decode_pipeline(
        &source(),
        &TranscodeOptions::default(),
        PipelineOptions::default(),
    )
    .unwrap();
    builder.push(Resample::node(rate).unwrap());
    builder
        .push_boxed(moosicbox_audio_encoder::pipeline::encoder(&settings.output_format()).unwrap());
    let (sink, stream) = byte_stream(track_stream::DEFAULT_BUFFER);
    let handle = builder.start(sink).unwrap();
    futures::stream::unfold(stream.with_handle(handle), |mut stream| async move {
        let item = stream.next().await?;
        Some((item.map_err(|e| e.to_string()), stream))
    })
    .boxed()
}

/// Every item of `body`, which must succeed.
async fn drain(mut body: Body) -> Vec<u8> {
    let mut bytes = Vec::new();
    while let Some(item) = body.next().await {
        bytes.extend_from_slice(&item.unwrap());
    }
    bytes
}

async fn collect(settings: OpusSettings, rate: u32) -> Vec<u8> {
    drain(transcode(settings, rate).await).await
}

/// The decoded channels and frames of `bytes` from `seek` seconds, checking every sample
/// is finite and some are audible.
fn decode_layout(bytes: Vec<u8>, seek: Option<f64>) -> (usize, usize) {
    let mut hint = Hint::new();
    hint.with_extension("ogg");
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    if let Some(seek) = seek {
        segment
            .seek(SeekTarget::Time(Duration::from_secs_f64(seek)), Epoch(1))
            .unwrap();
    }
    let summary = segment.run_to_end().unwrap();
    let channels = summary
        .description
        .edges
        .iter()
        .rev()
        .find_map(|edge| match &edge.format {
            Some(Format::Pcm(spec)) => Some(usize::from(spec.channels.count())),
            _ => None,
        })
        .expect("a decoded PCM edge");
    let samples = captured.take_interleaved();
    assert!(samples.iter().all(|sample| sample.is_finite()));
    assert!(samples.iter().any(|sample| sample.abs() > 0.001));
    (channels, samples.len() / channels)
}

/// The decoded frames of mono `bytes` from `seek` seconds.
fn decode(bytes: Vec<u8>, seek: Option<f64>) -> usize {
    let (channels, frames) = decode_layout(bytes, seek);
    assert_eq!(channels, 1, "file mono layout changed");
    frames
}

/// The audible frames of an Ogg Opus file: the last page's granule position less the
/// pre-skip.
fn audible(bytes: &[u8]) -> u64 {
    let last = bytes
        .windows(4)
        .rposition(|window| window == b"OggS")
        .unwrap();
    let granule = u64::from_le_bytes(bytes[last + 6..last + 14].try_into().unwrap());
    let pre_skip = u16::from_le_bytes(bytes[38..40].try_into().unwrap());
    granule - u64::from(pre_skip)
}

/// Whether the last Ogg page of `bytes` is flagged end of stream.
fn ends_with_eos(bytes: &[u8]) -> bool {
    let last = bytes
        .windows(4)
        .rposition(|window| window == b"OggS")
        .unwrap();
    bytes[last + 5] & 4 != 0
}

// Do not replace the process-global panic hook: tests may run concurrently.
// Libtest captures hook output; the final assertion lists every failed cell.
fn public_case_failure(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("non-string panic payload")
}

async fn intended_public_file_mode_acceptance(
    mode: OpusEncodeMode,
    rates: &[u32],
    bitrates: &[u32],
) {
    let original = std::fs::read(SILK).unwrap();
    let mut failures = Vec::new();
    let mut attempted = 0;
    let mut cells = ProductCells::new(rates.len() * bitrates.len());
    let source_frames = decode(original.clone(), None);
    for &sample_rate in rates {
        for &bitrate in bitrates {
            let settings = settings(mode, Some(bitrate));
            if !cells.start(&format!("{settings:?} sample_rate={sample_rate}")) {
                continue;
            }
            attempted += 1;
            let outcome = std::panic::AssertUnwindSafe(async {
                // collect() unwraps terminal stream errors: a failed transcode is a
                // failure, never an accepted test outcome.
                let bytes = collect(settings, sample_rate).await;
                assert_ne!(bytes, original, "must actually transcode: {settings:?}");
                assert_eq!(&bytes[28..36], b"OpusHead");
                assert_eq!(
                    u32::from_le_bytes(bytes[40..44].try_into().unwrap()),
                    sample_rate,
                    "encoded at the cell's rate: {settings:?}"
                );
                assert_eq!(
                    decode(bytes.clone(), None),
                    source_frames,
                    "public file clock: {settings:?}"
                );
                assert_eq!(
                    decode(bytes.clone(), Some(0.05)),
                    source_frames - 2400,
                    "public file seek clock: {settings:?}"
                );
                assert_eq!(
                    bytes,
                    collect(settings, sample_rate).await,
                    "fresh file encoder state: {settings:?}"
                );
            })
            .catch_unwind()
            .await;
            cells.finish(
                outcome
                    .as_ref()
                    .err()
                    .map(|payload| public_case_failure(payload.as_ref())),
            );
            if let Err(payload) = outcome {
                failures.push(format!(
                    "{settings:?} sample_rate={sample_rate}: {}",
                    public_case_failure(payload.as_ref())
                ));
            }
        }
    }
    cells.complete();
    assert!(
        failures.is_empty(),
        "{} / {attempted} public file cells failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[switchy_async::test(real_fs)]
async fn intended_public_silk_low_rate_files_transcode_and_decode() {
    intended_public_file_mode_acceptance(
        OpusEncodeMode::Silk,
        &[8000, 12000, 16000, 24000, 48000],
        &[16_000, 24_000, 32_000, 64_000],
    )
    .await;
}

#[switchy_async::test(real_fs)]
async fn intended_public_hybrid_low_rate_files_transcode_and_decode() {
    intended_public_file_mode_acceptance(
        OpusEncodeMode::Hybrid,
        &[24000, 48000],
        &[32_000, 64_000],
    )
    .await;
}

#[switchy_async::test(real_fs)]
async fn intended_public_auto_low_rate_files_transcode_and_decode() {
    intended_public_file_mode_acceptance(OpusEncodeMode::Auto, &[48000], &[32_000, 64_000]).await;
}

/// Independent transcodes of one source with different settings each produce their own
/// bytes, whether they run one after another or at the same time.
#[switchy_async::test(real_fs)]
async fn independent_configurations_never_share_output() {
    let original = std::fs::read(SILK).unwrap();
    let fixed = settings(OpusEncodeMode::Default, None);
    let silk = settings(OpusEncodeMode::Silk, Some(24_000));
    let a = collect(fixed, 48_000).await;
    let b = collect(fixed, 24_000).await;
    let c = collect(silk, 48_000).await;
    assert_ne!(a, original);
    assert_ne!(b, original);
    assert_ne!(a, b);
    assert_ne!(a, c);
    assert_ne!(b, c);
    // First Ogg page has one 19-byte identification packet at offset 28.
    for bytes in [&a, &b, &c] {
        assert_eq!(&bytes[28..36], b"OpusHead");
    }
    assert_eq!(u32::from_le_bytes(a[40..44].try_into().unwrap()), 48000);
    assert_eq!(u32::from_le_bytes(b[40..44].try_into().unwrap()), 24000);
    assert_eq!(u32::from_le_bytes(c[40..44].try_into().unwrap()), 48000);

    // The same settings again, all at once: each still gets exactly its own bytes.
    let (again_a, again_b, again_c) = futures::join!(
        collect(fixed, 48_000),
        collect(fixed, 24_000),
        collect(silk, 48_000)
    );
    assert_eq!(a, again_a);
    assert_eq!(b, again_b);
    assert_eq!(c, again_c);
}

#[switchy_async::test(real_fs)]
async fn explicit_auto_transcode_keeps_clock_and_is_independent_of_default() {
    let default = settings(OpusEncodeMode::Default, None);
    let auto = settings(OpusEncodeMode::Auto, Some(192_000));
    let fixed = collect(default, 48_000).await;
    let adaptive = collect(auto, 48_000).await;
    assert_ne!(
        adaptive, fixed,
        "explicit Auto must not produce Default's bytes"
    );
    assert_eq!(adaptive, collect(auto, 48_000).await);
    assert_eq!(fixed, collect(default, 48_000).await);
    assert_eq!(audible(&adaptive), audible(&fixed));

    drop(served(&source(), &auto).await);
    assert_eq!(
        adaptive,
        collect(auto, 48_000).await,
        "cancellation must not retain Auto state"
    );

    expect_rejected(&invalid(auto)).await;
    assert_eq!(
        adaptive,
        collect(auto, 48_000).await,
        "failed Auto must not poison valid transcode"
    );
}

/// `settings` with a packet duration Opus does not have (7 ms).
fn invalid(settings: OpusSettings) -> moosicbox_audio_pipeline::models::OutputFormat {
    let mut format = settings.output_format();
    format.params.extras.insert(
        moosicbox_audio_encoder::pipeline::opus::FRAME_MS.into(),
        "7".into(),
    );
    format
}

/// A transcode to `format` (an invalid packet duration) is a terminal stream error: the
/// request starts, and its body is that error alone, never a complete (or partial) body.
async fn expect_rejected(format: &moosicbox_audio_pipeline::models::OutputFormat) {
    let bytes = track_stream::transcode_to(
        &source(),
        format,
        AudioFormat::Opus,
        &TranscodeOptions::default(),
    )
    .await
    .expect("the encoder rejects its settings in the stream, not up front");
    let items: Vec<_> = body(bytes).collect().await;
    let [Err(error)] = items.as_slice() else {
        panic!("an invalid configuration must end as one terminal error: {items:?}");
    };
    assert!(error.contains("packet duration"), "{error}");
}

#[switchy_async::test(real_fs)]
async fn invalid_configuration_is_a_terminal_stream_error() {
    let valid = collect(settings(OpusEncodeMode::Default, None), 48_000).await;
    expect_rejected(&invalid(settings(OpusEncodeMode::Default, None))).await;
    assert_eq!(
        valid,
        collect(settings(OpusEncodeMode::Default, None), 48_000).await,
        "a failed configuration must not affect the next valid one"
    );
}

/// Surround input is a mapping family 1 multistream with an explicit channel mapping, and
/// decodes back to every channel with the source's clock.
#[switchy_async::test(real_fs)]
async fn multistream_transcode_has_explicit_mapping_header() {
    let source = local(SURROUND, AudioFormat::Source);
    let bytes = drain(body(served(&source, &OpusSettings::default()).await)).await;
    assert_eq!(&bytes[28..36], b"OpusHead");
    assert_eq!(bytes[37], 6, "channel count");
    assert_eq!(bytes[46], 1, "surround must be family 1, never family 0");
    // Four streams, two coupled, Vorbis 5.1 order (RFC 7845 §5.1.1.2).
    assert_eq!(&bytes[47..55], &[4, 2, 0, 4, 1, 2, 3, 5]);
    assert!(ends_with_eos(&bytes));

    let original = std::fs::read(SURROUND).unwrap();
    let (source_channels, source_frames) = decode_layout(original, None);
    assert_eq!(source_channels, 6);
    assert_eq!(decode_layout(bytes, None), (6, source_frames));
}

#[switchy_async::test(real_fs)]
async fn cancelling_after_first_output_does_not_affect_the_next_transcode() {
    for mode in [OpusEncodeMode::Default, OpusEncodeMode::Auto] {
        let settings = settings(mode, Some(192_000));
        let expected = collect(settings, 48_000).await;
        let mut body = transcode(settings, 48_000).await;
        let first = body
            .next()
            .await
            .expect("transcode must produce an item")
            .unwrap();
        assert!(
            !first.is_empty(),
            "cancellation must happen after actual output"
        );
        // Drop the live consumer without draining it. The next transcode must create
        // fresh codec/filter state and reuse nothing of the abandoned one.
        drop(body);
        let actual = collect(settings, 48_000).await;
        assert_eq!(actual, expected, "mode={mode:?}");
        assert!(ends_with_eos(&actual), "retry must include completed EOS");
    }
}

#[switchy_async::test(real_fs)]
async fn dropping_consumer_does_not_poison_next_transcode() {
    let default = settings(OpusEncodeMode::Default, None);
    drop(served(&source(), &default).await);
    assert_eq!(
        collect(default, 48_000).await,
        collect(default, 48_000).await
    );
}

// Diagnostic selection never changes the default acceptance matrix. Use --nocapture.
struct ProductCells {
    selector: Option<usize>,
    expected: usize,
    seen: usize,
    started: usize,
    passed: usize,
    current: String,
}
impl ProductCells {
    fn new(expected: usize) -> Self {
        let selector = std::env::var("MOOSICBOX_OPUS_PRODUCT_CELL")
            .ok()
            .map(|value| {
                value
                    .parse::<usize>()
                    .expect("MOOSICBOX_OPUS_PRODUCT_CELL must be a zero-based cell index")
            });
        Self {
            selector,
            expected,
            seen: 0,
            started: 0,
            passed: 0,
            current: String::new(),
        }
    }
    fn start(&mut self, context: &str) -> bool {
        let index = self.seen;
        self.seen += 1;
        if self.selector.is_some_and(|selected| selected != index) {
            return false;
        }
        self.started += 1;
        self.current = format!("cell={index} {context}");
        eprintln!("PRODUCT_CELL_START {}", self.current);
        true
    }
    fn finish(&mut self, error: Option<&str>) {
        if let Some(error) = error {
            eprintln!("PRODUCT_CELL_FAIL {}: {error}", self.current);
        } else {
            self.passed += 1;
            eprintln!("PRODUCT_CELL_PASS {}", self.current);
        }
    }
    fn complete(&self) {
        eprintln!(
            "PRODUCT_COVERAGE kind={} expected={} seen={} attempted={} passed={} failed={} omitted={}",
            if self.selector.is_some() {
                "PARTIAL_DIAGNOSTIC"
            } else {
                "FULL"
            },
            self.expected,
            self.seen,
            self.started,
            self.passed,
            self.started - self.passed,
            self.expected - self.started
        );
        assert_eq!(
            self.seen, self.expected,
            "acceptance matrix enumeration changed"
        );
        assert!(self.started > 0, "cell selector matched zero cells");
        if self.selector.is_none() {
            assert_eq!(self.started, self.expected);
        }
    }
}
