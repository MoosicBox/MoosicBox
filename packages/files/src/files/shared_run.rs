//! Shared transcode runs with a progressive cache (spec/audio-pipeline D8 Tier 3, D14).
//!
//! A transcode whose byte layout is not fixed (FLAC, AAC, VBR MP3, Opus) has no length
//! until it has been produced. One [`SharedRun`] per (track, format) produces it once, at
//! full speed, into an in-memory cache that every request for it reads:
//!
//! * a request without a range streams from the start, following the producer;
//! * a range inside the produced region is answered at once (with `bytes a-b/*` while the
//!   total is unknown), and one further ahead waits for the producer (which runs much
//!   faster than real time), up to a timeout;
//! * once the run completes its exact length is known, and it is served like a file with
//!   exact ranges until evicted.
//!
//! A run that fails is removed, so nothing half-produced is ever served as complete; its
//! subscribers see the error. Completed runs are evicted least recently used first when
//! the cache exceeds its byte budget. Runs are keyed per track and format, so concurrent
//! requests for different tracks never contend on one lock.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures::StreamExt as _;
use moosicbox_music_api::models::{MediaStreamSource, StreamFormat};
use moosicbox_music_models::PlaybackQuality;
use switchy_async::sync::watch;
use thiserror::Error;

use super::{
    remote::{SourceRefresher, is_unavailable},
    track_stream::{TranscodeOptions, transcode},
};

/// The default byte budget of the cache: completed runs beyond it are evicted.
pub const DEFAULT_BUDGET: u64 = 512 * 1024 * 1024;

/// How long a range beyond the produced region waits for the producer.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(30);

/// Why a run failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct RunError {
    /// What went wrong.
    pub message: String,
    /// Whether the item isn't there to play (any more), rather than the run going wrong.
    pub unavailable: bool,
}

impl RunError {
    fn new(error: &(dyn std::error::Error + 'static)) -> Self {
        Self {
            message: error.to_string(),
            unavailable: is_unavailable(error),
        }
    }
}

/// How far a run has got.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// Bytes produced so far.
    pub produced: u64,
    /// `Some(Ok)` when complete, `Some(Err)` with the error when failed.
    pub outcome: Option<Result<(), RunError>>,
}

impl Progress {
    /// The exact length, once the run is complete.
    #[must_use]
    pub const fn complete_len(&self) -> Option<u64> {
        match self.outcome {
            Some(Ok(())) => Some(self.produced),
            _ => None,
        }
    }
}

/// One transcode run and its cached output.
pub struct SharedRun {
    /// Each chunk with the offset of its first byte.
    chunks: Mutex<Vec<(u64, Bytes)>>,
    progress: watch::Sender<Progress>,
}

impl SharedRun {
    fn new() -> Self {
        Self {
            chunks: Mutex::new(vec![]),
            progress: watch::Sender::new(Progress::default()),
        }
    }

    /// How far the run has got.
    #[must_use]
    pub fn progress(&self) -> Progress {
        self.progress.borrow().clone()
    }

    fn append(&self, chunk: Bytes) {
        let len = chunk.len() as u64;
        let mut chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
        let offset = chunks
            .last()
            .map_or(0, |(offset, last)| offset + last.len() as u64);
        chunks.push((offset, chunk));
        drop(chunks);
        self.progress
            .send_modify(|progress| progress.produced += len);
    }

    fn finish(&self, outcome: Result<(), RunError>) {
        self.progress
            .send_modify(|progress| progress.outcome = Some(outcome));
    }

    /// Waits until byte `offset` has been produced, the run has ended, or `timeout`
    /// passed; returns the progress then.
    pub async fn wait_for(&self, offset: u64, timeout: Duration) -> Progress {
        let mut receiver = self.progress.subscribe();
        let reached =
            receiver.wait_for(|progress| progress.produced > offset || progress.outcome.is_some());
        let _ = switchy_async::time::timeout(timeout, reached).await;
        self.progress()
    }

    /// The bytes `start..end` (to the end of the run when `end` is `None`), following the
    /// producer: chunks are yielded as they are produced, and a failure of the run ends
    /// the stream with its error.
    pub fn read(
        self: &Arc<Self>,
        start: u64,
        end: Option<u64>,
    ) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + use<> {
        let run = Arc::clone(self);
        let receiver = run.progress.subscribe();
        futures::stream::unfold(
            (run, receiver, start),
            move |(run, mut receiver, position)| async move {
                loop {
                    if end.is_some_and(|end| position >= end) {
                        return None;
                    }
                    if let Some(chunk) = run.slice(position, end) {
                        let next = position + chunk.len() as u64;
                        return Some((Ok(chunk), (run, receiver, next)));
                    }
                    let progress = run.progress();
                    match progress.outcome {
                        Some(Ok(())) if position >= progress.produced => return None,
                        Some(Err(error)) => {
                            return Some((
                                Err(std::io::Error::other(error)),
                                (run, receiver, u64::MAX),
                            ));
                        }
                        _ => {}
                    }
                    if receiver.changed().await.is_err() {
                        return None;
                    }
                }
            },
        )
    }

    /// The produced bytes from `position` within one chunk, up to `end`.
    // The lock guards the chunk list only while one chunk is found and sliced.
    #[allow(clippy::significant_drop_tightening)]
    fn slice(&self, position: u64, end: Option<u64>) -> Option<Bytes> {
        let chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
        let index = chunks
            .partition_point(|(offset, _)| *offset <= position)
            .checked_sub(1)?;
        let (offset, chunk) = &chunks[index];
        let chunk_end = offset + chunk.len() as u64;
        if position >= chunk_end {
            return None;
        }
        let from = usize::try_from(position - offset).ok()?;
        let to = usize::try_from(end.map_or(chunk_end, |end| end.min(chunk_end)) - offset).ok()?;
        (from < to).then(|| chunk.slice(from..to))
    }

    fn cached_bytes(&self) -> u64 {
        self.progress.borrow().produced
    }
}

struct Entry {
    run: Arc<SharedRun>,
    last_used: u64,
}

/// The shared runs, keyed per (track, format).
pub struct SharedRuns {
    runs: Mutex<BTreeMap<String, Entry>>,
    budget: u64,
    clock: AtomicU64,
    started: AtomicU64,
}

static GLOBAL: LazyLock<Arc<SharedRuns>> =
    LazyLock::new(|| Arc::new(SharedRuns::new(DEFAULT_BUDGET)));

impl SharedRuns {
    /// A set of runs whose completed entries are kept within `budget` bytes.
    #[must_use]
    pub const fn new(budget: u64) -> Self {
        Self {
            runs: Mutex::new(BTreeMap::new()),
            budget,
            clock: AtomicU64::new(0),
            started: AtomicU64::new(0),
        }
    }

    /// The server's shared runs.
    #[must_use]
    pub fn global() -> Arc<Self> {
        Arc::clone(&GLOBAL)
    }

    /// How many runs were started (each one a decode of its source).
    #[must_use]
    pub fn runs_started(&self) -> u64 {
        self.started.load(Ordering::Relaxed)
    }

    /// The exact length of `source` in `format` if a completed run of it is cached.
    #[must_use]
    pub fn complete_len(
        &self,
        source: &MediaStreamSource,
        format: impl Into<PlaybackQuality>,
    ) -> Option<u64> {
        let key = track_key(source, format.into());
        self.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .and_then(|entry| entry.run.progress().complete_len())
    }

    /// The run for `source` in `format` (a format and its encoder settings): the existing
    /// one, or a new one started now.
    #[must_use]
    pub fn get_or_start(
        self: &Arc<Self>,
        source: &MediaStreamSource,
        format: impl Into<PlaybackQuality>,
    ) -> Arc<SharedRun> {
        self.get_or_start_with(source, format, None)
    }

    /// [`Self::get_or_start`], a new run renewing a remote source's URL through `refresh`
    /// when it expires or is refused.
    #[must_use]
    pub fn get_or_start_with(
        self: &Arc<Self>,
        source: &MediaStreamSource,
        format: impl Into<PlaybackQuality>,
        refresh: Option<SourceRefresher>,
    ) -> Arc<SharedRun> {
        let format = format.into();
        let key = track_key(source, format);
        let now = self.clock.fetch_add(1, Ordering::Relaxed);
        let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = runs.get_mut(&key) {
            entry.last_used = now;
            return Arc::clone(&entry.run);
        }
        let run = Arc::new(SharedRun::new());
        runs.insert(
            key.clone(),
            Entry {
                run: Arc::clone(&run),
                last_used: now,
            },
        );
        drop(runs);
        self.started.fetch_add(1, Ordering::Relaxed);
        self.produce(key, source.clone(), format, refresh, Arc::clone(&run));
        run
    }

    fn produce(
        self: &Arc<Self>,
        key: String,
        source: MediaStreamSource,
        format: PlaybackQuality,
        refresh: Option<SourceRefresher>,
        run: Arc<SharedRun>,
    ) {
        let runs = Arc::clone(self);
        switchy_async::runtime::Handle::current().spawn_with_name(
            "files: shared transcode run",
            async move {
                let options = TranscodeOptions {
                    refresh,
                    ..TranscodeOptions::default()
                };
                let outcome = match transcode(&source, format, &options).await {
                    Ok(bytes) => {
                        let mut stream = bytes.stream;
                        let mut outcome = Ok(());
                        while let Some(item) = stream.next().await {
                            match item.and_then(|chunk| chunk) {
                                Ok(chunk) => run.append(chunk),
                                Err(error) => {
                                    outcome = Err(RunError::new(&error));
                                    break;
                                }
                            }
                        }
                        outcome
                    }
                    Err(error) => Err(RunError::new(&error)),
                };
                if let Err(error) = &outcome {
                    log::error!("Shared transcode run {key} failed: {error}");
                    // Never serve a failed run as complete: forget it (its readers still
                    // hold it and see the error).
                    runs.remove(&key, &run);
                }
                run.finish(outcome);
                runs.evict();
            },
        );
    }

    fn remove(&self, key: &str, run: &Arc<SharedRun>) {
        let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        if runs
            .get(key)
            .is_some_and(|entry| Arc::ptr_eq(&entry.run, run))
        {
            runs.remove(key);
        }
    }

    /// Evicts completed runs, least recently used first, until the cache is within its
    /// budget. Runs in progress are never evicted.
    // Eviction holds the map's lock throughout, so no run is added while it decides.
    #[allow(clippy::significant_drop_tightening)]
    fn evict(&self) {
        let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        let mut total: u64 = runs.values().map(|entry| entry.run.cached_bytes()).sum();
        while total > self.budget {
            let Some((key, bytes)) = runs
                .iter()
                .filter(|(_, entry)| entry.run.progress().complete_len().is_some())
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, entry)| (key.clone(), entry.run.cached_bytes()))
            else {
                break;
            };
            runs.remove(&key);
            total -= bytes;
        }
    }

    /// How many runs are cached.
    #[must_use]
    pub fn len(&self) -> usize {
        self.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether no runs are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// How a run's output format reads in its key: the format, then any bitrate (`@128k`)
/// and compression level (`/c8`), so each setting is its own run.
fn output_key(quality: PlaybackQuality) -> String {
    use std::fmt::Write as _;

    let mut key = quality.format.to_string();
    if let Some(bitrate) = quality.bitrate {
        let _ = write!(key, "@{bitrate}k");
    }
    if let Some(level) = quality.compression_level {
        let _ = write!(key, "/c{level}");
    }
    key
}

/// How a source's format reads in a run key: its container and its audio and video
/// codecs.
fn format_key(format: &StreamFormat) -> String {
    let codec = |codec: Option<String>| codec.unwrap_or_else(|| "NONE".to_string());
    format!(
        "{}/{}/{}",
        format.container,
        codec(format.audio.map(|audio| audio.codec.to_string())),
        codec(format.video.map(|video| video.codec.to_string())),
    )
}

/// How a source's request headers read in a run key.
fn headers_key(headers: Option<&[(String, String)]>) -> String {
    headers.map_or_default(|headers| {
        headers
            .iter()
            .map(|(k, v)| format!("{k}:{v}"))
            .collect::<Vec<_>>()
            .join(",")
    })
}

/// The cache key of a run: the source (the item it plays, plus the path of a local file,
/// with any request headers) and the output format.
///
/// A remote source is keyed by its item, not its URL: short-lived URLs change each time
/// the item is resolved, and they are all the same audio.
pub(crate) fn track_key(source: &MediaStreamSource, quality: PlaybackQuality) -> String {
    let output_format = output_key(quality);
    match source {
        MediaStreamSource::LocalFilePath {
            format,
            path,
            media,
        } => format!(
            "local:{media}:{format}:{path}:{output_format}",
            format = format_key(format)
        ),
        MediaStreamSource::RemoteUrl {
            format,
            media,
            headers,
            ..
        } => format!(
            "remote:{media}:{format}:{output_format}:{headers}",
            format = format_key(format),
            headers = headers_key(headers.as_deref()),
        ),
        MediaStreamSource::Segmented {
            format,
            media,
            headers,
            ..
        } => format!(
            "segmented:{media}:{format}:{output_format}:{headers}",
            format = format_key(format),
            headers = headers_key(headers.as_deref()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn collect(
        stream: impl futures::Stream<Item = Result<Bytes, std::io::Error>>,
    ) -> Result<Vec<u8>, String> {
        let mut stream = std::pin::pin!(stream);
        let mut out = vec![];
        while let Some(item) = stream.next().await {
            out.extend_from_slice(&item.map_err(|error| error.to_string())?);
        }
        Ok(out)
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn readers_follow_the_producer_and_agree() {
        let run = Arc::new(SharedRun::new());
        let early = switchy_async::runtime::Handle::current().spawn(collect(run.read(0, None)));
        let middle =
            switchy_async::runtime::Handle::current().spawn(collect(run.read(5, Some(25))));
        for i in 0..10u8 {
            run.append(Bytes::from(vec![i; 10]));
            switchy_async::time::sleep(Duration::from_millis(2)).await;
        }
        run.finish(Ok(()));
        let all: Vec<u8> = (0..10u8).flat_map(|i| [i; 10]).collect();
        assert_eq!(early.await.unwrap().unwrap(), all);
        assert_eq!(middle.await.unwrap().unwrap(), all[5..25]);
        // A late reader is served from the cache.
        assert_eq!(collect(run.read(95, None)).await.unwrap(), all[95..]);
        assert_eq!(run.progress().complete_len(), Some(100));
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn a_failure_reaches_every_reader() {
        let run = Arc::new(SharedRun::new());
        let reader = switchy_async::runtime::Handle::current().spawn(collect(run.read(0, None)));
        run.append(Bytes::from_static(b"partial"));
        run.finish(Err(RunError {
            message: "decoder exploded".to_string(),
            unavailable: false,
        }));
        assert_eq!(reader.await.unwrap(), Err("decoder exploded".to_string()));
        assert_eq!(run.progress().complete_len(), None);
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn waiting_for_bytes_ahead_returns_once_they_exist() {
        let run = Arc::new(SharedRun::new());
        let producer = {
            let run = Arc::clone(&run);
            switchy_async::runtime::Handle::current().spawn(async move {
                for _ in 0..5 {
                    switchy_async::time::sleep(Duration::from_millis(5)).await;
                    run.append(Bytes::from(vec![0; 100]));
                }
            })
        };
        let progress = run.wait_for(250, Duration::from_secs(10)).await;
        assert!(progress.produced > 250);
        producer.await.unwrap();
        // Nothing more will come: the wait times out with what exists.
        let progress = run.wait_for(10_000, Duration::from_millis(20)).await;
        assert_eq!(progress.produced, 500);
    }

    #[test_log::test]
    fn eviction_keeps_runs_in_progress_and_drops_the_least_recently_used() {
        let runs = SharedRuns::new(250);
        let run = |bytes: usize, complete: bool| {
            let run = Arc::new(SharedRun::new());
            run.append(Bytes::from(vec![0; bytes]));
            if complete {
                run.finish(Ok(()));
            }
            run
        };
        {
            let mut entries = runs.runs.lock().unwrap();
            for (key, bytes, complete, last_used) in [
                ("old", 100, true, 1),
                ("busy", 100, false, 0),
                ("new", 100, true, 2),
            ] {
                entries.insert(
                    key.to_string(),
                    Entry {
                        run: run(bytes, complete),
                        last_used,
                    },
                );
            }
        }
        runs.evict();
        let entries = runs.runs.lock().unwrap();
        assert_eq!(
            entries.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["busy", "new"]
        );
    }

    #[cfg(all(feature = "format-flac", feature = "format-mp3"))]
    #[test]
    fn each_bitrate_and_compression_level_is_its_own_run() {
        use moosicbox_music_models::AudioFormat;

        let mp3 = PlaybackQuality::new(AudioFormat::Mp3);
        let flac = PlaybackQuality::new(AudioFormat::Flac);
        let keys = [
            output_key(mp3),
            output_key(mp3.with_bitrate(Some(128))),
            output_key(mp3.with_bitrate(Some(320))),
            output_key(flac),
            output_key(flac.with_compression_level(Some(8))),
        ];
        assert_eq!(keys, ["MP3", "MP3@128k", "MP3@320k", "FLAC", "FLAC/c8"]);
    }

    #[cfg(feature = "format-mp3")]
    #[test_log::test(switchy_async::test(real_fs, real_time))]
    async fn a_failed_run_is_forgotten_and_its_readers_see_the_error() {
        let runs = Arc::new(SharedRuns::new(DEFAULT_BUDGET));
        let source = MediaStreamSource::LocalFilePath {
            path: "/definitely/not/a/track.flac".to_string(),
            format: StreamFormat::default(),
            media: moosicbox_music_api::models::MediaRef::track(
                0,
                moosicbox_music_models::TrackApiSource::Api(
                    moosicbox_music_models::ApiSource::library(),
                ),
            ),
        };
        let format = moosicbox_music_models::AudioFormat::Mp3;
        let run = runs.get_or_start(&source, format);
        assert!(collect(run.read(0, None)).await.is_err());
        let progress = run.wait_for(0, Duration::from_secs(10)).await;
        assert!(matches!(progress.outcome, Some(Err(_))));
        assert!(runs.is_empty(), "a failed run must not stay cached");
        // The next request starts over.
        let _ = runs.get_or_start(&source, format);
        assert_eq!(runs.runs_started(), 2);
    }
}
