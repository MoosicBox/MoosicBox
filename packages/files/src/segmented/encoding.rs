//! A track being encoded to AAC at one bitrate, frame by frame.
//!
//! An [`Encoding`] starts encoding the track from its beginning as soon as it
//! is made, and keeps every frame it produces. Requests read frames as they
//! arrive: the header (the frames' format and the track's length) is known
//! once the first frame is out, so playlists and the initialization segment
//! don't wait for the rest, and a media segment waits only for its own
//! frames.
//!
//! A segment far ahead of the encode (a seek) starts another encode at that
//! segment instead of waiting for the first to get there. It begins a few
//! frames early, so the encoder has settled by the first frame it keeps, and
//! stops when it reaches frames another encode already produced. Every encode
//! is cut at multiples of the frame length from the start of the track, so
//! their frames line up and decode as one stream. When the decoder resamples
//! the track, encodes started part way through don't line up exactly, so they
//! start from the beginning instead and keep only the frames that are
//! missing.

use std::{
    collections::BTreeMap,
    num::NonZeroU32,
    ops::Range,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use moosicbox_audio_pipeline::{
    Emitter, FormatInfo, Negotiated, PipelineError, PipelineOptions, Processor, StreamEvent,
    models::{Format, MediaPos, NodeDescriptor, PortKind},
    node::SeekTarget,
    nodes::byte_stream,
    segment::processor_descriptor,
};
use moosicbox_music_api::models::TrackSource;
use moosicbox_music_models::PlaybackQuality;
use switchy_async::sync::watch;

use super::{
    SegmentedError, Timing,
    adts::{AacFormat, AdtsReader, FRAME_SAMPLES},
};
use crate::files::track_stream::{self, TranscodeOptions};

/// How far ahead of an encode (in audio) a segment can be and still wait for
/// it, rather than start an encode of its own.
pub const WAIT_AHEAD: Duration = Duration::from_secs(20);

/// The most encodes of one track and bitrate that run at once.
const MAX_ENCODERS: usize = 4;

/// The most encodes one request starts before it gives up.
const MAX_STARTS_PER_REQUEST: usize = 2;

/// How long a request waits for its frames.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// What every segment of an encoding shares: the frames' format and the
/// track's length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The frames' format.
    pub format: AacFormat,
    /// The encoder's priming and the track's length.
    pub timing: Timing,
    /// The bitrate asked for, in bits per second.
    pub bitrate: u32,
}

/// An encode's progress.
#[derive(Debug, Clone, Copy)]
struct Encoder {
    /// The first frame it keeps.
    keep_from: usize,
    /// The frame it produces next.
    position: usize,
}

impl Encoder {
    /// The first frame it will keep from now on.
    fn next_kept(&self) -> usize {
        self.position.max(self.keep_from)
    }
}

#[derive(Debug, Default)]
struct State {
    /// The header, once the first frame is encoded, or why it couldn't be.
    header: Option<Result<Header, String>>,
    /// Whether encodes started part way through line up with one from the
    /// start.
    seekable: bool,
    /// The frames produced so far.
    frames: Vec<Option<Bytes>>,
    /// The bytes in `frames`.
    bytes: u64,
    /// How many frames the track has, once an encode reached the end.
    end: Option<usize>,
    /// The encodes running, by id.
    encoders: BTreeMap<u64, Encoder>,
    /// How many encodes were started.
    started: u64,
    /// Why the last encode that failed did.
    failure: Option<String>,
}

impl State {
    /// The first frame from `from` that hasn't been produced.
    fn first_missing(&self, from: usize, until: usize) -> usize {
        (from..until)
            .find(|index| self.frames.get(*index).is_none_or(Option::is_none))
            .unwrap_or(until)
    }

    /// Whether none of `range` has been produced.
    fn none_produced(&self, range: Range<usize>) -> bool {
        let end = range.end.min(self.frames.len());
        range.start >= end || self.frames[range.start..end].iter().all(Option::is_none)
    }

    /// Whether a running encode will produce frame `index` soon.
    fn covered(&self, index: usize, ahead: usize) -> bool {
        self.encoders.values().any(|encoder| {
            let next = encoder.next_kept();
            next <= index
                && self.none_produced(next..index)
                && (!self.seekable || index - next <= ahead)
        })
    }
}

/// What a request for frames does next.
enum Step {
    Done(Result<Vec<Bytes>, SegmentedError>),
    Wait,
    Started,
}

/// A track being encoded at one bitrate.
pub struct Encoding {
    source: TrackSource,
    quality: PlaybackQuality,
    state: Mutex<State>,
    changes: watch::Sender<u64>,
}

impl Encoding {
    /// Starts encoding `source` to `quality` (AAC at a bitrate) from its
    /// beginning.
    #[must_use]
    pub fn start(source: TrackSource, quality: PlaybackQuality) -> Arc<Self> {
        let encoding = Arc::new(Self {
            source,
            quality,
            state: Mutex::new(State::default()),
            changes: watch::Sender::new(0),
        });
        let id = register(&mut encoding.lock(), 0, 0);
        encoding.spawn(id);
        encoding
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.changes.send_modify(|version| *version += 1);
    }

    /// How many encodes of the track were started.
    #[must_use]
    pub fn encodes(&self) -> u64 {
        self.lock().started
    }

    /// Whether an encode is running.
    #[must_use]
    pub fn is_encoding(&self) -> bool {
        !self.lock().encoders.is_empty()
    }

    /// Whether the encoding couldn't even start: its header failed.
    #[must_use]
    pub fn failed(&self) -> bool {
        matches!(self.lock().header, Some(Err(_)))
    }

    /// How many bytes the encoding holds in memory.
    #[must_use]
    pub fn memory_size(&self) -> u64 {
        let state = self.lock();
        state.bytes + (state.frames.len() * size_of::<Option<Bytes>>()) as u64
    }

    /// Waits until `check` has an answer, checking again whenever the
    /// encoding changes.
    async fn wait<T>(
        &self,
        mut check: impl FnMut(&State) -> Option<Result<T, SegmentedError>>,
    ) -> Result<T, SegmentedError> {
        let mut changes = self.changes.subscribe();
        let wait = async {
            loop {
                changes.borrow_and_update();
                let answer = check(&self.lock());
                if let Some(answer) = answer {
                    return answer;
                }
                if changes.changed().await.is_err() {
                    return Err(SegmentedError::Encode("the encoding stopped".to_string()));
                }
            }
        };
        switchy_async::time::timeout(REQUEST_TIMEOUT, wait)
            .await
            .unwrap_or_else(|_| Err(timed_out()))
    }

    /// The header, once the first frame is encoded.
    ///
    /// # Errors
    ///
    /// * If the track couldn't be read or encoded
    pub async fn header(&self) -> Result<Header, SegmentedError> {
        self.wait(|state| {
            state
                .header
                .as_ref()
                .map(|header| header.clone().map_err(SegmentedError::Encode))
        })
        .await
    }

    /// How many frames the track has: known from its length up front, or
    /// once the whole track is encoded when its length isn't stated.
    ///
    /// # Errors
    ///
    /// * If the track couldn't be read or encoded
    pub async fn frame_count(&self) -> Result<usize, SegmentedError> {
        if let Some(frames) = self.header().await?.timing.frames() {
            return Ok(frames);
        }
        self.wait(|state| {
            state.end.map(Ok).or_else(|| {
                state
                    .encoders
                    .is_empty()
                    .then(|| Err(encode_failure(state.failure.as_deref())))
            })
        })
        .await
    }

    /// The frames `range`, or from `range.start` to the end of the track when
    /// `to_end` (the last segment, whose end is only exact once encoded).
    /// Frames past the end of the track are left out.
    ///
    /// # Errors
    ///
    /// * [`SegmentedError::NotFound`] if the track ends before `range.start`
    /// * If the track couldn't be read or encoded, or took too long
    pub async fn frames(
        self: &Arc<Self>,
        range: Range<usize>,
        to_end: bool,
    ) -> Result<Vec<Bytes>, SegmentedError> {
        let header = self.header().await?;
        let ahead = usize::try_from(
            WAIT_AHEAD.as_secs() * u64::from(header.format.sample_rate) / u64::from(FRAME_SAMPLES),
        )
        .unwrap_or(usize::MAX);
        let preroll = usize::try_from(header.timing.priming.div_ceil(FRAME_SAMPLES))
            .unwrap_or(usize::MAX)
            + 2;
        let mut starts = 0;
        let mut changes = self.changes.subscribe();
        let wait = async {
            loop {
                changes.borrow_and_update();
                match self.next_step(&range, to_end, ahead, preroll, starts) {
                    Step::Done(result) => return result,
                    Step::Wait => {
                        if changes.changed().await.is_err() {
                            return Err(SegmentedError::Encode("the encoding stopped".to_string()));
                        }
                    }
                    Step::Started => starts += 1,
                }
            }
        };
        switchy_async::time::timeout(REQUEST_TIMEOUT, wait)
            .await
            .unwrap_or_else(|_| Err(timed_out()))
    }

    /// Whether the frames a request wants are there, worth waiting for, or
    /// need an encode of their own (which this starts).
    fn next_step(
        self: &Arc<Self>,
        range: &Range<usize>,
        to_end: bool,
        ahead: usize,
        preroll: usize,
        starts: usize,
    ) -> Step {
        let mut state = self.lock();
        let until = match (to_end, state.end) {
            (_, Some(end)) if to_end => end,
            (true, _) => usize::MAX,
            (false, end) => range.end.min(end.unwrap_or(usize::MAX)),
        };
        let missing = state.first_missing(range.start, until);
        if missing >= until {
            if range.start >= until {
                return Step::Done(Err(SegmentedError::NotFound));
            }
            let frames = state.frames[range.start..until]
                .iter()
                .map(|frame| frame.clone().unwrap_or_default())
                .collect();
            return Step::Done(Ok(frames));
        }
        if state.covered(missing, ahead) {
            return Step::Wait;
        }
        if state.end.is_some_and(|end| missing >= end) {
            return Step::Done(Err(SegmentedError::NotFound));
        }
        if starts >= MAX_STARTS_PER_REQUEST {
            return Step::Done(Err(encode_failure(state.failure.as_deref())));
        }
        if state.encoders.len() >= MAX_ENCODERS {
            return Step::Wait;
        }
        // Start a few frames early so the encoder has settled by the first
        // frame kept (an encode from the start has nothing to settle from)
        let start = if !state.seekable || missing <= preroll {
            0
        } else {
            missing - preroll
        };
        let id = register(&mut state, start, missing);
        drop(state);
        self.spawn(id);
        self.changed();
        Step::Started
    }

    /// Runs registered encode `id` in the background.
    fn spawn(self: &Arc<Self>, id: u64) {
        let Some(start) = self
            .lock()
            .encoders
            .get(&id)
            .map(|encoder| encoder.position)
        else {
            return;
        };
        let mut running = Running {
            encoding: Arc::clone(self),
            id,
            start,
            failure: None,
        };
        switchy_async::runtime::Handle::current().spawn_with_name(
            "files: segmented encode",
            async move {
                if let Err(error) = running.encoding.encode(id, start).await {
                    running.failed(error.to_string());
                }
            },
        );
    }

    /// Encodes from frame `start` until the end of the track, or until it
    /// reaches frames another encode produced.
    async fn encode(&self, id: u64, start: usize) -> Result<(), SegmentedError> {
        let output = track_stream::output_format(self.quality).ok_or_else(|| {
            SegmentedError::Encode(format!("no encoder for {:?}", self.quality.format))
        })?;
        let length = Arc::new(Mutex::new(TrackLength::default()));
        let mut builder = track_stream::decode_pipeline(
            &self.source,
            &TranscodeOptions::default(),
            PipelineOptions {
                start_paused: start > 0,
                ..PipelineOptions::default()
            },
        )?;
        builder.push(LengthProbe {
            length: Arc::clone(&length),
        });
        builder.push_boxed(moosicbox_audio_encoder::pipeline::encoder(&output)?);
        let (sink, stream) = byte_stream(track_stream::DEFAULT_BUFFER);
        let handle = builder.start(sink)?;
        if start > 0 {
            let rate = self
                .header()
                .await
                .ok()
                .and_then(|header| NonZeroU32::new(header.format.sample_rate))
                .ok_or_else(|| SegmentedError::Encode("no sample rate to seek at".to_string()))?;
            let samples = start as u64 * u64::from(FRAME_SAMPLES);
            handle
                .seek_to(SeekTarget::Position(MediaPos::new(samples, rate)))
                .await?;
            handle.resume();
        }
        let mut stream = stream.with_handle(handle);

        let mut reader = AdtsReader::new();
        let mut index = start;
        let mut frames = vec![];
        while let Some(chunk) = stream.next().await {
            reader.push(&chunk?);
            while let Some(frame) = reader.next_frame()? {
                frames.push(frame);
            }
            if frames.is_empty() {
                continue;
            }
            if start == 0 && self.lock().header.is_none() {
                let format = reader.format().ok_or_else(|| {
                    SegmentedError::Encode("a frame without a format".to_string())
                })?;
                let length = *length.lock().unwrap_or_else(PoisonError::into_inner);
                self.set_header(format, &output, length)?;
            }
            let reached = self.store(id, &mut index, std::mem::take(&mut frames));
            self.changed();
            if reached {
                log::debug!(
                    "segmented: an encode of {:?} reached encoded frame {index}",
                    self.source
                );
                return Ok(());
            }
        }
        reader.finish()?;
        let mut state = self.lock();
        if state.end.is_some_and(|end| end != index) {
            log::warn!(
                "segmented: an encode of {:?} ended at frame {index}, another at {:?}",
                self.source,
                state.end
            );
        }
        state.end = Some(index);
        drop(state);
        self.changed();
        Ok(())
    }

    /// Keeps `frames` of encode `id`, the first of which is frame `index`.
    /// Returns whether the encode reached frames already produced, so can stop.
    fn store(&self, id: u64, index: &mut usize, frames: Vec<Bytes>) -> bool {
        let mut state = self.lock();
        let keep_from = state
            .encoders
            .get(&id)
            .map_or(usize::MAX, |encoder| encoder.keep_from);
        let mut reached = false;
        for frame in frames {
            if *index >= keep_from {
                if state.frames.get(*index).is_some_and(Option::is_some) {
                    reached = true;
                    break;
                }
                if state.frames.len() <= *index {
                    state.frames.resize(*index + 1, None);
                }
                state.bytes += frame.len() as u64;
                state.frames[*index] = Some(frame);
            }
            *index += 1;
        }
        if let Some(encoder) = state.encoders.get_mut(&id) {
            encoder.position = *index;
        }
        drop(state);
        reached
    }

    fn set_header(
        &self,
        format: AacFormat,
        output: &moosicbox_audio_pipeline::models::OutputFormat,
        length: TrackLength,
    ) -> Result<(), SegmentedError> {
        let priming = moosicbox_audio_encoder::pipeline::priming_samples(
            output,
            format.sample_rate,
            u16::from(format.channels),
        )?;
        let rate = NonZeroU32::new(format.sample_rate);
        let samples = length
            .duration
            .zip(rate)
            .map(|(duration, rate)| duration.rescale(rate).frames());
        let header = Header {
            format,
            timing: Timing { priming, samples },
            bitrate: self.quality.bitrate.unwrap_or(0).saturating_mul(1_000),
        };
        log::debug!("segmented: {:?} is {header:?}", self.source);
        let mut state = self.lock();
        // Resampling shifts an encode started part way through
        state.seekable = length.decoded_rate == Some(format.sample_rate);
        state.header = Some(Ok(header));
        drop(state);
        Ok(())
    }
}

/// An encode while it runs: when it ends, however it ends (even dropped
/// with the runtime it ran on), it is taken off the encoding's list, so
/// requests waiting for it look again.
struct Running {
    encoding: Arc<Encoding>,
    id: u64,
    start: usize,
    /// Why it failed, if it did.
    failure: Option<String>,
}

impl Running {
    /// Notes why the encode failed, for when it ends.
    fn failed(&mut self, error: String) {
        self.failure = Some(error);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut state = self.encoding.lock();
        state.encoders.remove(&self.id);
        if let Some(error) = self.failure.take() {
            log::error!(
                "segmented: encoding {:?} from frame {} failed: {error}",
                self.encoding.source,
                self.start
            );
            if state.header.is_none() {
                state.header = Some(Err(error.clone()));
            }
            if self.start > 0 {
                // Don't try starting part way through again
                state.seekable = false;
            }
            state.failure = Some(error);
        }
        if state.header.is_none() {
            // Stopped before its first frame (its runtime went away): the
            // encoding can't start, and the next request makes a new one
            state.header = Some(Err("the encode stopped before its first frame".to_string()));
        }
        drop(state);
        self.encoding.changed();
    }
}

/// Registers an encode from frame `start` keeping frames from `keep_from`,
/// before it is spawned, so requests count on it at once.
fn register(state: &mut State, start: usize, keep_from: usize) -> u64 {
    let id = state.started;
    state.started += 1;
    state.encoders.insert(
        id,
        Encoder {
            keep_from,
            position: start,
        },
    );
    id
}

fn timed_out() -> SegmentedError {
    SegmentedError::Encode("timed out waiting for the encode".to_string())
}

fn encode_failure(failure: Option<&str>) -> SegmentedError {
    SegmentedError::Encode(
        failure
            .unwrap_or("the track couldn't be encoded")
            .to_string(),
    )
}

/// What the decoded track says of its length.
#[derive(Debug, Default, Clone, Copy)]
struct TrackLength {
    /// The track's length, when its container states it.
    duration: Option<MediaPos>,
    /// The decoded sample rate.
    decoded_rate: Option<u32>,
}

/// Notes the decoded track's length and sample rate on their way to the
/// encoder.
struct LengthProbe {
    length: Arc<Mutex<TrackLength>>,
}

impl Processor for LengthProbe {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("track_length", PortKind::Pcm, PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated, PipelineError> {
        if let Format::Pcm(spec) = &input.format {
            self.length
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .decoded_rate = Some(spec.sample_rate);
        }
        Ok(Negotiated::accept(input))
    }

    fn on_event(
        &mut self,
        event: &StreamEvent,
        out: &mut Emitter<'_>,
    ) -> Result<(), PipelineError> {
        if let StreamEvent::Track(track) = event {
            self.length
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .duration = track.duration;
        }
        out.emit_event(event.clone())
    }

    fn process(
        &mut self,
        data: moosicbox_audio_pipeline::Data,
        out: &mut Emitter<'_>,
    ) -> Result<(), PipelineError> {
        out.emit(data)
    }
}
