//! Track sequencing for playback sessions (spec/audio-pipeline Phase 9, architecture §9.2).
//!
//! A [`Sequencer`] is the source of a long-lived playback pipeline: it plays a queue of
//! tracks back to back, gaplessly. Each track runs as its own small pipeline (a local file,
//! HTTP ranges, or an in-process transcode for quality playback) ending in a
//! [`PcmFeedSink`]; the sequencer pulls its decoded audio, tags every block with the
//! track, and announces a new [`StreamEvent::Format`] when a track's format differs from
//! the last (the pipeline re-converts for the device). The next track is opened as soon as
//! the current one starts, so its first block is ready the moment the current one ends:
//! no silence is inserted at the boundary. It is opened on a thread of its own: opening a
//! remote track can take seconds (a server resolving a `YouTube` stream with yt-dlp, about
//! 2 to 4 s), and the current track keeps playing meanwhile.
//!
//! With a crossfade, that much more of every track is decoded ahead: its end is known (and
//! held back to be mixed) before it is due, and the opening of the next track is there to
//! mix it into. Audio that comes in too slowly for that shortens the overlap; nothing waits
//! for it, neither a start or seek nor the end of a track.
//!
//! The queue is controlled through a [`SequencerHandle`]. Playing something else, or
//! seeking, is a pipeline seek: the pipeline flushes every queue and the device, and the
//! sequencer reopens the (new) head of the queue at the target time. Reopening is how
//! every seek works, which keeps it uniform across local files, remote tracks (a server
//! time seek), and transcodes that cannot be byte-seeked.

use std::{
    collections::VecDeque,
    num::NonZeroU32,
    sync::{
        Arc as StdArc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use moosicbox_audio_pipeline_models::{
    CostUnit, Epoch, Format, MediaPos, NodeDescriptor, PipelineDescription, PipelineSnapshot,
    PortKind, QueueId, StreamSpec, TrackTag,
};
use switchy_thread::sync::{Arc, Mutex, PoisonError, mpsc};

use crate::{
    Data, Emitter, ErrorKind, FormatInfo, Item, Negotiated, PipelineBuilder, PipelineError,
    PipelineHandle, Pull, Result, SeekTarget, Sink, Source, SourceCaps, StreamEvent, TrackInfo,
    node::pcm_spec,
    queue::{BoundedQueue, Popped},
    rt::SinkClock,
    segment::{sink_descriptor, source_descriptor},
};

/// How long to wait for a track that is still opening before looking at the queue (and the
/// pipeline's commands) again.
const OPEN_POLL: Duration = Duration::from_millis(10);

/// How many of the tracks begun are remembered: those that may still be buffered.
const BEGUN_TRACKS: usize = 16;

/// How many crossfades are remembered: those that may still be buffered.
const MIXED_TAILS: usize = 4;

/// How much of a track's end is played as it is at a time while the track it is to be mixed
/// into isn't there: more than an [`OPEN_POLL`], so the device doesn't run dry.
const TAIL_STEP: Duration = Duration::from_millis(20);

/// How much a feed buffers.
struct FeedSize {
    /// The frames it was started with.
    frames: u64,
    /// What it buffers on top, in microseconds.
    ahead: AtomicU64,
    /// The rate of its audio, once known.
    rate: AtomicU32,
}

impl FeedSize {
    fn new(frames: u64) -> StdArc<Self> {
        StdArc::new(Self {
            frames,
            ahead: AtomicU64::new(0),
            rate: AtomicU32::new(0),
        })
    }

    /// Makes room in `queue` for that much. (Called after either part is set, so whichever
    /// is set last sees both.)
    fn apply(&self, queue: &BoundedQueue) {
        let rate = u64::from(self.rate.load(Ordering::SeqCst));
        let ahead = self.ahead.load(Ordering::SeqCst).saturating_mul(rate) / 1_000_000;
        if ahead > 0 {
            queue.grow(self.frames.saturating_add(ahead));
        }
    }
}

/// The end of a track's pipeline: queues its decoded audio (and format changes) for the
/// sequencer, costed in frames.
pub struct PcmFeedSink {
    queue: StdArc<BoundedQueue>,
    epoch: Epoch,
    ended: StdArc<std::sync::atomic::AtomicBool>,
    size: StdArc<FeedSize>,
}

impl Sink for PcmFeedSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("pcm_feed_sink", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let spec = pcm_spec(input)?;
        self.size.rate.store(spec.sample_rate, Ordering::SeqCst);
        self.size.apply(&self.queue);
        self.queue.push_blocking(
            Epoch::INITIAL,
            Item::Event(StreamEvent::Format(input.clone())),
        )?;
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        match item {
            Item::Data(Data::Pcm(_)) => self.queue.push_blocking(self.epoch, item),
            Item::Event(StreamEvent::Discontinuity { epoch, .. }) => {
                self.epoch = epoch;
                self.queue.flush_before(epoch);
                Ok(())
            }
            Item::Event(StreamEvent::EndOfStream) => {
                self.ended.store(true, std::sync::atomic::Ordering::Release);
                self.queue
                    .push_blocking(self.epoch, Item::Event(StreamEvent::EndOfStream))?;
                self.queue.close();
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

impl Drop for PcmFeedSink {
    fn drop(&mut self) {
        if !self.ended.load(std::sync::atomic::Ordering::Acquire) {
            self.queue.fail(PipelineError::new(
                ErrorKind::Cancelled,
                "the track's pipeline stopped before the end of the track",
            ));
        }
    }
}

/// A running track: its pipeline and the queue of its decoded audio.
pub struct TrackFeed {
    handle: Option<PipelineHandle>,
    queue: StdArc<BoundedQueue>,
    epoch: Epoch,
    ended: StdArc<std::sync::atomic::AtomicBool>,
    /// Added to every block's position (a stream that starts mid-track at 0).
    offset: Duration,
    size: StdArc<FeedSize>,
}

impl TrackFeed {
    /// Starts `builder` (a decode pipeline producing PCM), buffering up to `frames` frames
    /// of its output.
    ///
    /// # Errors
    ///
    /// * If the pipeline cannot start
    pub fn start(builder: PipelineBuilder, frames: u64) -> Result<Self> {
        let queue = StdArc::new(BoundedQueue::new(
            QueueId(u32::MAX - 1),
            CostUnit::Frames,
            frames.max(1),
        ));
        let ended = StdArc::new(std::sync::atomic::AtomicBool::new(false));
        let size = FeedSize::new(frames);
        let handle = builder.start(PcmFeedSink {
            queue: StdArc::clone(&queue),
            epoch: Epoch::INITIAL,
            ended: StdArc::clone(&ended),
            size: StdArc::clone(&size),
        })?;
        Ok(Self {
            handle: Some(handle),
            queue,
            epoch: Epoch::INITIAL,
            ended,
            offset: Duration::ZERO,
            size,
        })
    }

    /// Shifts every block's position by `offset`: for a stream that starts mid-track (a
    /// server time seek) with positions from 0.
    #[must_use]
    pub const fn with_offset(mut self, offset: Duration) -> Self {
        self.offset = offset;
        self
    }

    /// A feed of `items` already decoded (tests, generated audio).
    #[must_use]
    pub fn from_items(items: Vec<Item>) -> Self {
        let queue = StdArc::new(BoundedQueue::new(
            QueueId(u32::MAX - 1),
            CostUnit::Frames,
            u64::MAX,
        ));
        for item in items {
            let _ = queue.push_now(Epoch::INITIAL, item);
        }
        queue.close();
        Self {
            handle: None,
            queue,
            epoch: Epoch::INITIAL,
            ended: StdArc::new(std::sync::atomic::AtomicBool::new(true)),
            offset: Duration::ZERO,
            size: FeedSize::new(u64::MAX),
        }
    }

    /// Buffers `ahead` on top of what the feed was started with.
    fn look_ahead(&self, ahead: Duration) {
        let micros = u64::try_from(ahead.as_micros()).unwrap_or(u64::MAX);
        if self.size.ahead.swap(micros, Ordering::SeqCst) != micros {
            self.size.apply(&self.queue);
        }
    }

    /// The decoded frames buffered, and whether they are the track's last.
    fn buffered(&self) -> (u64, bool) {
        // Read first: everything was queued before the end was noted
        let ended = self.ended.load(Ordering::Acquire);
        let (frames, closed) = self.queue.queued();
        (frames, ended || closed)
    }

    /// Seeks the running track pipeline in place when possible, avoiding a full
    /// reopen/re-probe/server-transcode roundtrip. Returns `false` when the
    /// feed cannot seek in place (for example, offset streams, non-seekable
    /// sources, or already-ended pipelines), in which case the caller reopens.
    fn try_seek(&mut self, time: Duration) -> bool {
        if !self.offset.is_zero() || self.ended.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }
        let Some(handle) = &self.handle else {
            return false;
        };
        let next_epoch = Epoch(self.epoch.0 + 1);
        // Drop stale pre-seek PCM and wake PcmFeedSink if blocked on a full queue
        // so the track pipeline reaches its seek control point immediately.
        self.queue.flush_before(next_epoch);
        if handle.blocking().seek(time).is_ok()
            && !self.ended.load(std::sync::atomic::Ordering::Acquire)
        {
            self.epoch = next_epoch;
            true
        } else {
            false
        }
    }

    fn next(&self) -> Result<Popped> {
        match self.queue.pop_interruptible() {
            Ok(popped) => Ok(popped),
            // The queue only says the track's pipeline stopped; report why it did.
            Err(error) => Err(self
                .handle
                .as_ref()
                .and_then(PipelineHandle::failure)
                .unwrap_or(error)),
        }
    }
}

impl Drop for TrackFeed {
    fn drop(&mut self) {
        // Stops the track's pipeline (a blocked sink wakes on the closed queue).
        self.queue.close();
        if let Some(handle) = self.handle.take() {
            handle.blocking().stop();
        }
    }
}

/// Opens a track from a position: the track's decode pipeline, started there.
pub type TrackOpener = StdArc<dyn Fn(Duration) -> Result<TrackFeed> + Send + Sync>;

/// A track in a sequencer's queue.
#[derive(Clone)]
pub struct SequencedTrack {
    /// The tag every block of the track carries (and the device reports).
    pub tag: TrackTag,
    /// Where the track starts playing.
    pub start: Duration,
    /// How to open it.
    pub open: TrackOpener,
    /// Whether the track before it may crossfade into it (`false` keeps the boundary
    /// gapless, as on a continuous album).
    pub crossfade_into: bool,
}

impl std::fmt::Debug for SequencedTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SequencedTrack")
            .field("tag", &self.tag)
            .field("start", &self.start)
            .finish_non_exhaustive()
    }
}

/// Tracks begun that were taken out of the queue, not yet taken back by the sequencer.
#[derive(Debug, Clone, Copy)]
struct Cut {
    /// The last track that stays.
    after: TrackTag,
    serial: u64,
    /// The device was already playing a track that was taken out.
    late: bool,
}

#[derive(Default)]
struct Control {
    /// The tracks not begun yet (the head may be open already).
    queue: VecDeque<SequencedTrack>,
    /// The tracks begun, up to the one being decoded: the device may still be playing an
    /// earlier one.
    begun: VecDeque<SequencedTrack>,
    /// The queue was replaced: the next seek plays its head instead of seeking the
    /// current track.
    replaced: bool,
    /// The track the next seek is in, if not the one being decoded.
    seek_in: Option<TrackTag>,
    cut: Option<Cut>,
    /// The number of cuts made so far.
    cuts: u64,
    /// The sequencer ran out of tracks and ended the stream.
    ended: bool,
    /// How long consecutive tracks overlap (zero: gapless).
    crossfade: Duration,
    /// The currently active track's inner decode pipeline, for live inspection.
    active_feed: Option<PipelineHandle>,
    /// What the sequencer may be waiting on.
    active_queue: Option<StdArc<BoundedQueue>>,
    /// The devices playing the stream.
    clocks: Vec<SinkClock>,
}

impl Control {
    /// Takes back what was begun after the first `keep` tracks begun: the devices stop
    /// before it at once, and the sequencer retracts it from the stream.
    fn cut_begun(&mut self, keep: usize) {
        let Some(last) = keep.checked_sub(1).and_then(|last| self.begun.get(last)) else {
            return;
        };
        if self.begun.len() <= keep {
            return;
        }
        let after = last.tag;
        self.begun.truncate(keep);
        self.cuts += 1;
        let serial = self.cuts;
        for clock in &self.clocks {
            clock.hold_after(after, serial);
        }
        let late = self
            .clocks
            .first()
            .and_then(|clock| clock.stats().track)
            .is_some_and(|playing| playing > after);
        self.cut = Some(self.cut.map_or(
            Cut {
                after,
                serial,
                late,
            },
            |pending| Cut {
                after: pending.after.min(after),
                serial,
                late: pending.late || late,
            },
        ));
    }

    /// A seek starts: goes back to the track it is in, queueing those begun after it again.
    fn rewind(&mut self) {
        let Some(to) = self.seek_in.take().filter(|_| !self.replaced) else {
            return;
        };
        let Some(index) = self.begun.iter().position(|track| track.tag == to) else {
            return;
        };
        for track in self.begun.iter().skip(index + 1).rev() {
            self.queue.push_front(track.clone());
        }
        self.cut_begun(index + 1);
    }

    /// Tells the sinks whether more follows the last track begun, so that one playing out
    /// the end of the stream goes on instead.
    fn announce_more(&self) {
        let continued = self
            .begun
            .back()
            .filter(|_| !self.queue.is_empty())
            .map(|track| track.tag);
        for clock in &self.clocks {
            clock.set_continued(continued);
        }
    }

    /// Makes the sequencer look at the queue again, if it waits for the current track.
    fn wake(&self) {
        if let Some(queue) = &self.active_queue {
            queue.interrupt_consumer();
        }
    }

    /// The head of the queue begins.
    fn begin(&mut self) -> Option<SequencedTrack> {
        // Taking from the queue puts a replacement into effect.
        if std::mem::take(&mut self.replaced) {
            self.begun.clear();
        }
        let track = self.queue.pop_front();
        self.ended = track.is_none();
        if let Some(track) = &track {
            self.begun.push_back(track.clone());
            if self.begun.len() > BEGUN_TRACKS {
                self.begun.pop_front();
            }
        }
        track
    }
}

/// What [`SequencerHandle::set_upcoming`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpcomingChange {
    /// The track they were to follow is neither queued nor playing: nothing changed.
    NotPlaying,
    /// The tracks follow.
    Applied {
        /// The stream had ended already: it goes on after
        /// [`PipelineHandle::continue_stream`].
        resume: bool,
    },
}

/// Controls a [`Sequencer`]'s queue from outside the pipeline.
#[derive(Clone, Default)]
pub struct SequencerHandle {
    control: Arc<Mutex<Control>>,
}

impl SequencerHandle {
    /// Replaces everything queued (including the track playing) with `tracks`. The change
    /// is heard at the next pipeline seek (which a session issues right after).
    pub fn replace(&self, tracks: impl IntoIterator<Item = SequencedTrack>) {
        let mut control = self.lock();
        control.queue = tracks.into_iter().collect();
        control.replaced = true;
        // An earlier edit may have said that more follows the track playing
        for clock in &control.clocks {
            clock.set_continued(None);
        }
        control.wake();
    }

    /// Queues `tracks` after the ones already queued (heard without a seek, unless the
    /// stream has ended).
    pub fn append(&self, tracks: impl IntoIterator<Item = SequencedTrack>) {
        self.lock().queue.extend(tracks);
    }

    /// The devices playing the stream, which [`SequencerHandle::set_upcoming`] keeps from
    /// playing what is buffered of tracks it takes out.
    pub fn set_clocks(&self, clocks: impl IntoIterator<Item = SinkClock>) {
        self.lock().clocks = clocks.into_iter().collect();
    }

    /// Makes `tracks` the ones that follow `after`, the track being heard, without a break
    /// in it.
    ///
    /// Tags must rise along the queue: a track that stays in its place directly behind
    /// `after` keeps its tag (and what is buffered of it); every other one gets a tag
    /// higher than any before.
    ///
    /// Decoded audio runs ahead of what is heard, so near the end of `after` the device
    /// already has the start of the old next track. None of it is played after this
    /// returns: the devices stop before it at once, the sequencer retracts it
    /// ([`StreamEvent::Retract`]), and the new next track takes its place, gaplessly unless
    /// `after` ends before the new track is there. If the old next track was already being
    /// heard, it is cut and the new one starts. If `after` was mixed into the old next
    /// track (a crossfade not heard yet), its end is put back.
    #[must_use]
    pub fn set_upcoming(
        &self,
        after: TrackTag,
        tracks: impl IntoIterator<Item = SequencedTrack>,
    ) -> UpcomingChange {
        let mut tracks: VecDeque<_> = tracks.into_iter().collect();
        let mut control = self.lock();
        if let Some(index) = control.queue.iter().position(|track| track.tag == after) {
            // Not begun yet: nothing after it is, either.
            control.queue.truncate(index + 1);
            control.queue.append(&mut tracks);
            return UpcomingChange::Applied { resume: false };
        }
        let index = control.begun.iter().position(|track| track.tag == after);
        let Some(index) = index.filter(|_| !control.replaced) else {
            return UpcomingChange::NotPlaying;
        };
        control.begun.drain(..index);
        let kept = control
            .begun
            .iter()
            .skip(1)
            .zip(&tracks)
            .take_while(|(begun, track)| begun.tag == track.tag)
            .count();
        control.cut_begun(1 + kept);
        control.queue = tracks.split_off(kept);
        control.announce_more();
        let resume = control.ended && (control.cut.is_some() || !control.queue.is_empty());
        if resume {
            control.ended = false;
        }
        control.wake();
        drop(control);
        UpcomingChange::Applied { resume }
    }

    /// Makes the next seek one in `track`, the track being heard, though near its end a
    /// later one is being decoded already. The tracks after it are played again.
    pub fn seek_next_in(&self, track: TrackTag) {
        self.lock().seek_in = Some(track);
    }

    /// Overlaps consecutive tracks by `duration` with an equal-power crossfade (zero for
    /// gapless). Takes effect from the next track boundary.
    pub fn set_crossfade(&self, duration: Duration) {
        self.lock().crossfade = duration;
    }

    /// How long consecutive tracks overlap.
    #[must_use]
    pub fn crossfade(&self) -> Duration {
        self.lock().crossfade
    }

    /// Tags of the tracks queued and not begun yet, in order.
    #[must_use]
    pub fn queued(&self) -> Vec<TrackTag> {
        self.lock().queue.iter().map(|track| track.tag).collect()
    }

    /// Live description and snapshot of the currently playing track's inner pipeline
    /// (source, demuxer, decoder, optional transcode), when a track is open.
    #[must_use]
    pub fn active_feed_detail(&self) -> Option<(PipelineDescription, PipelineSnapshot)> {
        let handle = self.lock().active_feed.clone()?;
        Some((handle.describe(), handle.snapshot()))
    }

    fn set_active_feed(&self, feed: Option<&TrackFeed>) {
        let mut control = self.lock();
        control.active_feed = feed.and_then(|feed| feed.handle.clone());
        control.active_queue = feed.map(|feed| StdArc::clone(&feed.queue));
    }

    fn lock(&self) -> switchy_thread::sync::MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Active {
    track: SequencedTrack,
    feed: TrackFeed,
    /// The format the track's audio is in, once announced by its feed.
    format: Option<FormatInfo>,
    /// Items taken from the feed but not processed yet.
    pending: VecDeque<Item>,
}

impl Active {
    const fn new(track: SequencedTrack, feed: TrackFeed) -> Self {
        Self {
            track,
            feed,
            format: None,
            pending: VecDeque::new(),
        }
    }

    fn next_item(&mut self) -> Result<Popped> {
        match self.pending.pop_front() {
            Some(item) => Ok(Popped::Item(self.feed.epoch, item)),
            None => self.feed.next(),
        }
    }

    /// The decoded frames not taken yet, and whether they are the track's last.
    fn buffered(&self) -> (usize, bool) {
        let pending: u64 = self
            .pending
            .iter()
            .map(|item| match item {
                Item::Data(data) => data_frames(data),
                Item::Event(_) => 0,
            })
            .sum();
        let (frames, last) = self.feed.buffered();
        let frames = usize::try_from(frames.saturating_add(pending)).unwrap_or(usize::MAX);
        (frames, last)
    }

    /// How many frames the track still has, once that is known (it is decoded to its end).
    fn remaining(&self) -> Option<usize> {
        let (frames, last) = self.buffered();
        last.then_some(frames)
    }

    /// A block of this track as the sequencer emits it: tagged, in track time.
    fn prepare(&self, mut block: crate::AudioBlock) -> crate::AudioBlock {
        block.set_track(self.track.tag);
        if !self.feed.offset.is_zero() {
            let pts = block.pts();
            let shift = MediaPos::from_duration(self.feed.offset, pts.rate());
            block.set_pts(pts.advance(shift.frames()));
        }
        block
    }
}

/// The track opened ahead of the one playing: still opening on its own thread, or open.
enum Ahead {
    Opening {
        track: SequencedTrack,
        opened: mpsc::Receiver<Result<TrackFeed>>,
        /// It was due already: a failure to open it is final.
        due: bool,
    },
    Open(Active),
}

/// How far a track opened ahead is.
enum Opened {
    Open(Active),
    Opening(Ahead),
    /// It failed to open ahead: to be opened again now it is due.
    Again(SequencedTrack),
    Failed(PipelineError),
}

impl Ahead {
    /// Opens `track` from its start on a thread of its own (inline if no thread can be
    /// started), buffering `ahead` more than usual. `due`: nothing plays before it any more.
    fn open(track: SequencedTrack, due: bool, ahead: Duration) -> Self {
        let (sender, opened) = mpsc::sync_channel(1);
        let open = StdArc::clone(&track.open);
        let start = track.start;
        let spawned = switchy_thread::thread::Builder::new()
            .name(format!("sequencer: open track {} ahead", track.tag.0))
            .spawn(move || {
                // Dropped with the sequencer's interest in it: the feed stops.
                let _ = sender.send(open(start).inspect(|feed| feed.look_ahead(ahead)));
            });
        match spawned {
            Ok(_) => Self::Opening { track, opened, due },
            Err(_) => match Sequencer::open(track.clone(), start, ahead) {
                Ok(active) => Self::Open(active),
                Err(error) => {
                    let (sender, opened) = mpsc::sync_channel(1);
                    let _ = sender.send(Err(error));
                    Self::Opening { track, opened, due }
                }
            },
        }
    }

    /// The track opened ahead.
    const fn track(&self) -> &SequencedTrack {
        match self {
            Self::Opening { track, .. } | Self::Open(Active { track, .. }) => track,
        }
    }

    /// Waits a moment for the track to open.
    fn wait(self) -> Opened {
        let (track, opened, due) = match self {
            Self::Open(active) => return Opened::Open(active),
            Self::Opening { track, opened, due } => (track, opened, due),
        };
        let error = match opened.recv_timeout(OPEN_POLL) {
            Ok(Ok(feed)) => return Opened::Open(Active::new(track, feed)),
            Ok(Err(error)) => error,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Opened::Opening(Self::Opening { track, opened, due });
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => PipelineError::new(
                ErrorKind::Internal,
                "the thread opening the track stopped before it was open",
            ),
        };
        if due {
            Opened::Failed(error)
        } else {
            Opened::Again(track)
        }
    }
}

/// What follows the track that ended.
enum Upcoming {
    Track(Active),
    /// Not open yet, or the queue is being changed.
    Waiting,
    Nothing,
}

/// The end of a track, unmixed, that was mixed into the start of the next.
struct MixedTail {
    /// The track it was mixed into.
    into: TrackTag,
    tail: crate::AudioBlock,
}

/// Plays a queue of tracks back to back; see the module docs.
pub struct Sequencer {
    handle: SequencerHandle,
    /// The format announced downstream, initially the device's.
    announced: FormatInfo,
    current: Option<Active>,
    next: Option<Ahead>,
    feed_frames: u64,
    /// Output in order (data and the events between it).
    ready: VecDeque<Item>,
    /// The current track's last blocks, held back by the crossfade duration so the end
    /// can be mixed into the next track.
    held: VecDeque<crate::AudioBlock>,
    held_frames: usize,
    /// The track of the held blocks has ended: they go out before (or mixed into) the
    /// next.
    tail_due: bool,
    /// The tails mixed lately, to put one back if the track it was mixed into is taken
    /// out of the queue before it is heard.
    mixed: VecDeque<MixedTail>,
}

impl Sequencer {
    /// A sequencer announcing `idle` (normally the device's format) until it has a track,
    /// and its handle.
    #[must_use]
    pub fn new(idle: StreamSpec) -> (Self, SequencerHandle) {
        let handle = SequencerHandle::default();
        (
            Self {
                handle: handle.clone(),
                announced: FormatInfo::new(Format::Pcm(idle)),
                current: None,
                next: None,
                feed_frames: 0,
                ready: VecDeque::new(),
                held: VecDeque::new(),
                held_frames: 0,
                tail_due: false,
                mixed: VecDeque::new(),
            },
            handle,
        )
    }

    fn open(track: SequencedTrack, from: Duration, ahead: Duration) -> Result<Active> {
        let feed = (track.open)(from)?;
        feed.look_ahead(ahead);
        Ok(Active::new(track, feed))
    }

    fn set_current(&mut self, active: Option<Active>) {
        self.handle
            .set_active_feed(active.as_ref().map(|active| &active.feed));
        self.current = active;
    }

    /// Takes back what was produced of tracks taken out of the queue.
    fn apply_cut(&mut self) {
        let Some(cut) = self.handle.lock().cut.take() else {
            return;
        };
        let after = cut.after;
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.track.tag > after)
        {
            self.set_current(None);
        }
        self.held.retain(|block| block.track() <= after);
        // The formats stay, so downstream always knows the format announced.
        self.ready.retain(|item| match item {
            Item::Data(Data::Pcm(block)) => block.track() <= after,
            Item::Event(StreamEvent::Track(track)) => track.tag <= after,
            _ => true,
        });
        self.ready.push_back(Item::Event(StreamEvent::Retract {
            after,
            serial: cut.serial,
        }));
        // A track that stays was mixed into one that doesn't: its end is still to come.
        let split = self.mixed.iter().position(|mixed| mixed.into > after);
        if let Some(mixed) = split.and_then(|index| self.mixed.drain(index..).next())
            && !cut.late
            && mixed.tail.track() <= after
        {
            self.held.push_back(mixed.tail);
            self.tail_due = true;
        }
        self.held_frames = self.held.iter().map(crate::AudioBlock::frames).sum();
        self.tail_due &= !self.held.is_empty();
    }

    /// Opens the head of the queue, so it is ready when the current track ends (gapless).
    #[allow(clippy::significant_drop_tightening)]
    fn open_ahead(&mut self) {
        let due = self.current.is_none();
        let head = {
            let control = self.handle.lock();
            if control.replaced && !due {
                // The seek to come opens it where it is to start.
                return;
            }
            let head = control.queue.front();
            if head.map(|track| track.tag) == self.next.as_ref().map(|next| next.track().tag) {
                return;
            }
            head.cloned()
        };
        // One opened before the queue changed is of no use any more.
        self.next = None;
        let ahead = self.handle.crossfade();
        self.next = head.map(|track| Ahead::open(track, due, ahead));
    }

    /// The head of the queue, once it is open: it begins.
    // Whether nothing follows is decided and noted in one step.
    #[allow(clippy::significant_drop_tightening)]
    fn upcoming(&mut self) -> Result<Upcoming> {
        self.open_ahead();
        let Some(next) = self.next.take() else {
            let mut control = self.handle.lock();
            if control.cut.is_some() || !control.queue.is_empty() {
                return Ok(Upcoming::Waiting);
            }
            control.begin();
            return Ok(Upcoming::Nothing);
        };
        let tag = next.track().tag;
        let opened = next.wait();
        // The queue may have changed while waiting: a track no longer next doesn't begin
        // (or fail playback).
        let mut control = self.handle.lock();
        let is_next =
            control.cut.is_none() && control.queue.front().is_some_and(|head| head.tag == tag);
        if is_next && matches!(opened, Opened::Open(_)) {
            control.begin();
        }
        drop(control);
        match opened {
            Opened::Open(active) if is_next => return Ok(Upcoming::Track(active)),
            Opened::Open(active) => self.next = Some(Ahead::Open(active)),
            Opened::Opening(ahead) => self.next = Some(ahead),
            Opened::Again(track) if is_next => {
                self.next = Some(Ahead::open(track, true, self.handle.crossfade()));
            }
            Opened::Failed(error) if is_next => return Err(error),
            Opened::Again(_) | Opened::Failed(_) => {}
        }
        Ok(Upcoming::Waiting)
    }

    /// Queues `format` for output if it differs from the last announced.
    fn announce(&mut self, format: &FormatInfo) {
        if format.format != self.announced.format {
            self.announced = format.clone();
            self.ready
                .push_back(Item::Event(StreamEvent::Format(format.clone())));
        }
    }

    /// The crossfade length in frames at `rate`.
    fn crossfade_frames(&self, rate: u32) -> usize {
        let duration = self.handle.crossfade();
        usize::try_from(duration.as_micros() * u128::from(rate) / 1_000_000).unwrap_or(0)
    }

    /// Queues `block` for output, holding back the last crossfade length of the track.
    ///
    /// `remaining` is how many frames follow it in the track, if that is known: near the
    /// end it is, as tracks are decoded that far ahead ([`TrackFeed::look_ahead`]). Until
    /// then nothing is held back, so a start or seek is heard at once.
    fn hold(&mut self, block: crate::AudioBlock, remaining: Option<usize>) {
        let keep = self.crossfade_frames(block.spec().sample_rate);
        let remaining = remaining.unwrap_or(usize::MAX);
        self.held_frames += block.frames();
        self.held.push_back(block);
        while let Some(front) = self.held.front()
            && (self.held_frames - front.frames()).saturating_add(remaining) >= keep
        {
            self.held_frames -= front.frames();
            if let Some(block) = self.held.pop_front() {
                self.ready.push_back(Item::Data(Data::Pcm(block)));
            }
        }
    }

    /// Queues every held block for output.
    fn release(&mut self) {
        self.tail_due = false;
        self.held_frames = 0;
        while let Some(block) = self.held.pop_front() {
            self.ready.push_back(Item::Data(Data::Pcm(block)));
        }
    }

    /// Queues a [`TAIL_STEP`] of the held tail for output as it is: the track to mix it into
    /// isn't there yet. The rest is mixed once it is.
    fn release_step(&mut self) {
        let mut frames = 0;
        while let Some(front) = self.held.front()
            && MediaPos::new(
                frames,
                NonZeroU32::new(front.spec().sample_rate).unwrap_or(NonZeroU32::MIN),
            )
            .as_duration()
                < TAIL_STEP
            && let Some(block) = self.held.pop_front()
        {
            frames += block.frames() as u64;
            self.held_frames -= block.frames();
            self.ready.push_back(Item::Data(Data::Pcm(block)));
        }
        self.tail_due &= !self.held.is_empty();
    }

    /// Mixes the held tail into `opening` (the incoming track's first blocks, `collected`
    /// frames, with `remaining` after them if known) with an equal-power crossfade, and
    /// queues the result as the incoming track.
    fn mix_into(
        &mut self,
        pool: &crate::BlockPool,
        tag: TrackTag,
        opening: Vec<crate::AudioBlock>,
        collected: usize,
        remaining: Option<usize>,
    ) {
        // The outgoing tail, flattened: its first part plays alone if the incoming track is
        // shorter than the overlap.
        let channels = self.held.front().map_or(1, crate::AudioBlock::channels);
        let total = self.held_frames;
        let mut tail = vec![Vec::with_capacity(total); channels];
        for block in &self.held {
            for (channel, plane) in block.planes().enumerate() {
                tail[channel].extend_from_slice(plane);
            }
        }
        let overlap = total.min(collected);
        let alone = total - overlap;
        if alone > 0
            && let Some(first) = self.held.front()
        {
            let mut block = pool.block(*first.spec(), alone, first.pts());
            block.set_track(first.track());
            for (channel, plane) in block.planes_mut().enumerate() {
                plane.copy_from_slice(&tail[channel][..alone]);
            }
            self.ready.push_back(Item::Data(Data::Pcm(block)));
        }
        if let Some(first) = self.held.front() {
            let start = first.pts().advance(alone as u64);
            let mut block = pool.block(*first.spec(), overlap, start);
            block.set_track(first.track());
            for (channel, plane) in block.planes_mut().enumerate() {
                plane.copy_from_slice(&tail[channel][alone..]);
            }
            if self.mixed.len() == MIXED_TAILS {
                self.mixed.pop_front();
            }
            self.mixed.push_back(MixedTail {
                into: tag,
                tail: block,
            });
        }
        self.held.clear();
        self.held_frames = 0;
        self.tail_due = false;

        // The overlap, an equal-power mix, belongs to the incoming track.
        self.ready
            .push_back(Item::Event(StreamEvent::Track(TrackInfo {
                tag,
                duration: None,
            })));
        let mut index = 0;
        #[allow(clippy::cast_precision_loss)]
        let span = overlap as f32;
        let mut rest = collected;
        for mut block in opening {
            rest -= block.frames();
            for frame in 0..block.frames() {
                if index >= overlap {
                    break;
                }
                #[allow(clippy::cast_precision_loss)]
                let angle = (index as f32 + 0.5) / span * std::f32::consts::FRAC_PI_2;
                let (fade_out, fade_in) = (angle.cos(), angle.sin());
                for (channel, outgoing) in tail.iter().enumerate() {
                    let sample = &mut block.plane_mut(channel)[frame];
                    *sample = outgoing[alone + index].mul_add(fade_out, *sample * fade_in);
                }
                index += 1;
            }
            self.hold(block, remaining.map(|remaining| remaining + rest));
        }
    }

    /// The track after the one that ended has begun: mixes the held tail into its start if
    /// they crossfade, or queues it for output before it. `false` if enough of the track
    /// isn't there yet, or the queue changed (to be tried again).
    fn join(&mut self, pool: &crate::BlockPool) -> Result<bool> {
        let Some(incoming) = self
            .current
            .as_mut()
            .filter(|incoming| incoming.track.crossfade_into)
        else {
            self.release();
            return Ok(true);
        };
        // Waiting for more of it than a moment would let the device run dry: the tail plays on
        // meanwhile.
        let wanted = self.held_frames;
        let is_there = |incoming: &Active| {
            let (frames, last) = incoming.buffered();
            last || frames >= wanted
        };
        if !is_there(incoming) {
            switchy_thread::thread::sleep(OPEN_POLL);
            if !is_there(incoming) {
                self.release_step();
                return Ok(false);
            }
        }
        // The incoming track's opening, up to the length of the held tail.
        let mut format = None;
        let mut opening = vec![];
        let mut collected = 0;
        let mut ended = false;
        let mut interrupted = false;
        while collected < self.held_frames {
            match incoming.next_item()? {
                Popped::Item(_, Item::Event(StreamEvent::Format(info))) => format = Some(info),
                Popped::Item(_, Item::Data(Data::Pcm(block))) => {
                    // Raw: prepared only if mixed (otherwise processed again as usual).
                    collected += block.frames();
                    opening.push(block);
                }
                Popped::Item(_, Item::Event(StreamEvent::EndOfStream)) | Popped::End => {
                    ended = true;
                    break;
                }
                Popped::Item(..) => {}
                Popped::Interrupted => {
                    interrupted = true;
                    break;
                }
            }
        }
        let same_format = format
            .as_ref()
            .is_some_and(|format| format.format == self.announced.format)
            && opening.iter().all(|block| {
                self.held
                    .front()
                    .is_some_and(|held| block.spec() == held.spec())
            });
        if interrupted || !same_format || opening.is_empty() {
            // Different formats do not mix: play the boundary gaplessly instead (the
            // incoming track's opening is processed as usual after the tail).
            incoming
                .pending
                .extend(format.map(|f| Item::Event(StreamEvent::Format(f))));
            incoming.pending.extend(
                opening
                    .into_iter()
                    .map(|block| Item::Data(Data::Pcm(block))),
            );
            if ended {
                incoming
                    .pending
                    .push_back(Item::Event(StreamEvent::EndOfStream));
            }
            if !interrupted {
                self.release();
            }
            return Ok(!interrupted);
        }
        incoming.format = format;
        let tag = incoming.track.tag;
        let remaining = if ended { Some(0) } else { incoming.remaining() };
        let opening: Vec<_> = opening
            .into_iter()
            .map(|block| incoming.prepare(block))
            .collect();

        self.mix_into(pool, tag, opening, collected, remaining);
        if ended {
            // The incoming track was shorter than the overlap; it has ended too.
            self.set_current(None);
            self.tail_due = !self.held.is_empty();
        }
        Ok(true)
    }

    /// Whether the head of the queue takes the held tail into its start.
    fn next_crossfades(&self) -> bool {
        self.handle
            .lock()
            .queue
            .front()
            .is_some_and(|head| head.crossfade_into)
    }

    /// The current track, reopened for a seek or begun by one, from `time`.
    fn reopen(&mut self, track: SequencedTrack, time: Duration) -> Result<()> {
        self.set_current(None);
        let ahead = self.handle.crossfade();
        self.set_current(Some(Self::open(track, time, ahead)?));
        Ok(())
    }
}

impl Drop for Sequencer {
    fn drop(&mut self) {
        self.handle.set_active_feed(None);
    }
}

const fn data_frames(data: &Data) -> u64 {
    match data {
        Data::Pcm(block) => block.frames() as u64,
        _ => 0,
    }
}

impl Source for Sequencer {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("sequencer", PortKind::Pcm)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        Ok(self.announced.clone())
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        loop {
            self.apply_cut();
            if let Some(item) = self.ready.pop_front() {
                match item {
                    Item::Data(data) => {
                        self.feed_frames += data_frames(&data);
                        out.emit(data)?;
                    }
                    Item::Event(event) => out.emit_event(event)?,
                }
                return Ok(Pull::More);
            }
            if self.current.is_none() {
                if !self.held.is_empty() && !self.next_crossfades() {
                    self.release();
                    continue;
                }
                match self.upcoming()? {
                    Upcoming::Track(active) => self.set_current(Some(active)),
                    // The pipeline handles its commands before the next look.
                    Upcoming::Waiting => {
                        self.release_step();
                        return Ok(Pull::More);
                    }
                    Upcoming::Nothing if self.held.is_empty() => return Ok(Pull::End),
                    Upcoming::Nothing => self.release(),
                }
                continue;
            }
            self.open_ahead();
            if self.tail_due {
                // The last track ended in a crossfade into this one.
                if !self.join(out.pool())? {
                    return Ok(Pull::More);
                }
                continue;
            }
            let ahead = self.handle.crossfade();
            let Some(current) = &mut self.current else {
                continue;
            };
            current.feed.look_ahead(ahead);
            match current.next_item()? {
                Popped::Interrupted => return Ok(Pull::More),
                Popped::Item(_, Item::Event(StreamEvent::Format(format))) => {
                    let starts = current.format.is_none();
                    current.format = Some(format.clone());
                    let tag = current.track.tag;
                    // Audio before a format change (or a new track) goes first.
                    self.release();
                    if starts {
                        // A new track starts with the next data.
                        self.ready
                            .push_back(Item::Event(StreamEvent::Track(TrackInfo {
                                tag,
                                duration: None,
                            })));
                    }
                    self.announce(&format);
                }
                Popped::Item(_, Item::Data(Data::Pcm(block))) => {
                    let block = current.prepare(block);
                    let remaining = current.remaining();
                    self.hold(block, remaining);
                }
                Popped::Item(_, Item::Event(StreamEvent::EndOfStream)) | Popped::End => {
                    // The track ended: on to the next, in the same stream (gapless, or
                    // crossfaded).
                    self.set_current(None);
                    self.tail_due = !self.held.is_empty();
                }
                Popped::Item(..) => {}
            }
        }
    }

    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos> {
        let SeekTarget::Time(time) = to else {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                "a sequencer seeks by time",
            ));
        };
        self.handle.lock().rewind();
        self.apply_cut();
        // What was buffered for output is from before the seek (format changes stay, so
        // downstream always knows the format announced, and so do retractions, which a held
        // device waits for).
        self.held.clear();
        self.held_frames = 0;
        self.tail_due = false;
        self.mixed.clear();
        self.ready.retain(|item| {
            matches!(
                item,
                Item::Event(StreamEvent::Format(_) | StreamEvent::Retract { .. })
            )
        });
        let begins = {
            let mut control = self.handle.lock();
            if control.replaced {
                // Play the new queue's head from `time`.
                control.begin().map(|track| (track, true))
            } else if let Some(track) = control.begun.back().cloned() {
                // Also after the track ended, with the next not begun.
                control.ended = false;
                Some((track, false))
            } else {
                control.begin().map(|track| (track, true))
            }
        };
        match begins {
            Some((track, true)) => {
                self.next = None;
                self.reopen(track, time)?;
            }
            Some((track, false)) => {
                let seeked = self
                    .current
                    .as_mut()
                    .filter(|current| current.track.tag == track.tag)
                    .is_some_and(|current| {
                        let seeked = current.feed.try_seek(time);
                        if seeked {
                            current.pending.clear();
                        }
                        seeked
                    });
                if !seeked {
                    // Reopen the current track at `time` (the following one stays ready).
                    self.reopen(track, time)?;
                }
            }
            None => {
                self.set_current(None);
                self.next = None;
            }
        }
        let rate = match &self.announced.format {
            Format::Pcm(spec) => NonZeroU32::new(spec.sample_rate).unwrap_or(NonZeroU32::MIN),
            _ => NonZeroU32::MIN,
        };
        Ok(MediaPos::from_duration(time, rate))
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: true,
            duration: None,
            byte_len: None,
            live: true,
        }
    }
}

/// A source that starts at a time: it seeks right after starting, before anything is
/// decoded (a track opened mid-way, or reopened for a seek).
///
/// Like a pipeline seek, it announces where the audio starts with a
/// [`StreamEvent::Discontinuity`] before its first data, so a decoder drops what it
/// decodes before that point (a source can only land on a packet or page at or before
/// it).
pub struct StartAt<S: Source> {
    inner: S,
    at: Duration,
    /// Where the source landed, until announced.
    landed: Option<MediaPos>,
}

impl<S: Source> StartAt<S> {
    /// `inner`, starting at `at`.
    #[must_use]
    pub const fn new(inner: S, at: Duration) -> Self {
        Self {
            inner,
            at,
            landed: None,
        }
    }
}

impl<S: Source> Source for StartAt<S> {
    fn descriptor(&self) -> NodeDescriptor {
        self.inner.descriptor()
    }

    fn start(&mut self) -> Result<FormatInfo> {
        let format = self.inner.start()?;
        if !self.at.is_zero() {
            self.landed = Some(self.inner.seek(SeekTarget::Time(self.at))?);
        }
        Ok(format)
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if let Some(at) = self.landed.take() {
            out.emit_event(StreamEvent::Discontinuity {
                epoch: out.epoch(),
                at: Some(at),
            })?;
        }
        self.inner.pull(out)
    }

    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos> {
        // A seek announces its own position.
        self.landed = None;
        self.inner.seek(to)
    }

    fn capabilities(&self) -> SourceCaps {
        self.inner.capabilities()
    }
}
