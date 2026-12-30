//! Jobs: a title and a plan at work (architecture V6, V11).
//!
//! The rungs of a job share one decoder. Its frames go through a [`Tee`] to each rung's own
//! pipeline (scaling, encoding, muxing), through a bounded queue. The segmenter asks before
//! each segment who wants it, and that is when rungs come and go. Audio renditions are cheap:
//! each reads the title by itself, on a thread of its own.

use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

use moosicbox_matroska::TrackKind;
use moosicbox_transcode_models::{
    InvalidPlan, LadderPlan, Progress, RenditionId, SegmentTimeline, VideoRung,
};
use moosicbox_video_filters::{
    Threads,
    nodes::{ScaleNode, converters},
};
use moosicbox_video_pipeline::{
    BackendPreference, Chain, CodecRegistry, ConverterRegistry, ErrorKind, PipelineHandle,
    PortKind, Tee, TeeHandle, TeeOptions, TeeOutputId, models::Timestamp, nodes::DecodeNode,
};
use switchy_thread::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread::JoinHandle,
};

use crate::{
    audio::{AudioBackends, Work},
    error::{Error, Result, node_error},
    rung::{RungContext, RungSink},
    segmenter::{Finished, FramePlan, OnSegment, Segmenter},
    sink::{InitSegment, MediaSegment, SegmentSink},
    source::VideoPackets,
    subtitles::{DrawSubtitles, Subtitles},
    title::{Title, TitleVideo, demux},
};

/// Decoded frames queued between decoding and filtering.
const DECODED: usize = 4;
/// Frames queued for each rung. A slow rung holds back the others once its queue is full.
const PER_RUNG: usize = 4;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The codecs jobs work with.
#[derive(Debug, Clone, Default)]
pub struct Backends {
    /// The video decoders and encoders there are.
    pub video: CodecRegistry,
    /// Which decoders to try first.
    pub decoders: BackendPreference,
    /// Which encoders to try first.
    ///
    /// Segments are the same in every run only with the same encoder: a host that keeps them
    /// must notice a change of backend ([`InitSegment::backend`]).
    pub encoders: BackendPreference,
    /// The audio decoders and encoders there are. What is said of video encoders holds here
    /// too.
    pub audio: AudioBackends,
}

/// How a rendition ended.
#[derive(Debug, Clone)]
pub struct RenditionOutcome {
    /// How many segments the sink took.
    pub segments: u64,
    /// Why it ended early, unless it was dropped or the job cancelled.
    pub error: Option<Error>,
}

/// How a job ended.
#[derive(Debug, Clone)]
pub struct JobSummary {
    /// Every rendition that took part.
    pub renditions: BTreeMap<RenditionId, RenditionOutcome>,
    /// Whether the job was cancelled.
    pub cancelled: bool,
}

impl JobSummary {
    /// Whether every rendition was made to the end.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        !self.cancelled && self.renditions.values().all(|x| x.error.is_none())
    }
}

/// Counts what a rendition delivers on the way to the host's sink.
struct Counted {
    sink: Arc<dyn SegmentSink>,
    segments: AtomicU64,
}

impl SegmentSink for Counted {
    fn init(&self, init: InitSegment) -> Result<(), crate::SinkError> {
        self.sink.init(init)
    }

    fn segment(&self, segment: MediaSegment) -> Result<(), crate::SinkError> {
        self.sink.segment(segment)?;
        self.segments.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn progress(&self, progress: Progress) {
        self.sink.progress(progress);
    }
}

impl Counted {
    fn new(sink: &Arc<dyn SegmentSink>) -> Arc<Self> {
        Arc::new(Self {
            sink: Arc::clone(sink),
            segments: AtomicU64::new(0),
        })
    }
}

struct Active {
    output: TeeOutputId,
    pipeline: PipelineHandle,
    counted: Arc<Counted>,
}

enum Change {
    Add(VideoRung),
    Drop(RenditionId),
}

struct State {
    /// The rungs being made.
    active: BTreeMap<RenditionId, Active>,
    /// Rungs dropped, which may still be busy with their last segment.
    leaving: Vec<(RenditionId, Active)>,
    /// What changes at the next segment, in order; `None` once there is no next one.
    changes: Option<Vec<Change>>,
    outcomes: BTreeMap<RenditionId, RenditionOutcome>,
}

/// The rungs of a job.
struct Rungs {
    /// Set to stop reading, which ends the shared pipeline.
    finished: Arc<Finished>,
    /// Set to have every rung give up what it is doing.
    cancelled: Arc<Finished>,
    codecs: Arc<CodecRegistry>,
    preference: BackendPreference,
    converters: Arc<ConverterRegistry>,
    /// The threads a rung filters its frames with.
    threads: Threads,
    subtitles: Option<Subtitles>,
    sink: Arc<dyn SegmentSink>,
    plan: FramePlan,
    video: TitleVideo,
    tee: TeeHandle,
    state: Mutex<State>,
}

impl Rungs {
    /// Lets rungs come and go before `segment` is made. Whether any is left to make it for.
    fn before_segment(&self, segment: u64) -> bool {
        let mut state = lock(&self.state);
        let mut ended = vec![];
        for change in state.changes.as_mut().map_or_else(Vec::new, std::mem::take) {
            match change {
                Change::Add(rung) => {
                    let id = rung.id.clone();
                    match self.start(rung, segment) {
                        Ok(active) => {
                            state.active.insert(id, active);
                        }
                        Err(error) => ended.push(End::failed(id, error)),
                    }
                }
                Change::Drop(id) => {
                    if let Some(active) = state.active.remove(&id) {
                        self.tee.remove(active.output);
                        state.leaving.push((id, active));
                    }
                }
            }
        }
        let failed: Vec<_> = state
            .active
            .iter()
            .filter(|(_, active)| active.pipeline.failure().is_some())
            .map(|(id, _)| id.clone())
            .collect();
        for id in failed {
            if let Some(active) = state.active.remove(&id) {
                self.tee.remove(active.output);
                ended.push(active.end(id));
            }
        }
        let goes_on = !self.cancelled.is_set() && !state.active.is_empty();
        if !goes_on {
            self.close(&mut state, &mut ended);
        }
        drop(state);
        self.record(ended);
        goes_on
    }

    /// Lets nobody join any more, and fails those who were waiting to.
    fn close(&self, state: &mut State, ended: &mut Vec<End>) {
        for change in state.changes.take().unwrap_or_default() {
            if let Change::Add(rung) = change
                && !self.cancelled.is_set()
            {
                ended.push(End::failed(rung.id, Error::Over));
            }
        }
    }

    fn start(&self, rung: VideoRung, first: u64) -> Result<Active> {
        let counted = Counted::new(&self.sink);
        let output = self.tee.add(TeeOptions {
            detach_on_failure: true,
            ..TeeOptions::new(PER_RUNG)
        })?;
        let id = output.id();
        let height = rung.height;
        let sink = RungSink::new(
            rung,
            RungContext {
                codecs: Arc::clone(&self.codecs),
                preference: self.preference.clone(),
                sink: Arc::clone(&counted) as _,
                timeline: self.plan.timeline,
                grid: self.plan.grid(),
                frame_rate: self.plan.output_rate,
                source: self.video.frame,
                first,
                cancelled: Arc::clone(&self.cancelled),
            },
        );
        let mut chain = Chain::from_tee(output).with_converters(Arc::clone(&self.converters));
        chain.push(ScaleNode::to_height(height).with_threads(self.threads));
        if let Some(subtitles) = &self.subtitles {
            // After scaling, so that they are sharp at every size.
            chain.push(DrawSubtitles::new(subtitles.clone(), self.plan.timeline));
        }
        let pipeline = chain.start(sink)?;
        Ok(Active {
            output: id,
            pipeline,
            counted,
        })
    }

    /// Notes how renditions ended and tells the host, which may call back: the state must not
    /// be locked.
    fn record(&self, ended: Vec<End>) {
        for end in &ended {
            tell_end(&*self.sink, end);
        }
        let outcomes = &mut lock(&self.state).outcomes;
        for end in ended {
            // A rung that was dropped and added again has one outcome.
            let outcome = outcomes.entry(end.id).or_insert(RenditionOutcome {
                segments: 0,
                error: None,
            });
            outcome.segments += end.segments;
            outcome.error = end.error.or_else(|| outcome.error.take());
        }
    }

    /// Waits for every rung, once the shared pipeline has ended.
    fn finish(&self) {
        let mut ended = vec![];
        let rungs = {
            let mut state = lock(&self.state);
            self.close(&mut state, &mut ended);
            let mut rungs = std::mem::take(&mut state.leaving);
            rungs.extend(std::mem::take(&mut state.active));
            rungs
        };
        ended.extend(rungs.into_iter().map(|(id, rung)| rung.end(id)));
        self.record(ended);
    }
}

/// How a rendition ended.
struct End {
    id: RenditionId,
    segments: u64,
    error: Option<Error>,
}

impl End {
    const fn failed(id: RenditionId, error: Error) -> Self {
        Self {
            id,
            segments: 0,
            error: Some(error),
        }
    }
}

impl Active {
    /// Waits for the rung's pipeline.
    fn end(&self, id: RenditionId) -> End {
        let pipeline = self.pipeline.blocking();
        // Its sink may be busy still when the pipeline has already failed.
        pipeline.wait_exited();
        End {
            id,
            segments: self.counted.segments.load(Ordering::Relaxed),
            error: match pipeline.finished() {
                Err(error) if !error.is_cancelled() => Some(error.into()),
                _ => None,
            },
        }
    }
}

fn tell_end(sink: &dyn SegmentSink, end: &End) {
    let rendition = end.id.clone();
    sink.progress(match &end.error {
        Some(error) => {
            log::warn!(
                "rendition {rendition} failed after {} segments: {error}",
                end.segments
            );
            Progress::RenditionFailed {
                rendition,
                message: error.to_string(),
            }
        }
        None => Progress::RenditionFinished {
            rendition,
            segments: end.segments,
        },
    });
}

/// A running job. Dropping it cancels it, and waits for it to end.
pub struct Job {
    timeline: SegmentTimeline,
    rungs: Option<Arc<Rungs>>,
    /// How the audio renditions ended; until then, that they have not.
    audio: Arc<Mutex<BTreeMap<RenditionId, RenditionOutcome>>>,
    cancelled: Arc<Finished>,
    threads: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("timeline", &self.timeline)
            .finish_non_exhaustive()
    }
}

impl Job {
    /// Starts making the segments `segments` of `title` as `plan` says, on threads of its own.
    ///
    /// A segment is the same whichever segment the job starts from, as long as the title, the
    /// plan, and the backends are.
    ///
    /// # Errors
    ///
    /// * [`Error::Plan`] if the plan contradicts itself
    /// * [`Error::Timeline`] if the title cannot be cut into segments
    /// * [`Error::NoSuchSegments`] if `segments` is empty or goes past the title's last one
    /// * [`Error::NoAudioTrack`] if an audio rendition is of a track the title does not have
    /// * [`Error::NoSubtitleTrack`] if the subtitles to draw are of a track the title does not
    ///   have, or no PGS or `VobSub` bitmaps
    /// * [`Error::NoVideo`] if the plan has rungs and the title no video
    /// * [`Error::Input`] or [`Error::Container`] if the input cannot be read any more
    /// * [`Error::Video`] if the pipeline cannot be started
    ///
    /// What goes wrong later is in the [`JobSummary`].
    #[allow(clippy::needless_pass_by_value)] // the job keeps it
    pub fn start(
        title: &Title,
        plan: &LadderPlan,
        segments: Range<u64>,
        backends: &Backends,
        sink: Arc<dyn SegmentSink>,
    ) -> Result<Self> {
        plan.validate()?;
        let timeline = title.timeline(plan)?;
        let count = timeline.segment_count();
        if segments.is_empty() || segments.end > count {
            return Err(Error::NoSuchSegments {
                from: segments.start,
                until: segments.end,
                count,
            });
        }
        let audio = plan
            .audio
            .iter()
            .map(|rendition| {
                let number = rendition.track;
                let track = title
                    .track(number)
                    .filter(|x| x.kind == TrackKind::Audio)
                    .ok_or(Error::NoAudioTrack(number))?;
                Ok((rendition.clone(), track.clone(), demux(title.input())?))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut job = Self {
            timeline,
            rungs: None,
            audio: Arc::default(),
            cancelled: Arc::default(),
            threads: vec![],
        };
        if !plan.rungs.is_empty() {
            let (rungs, pipeline) = start_video(
                title,
                plan,
                timeline,
                segments.clone(),
                backends,
                Arc::clone(&sink),
                Arc::clone(&job.cancelled),
            )?;
            job.rungs = Some(Arc::clone(&rungs));
            job.threads.push(switchy_thread::thread::spawn(move || {
                let shared = pipeline.blocking();
                shared.wait_exited();
                if let Err(error) = shared.finished() {
                    // Every rung fails with it, and reports it.
                    log::debug!("the shared video pipeline failed: {error}");
                }
                rungs.finish();
            }));
        }
        for (rendition, track, demuxer) in audio {
            job.start_audio(Work {
                rendition,
                track,
                demuxer,
                timeline,
                segments: segments.clone(),
                backends: backends.audio.clone(),
                sink: Arc::clone(&sink),
                cancelled: Arc::clone(&job.cancelled),
            });
        }
        Ok(job)
    }

    /// Makes an audio rendition on a thread of its own.
    fn start_audio(&mut self, mut work: Work) {
        let id = work.rendition.id.clone();
        let outcomes = Arc::clone(&self.audio);
        let unfinished = node_error(ErrorKind::Internal, "the rendition's thread panicked");
        lock(&outcomes).insert(
            id.clone(),
            RenditionOutcome {
                segments: 0,
                error: Some(unfinished.into()),
            },
        );
        let sink = Arc::clone(&work.sink);
        let counted = Counted::new(&sink);
        work.sink = Arc::clone(&counted) as _;
        self.threads.push(switchy_thread::thread::spawn(move || {
            let error = work.run().err().filter(|error| !error.is_cancelled());
            let end = End {
                id,
                segments: counted.segments.load(Ordering::Relaxed),
                error,
            };
            tell_end(&*sink, &end);
            lock(&outcomes).insert(
                end.id,
                RenditionOutcome {
                    segments: end.segments,
                    error: end.error,
                },
            );
        }));
    }

    /// The segments the title is cut into.
    #[must_use]
    pub const fn timeline(&self) -> &SegmentTimeline {
        &self.timeline
    }

    /// Adds `rung` from the next segment on that has not been started.
    /// [`Progress::RenditionStarted`] says which one it is.
    ///
    /// # Errors
    ///
    /// * [`Error::Plan`] if the rung contradicts itself, or a rendition of its name is being
    ///   made
    /// * [`Error::Over`] if the job makes no video or has started its last segment
    pub fn add_rung(&self, rung: VideoRung) -> Result<()> {
        rung.validate()?;
        let rungs = self.rungs.as_ref().ok_or(Error::Over)?;
        if lock(&self.audio).contains_key(&rung.id) {
            return Err(InvalidPlan::DuplicateId(rung.id).into());
        }
        let mut state = lock(&rungs.state);
        let active = state.active.contains_key(&rung.id);
        let changes = state.changes.as_mut().ok_or(Error::Over)?;
        let exists = changes.iter().fold(active, |exists, change| match change {
            Change::Add(added) => exists || added.id == rung.id,
            Change::Drop(dropped) => exists && *dropped != rung.id,
        });
        if exists {
            return Err(InvalidPlan::DuplicateId(rung.id).into());
        }
        changes.push(Change::Add(rung));
        drop(state);
        Ok(())
    }

    /// Stops making the rung `id` once the segment being made is whole. Once no rung is left,
    /// no video is made any more; audio renditions go on. Whether there is still a segment for the rung to be left out of.
    #[allow(clippy::must_use_candidate)] // the answer rarely matters
    pub fn drop_rung(&self, id: &RenditionId) -> bool {
        self.rungs.as_ref().is_some_and(|rungs| {
            lock(&rungs.state)
                .changes
                .as_mut()
                .map(|changes| changes.push(Change::Drop(id.clone())))
                .is_some()
        })
    }

    /// Asks the job to stop, without waiting for it. Segments that are not whole are not
    /// delivered.
    pub fn cancel(&self) {
        self.cancelled.set();
        if let Some(rungs) = &self.rungs {
            rungs.finished.set();
        }
    }

    /// Waits until the job has ended.
    #[must_use]
    pub fn wait(mut self) -> JobSummary {
        self.join();
        let mut renditions = lock(&self.audio).clone();
        if let Some(rungs) = &self.rungs {
            renditions.extend(lock(&rungs.state).outcomes.clone());
        }
        JobSummary {
            renditions,
            cancelled: self.cancelled.is_set(),
        }
    }

    fn join(&mut self) {
        for thread in self.threads.drain(..) {
            if thread.join().is_err() {
                log::error!("a transcode job's thread panicked");
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !self.threads.is_empty() {
            self.cancel();
            self.join();
        }
    }
}

fn start_video(
    title: &Title,
    plan: &LadderPlan,
    timeline: SegmentTimeline,
    segments: Range<u64>,
    backends: &Backends,
    sink: Arc<dyn SegmentSink>,
    cancelled: Arc<Finished>,
) -> Result<(Arc<Rungs>, PipelineHandle)> {
    let video = title.video().ok_or(Error::NoVideo)?.clone();
    let too_long = || node_error(ErrorKind::Internal, "the title's times do not fit");
    let frames = FramePlan {
        timeline,
        fields: plan.fields,
        source_rate: video.frame_rate,
        output_rate: plan
            .fields
            .output_rate(video.frame_rate)
            .ok_or_else(too_long)?,
        source: video.frame,
    };
    let subtitles = plan
        .subtitles
        .map(|burn_in| {
            title
                .track(burn_in.track)
                .and_then(|track| Subtitles::new(burn_in, track))
                .ok_or(Error::NoSubtitleTrack(burn_in.track))
        })
        .transpose()?;
    let from: Timestamp = frames.window_start(segments.start).ok_or_else(too_long)?;

    let codecs = Arc::new(backends.video.clone());
    let finished = Arc::new(Finished::default());
    let mut source = VideoPackets::new(
        demux(title.input())?,
        video.track,
        video.stream.clone(),
        from,
        Arc::clone(&finished),
    );
    if let Some(subtitles) = &subtitles {
        let start = timeline.start(segments.start).ok_or_else(too_long)?;
        source = source.with_subtitles(subtitles.clone(), start);
    }
    let threads = rung_threads(plan.rungs.len());
    let (tee, outputs) = Tee::new(PortKind::Frames);
    let rungs = Arc::new(Rungs {
        finished: Arc::clone(&finished),
        cancelled,
        codecs: Arc::clone(&codecs),
        preference: backends.encoders.clone(),
        converters: Arc::new(converters(threads)),
        threads,
        subtitles,
        sink,
        plan: frames,
        video,
        tee: outputs,
        state: Mutex::new(State {
            active: BTreeMap::new(),
            leaving: vec![],
            changes: Some(plan.rungs.iter().cloned().map(Change::Add).collect()),
            outcomes: BTreeMap::new(),
        }),
    });
    let on_segment: OnSegment = {
        let rungs = Arc::clone(&rungs);
        Box::new(move |segment| rungs.before_segment(segment))
    };
    let mut chain = Chain::new(source);
    chain.push(DecodeNode::new(codecs, backends.decoders.clone()));
    chain.queue(DECODED);
    chain.push(Segmenter::new(frames, segments, on_segment, finished));
    let pipeline = chain.start(tee)?;
    Ok((rungs, pipeline))
}

/// The threads each of `rungs` rungs converts its frames with, sharing the machine.
fn rung_threads(rungs: usize) -> Threads {
    let share = Threads::available().get() / rungs.max(1);
    Threads::new(NonZeroUsize::new(share).unwrap_or(NonZeroUsize::MIN))
}
