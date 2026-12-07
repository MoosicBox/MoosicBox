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
//! The queue is controlled through a [`SequencerHandle`]. Playing something else, or
//! seeking, is a pipeline seek: the pipeline flushes every queue and the device, and the
//! sequencer reopens the (new) head of the queue at the target time. Reopening is how
//! every seek works, which keeps it uniform across local files, remote tracks (a server
//! time seek), and transcodes that cannot be byte-seeked.

use std::{collections::VecDeque, num::NonZeroU32, sync::Arc as StdArc, time::Duration};

use moosicbox_audio_pipeline_models::{
    CostUnit, Epoch, Format, MediaPos, NodeDescriptor, PipelineDescription, PipelineSnapshot,
    PortKind, QueueId, StreamSpec, TrackTag,
};
use switchy_thread::sync::{Arc, Mutex, PoisonError, mpsc};

use crate::{
    Data, Emitter, ErrorKind, FormatInfo, Item, Negotiated, PipelineBuilder, PipelineError,
    PipelineHandle, Pull, Result, SeekTarget, Sink, Source, SourceCaps, StreamEvent, TrackInfo,
    node::pcm_spec,
    queue::BoundedQueue,
    segment::{sink_descriptor, source_descriptor},
};

/// The end of a track's pipeline: queues its decoded audio (and format changes) for the
/// sequencer, costed in frames.
pub struct PcmFeedSink {
    queue: StdArc<BoundedQueue>,
    epoch: Epoch,
    ended: StdArc<std::sync::atomic::AtomicBool>,
}

impl Sink for PcmFeedSink {
    fn descriptor(&self) -> NodeDescriptor {
        sink_descriptor("pcm_feed_sink", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        pcm_spec(input)?;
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
        let handle = builder.start(PcmFeedSink {
            queue: StdArc::clone(&queue),
            epoch: Epoch::INITIAL,
            ended: StdArc::clone(&ended),
        })?;
        Ok(Self {
            handle: Some(handle),
            queue,
            epoch: Epoch::INITIAL,
            ended,
            offset: Duration::ZERO,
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
        }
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

    fn next(&self) -> Result<Option<Item>> {
        match self.queue.pop_blocking() {
            Ok(item) => Ok(item.map(|(_, item)| item)),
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

#[derive(Default)]
struct Control {
    queue: VecDeque<SequencedTrack>,
    /// The queue was replaced: the next seek plays its head instead of seeking the
    /// current track.
    replaced: bool,
    /// How long consecutive tracks overlap (zero: gapless).
    crossfade: Duration,
    /// The currently active track's inner decode pipeline, for live inspection.
    active_feed: Option<PipelineHandle>,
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
    }

    /// Queues `tracks` after the ones already queued (heard without a seek).
    pub fn append(&self, tracks: impl IntoIterator<Item = SequencedTrack>) {
        self.lock().queue.extend(tracks);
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

    /// Tags of the tracks queued after the one playing, in order.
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

    fn set_active_feed(&self, handle: Option<PipelineHandle>) {
        self.lock().active_feed = handle;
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
    fn next_item(&mut self) -> Result<Option<Item>> {
        match self.pending.pop_front() {
            Some(item) => Ok(Some(item)),
            None => self.feed.next(),
        }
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
    },
    Open(Active),
}

impl Ahead {
    /// Opens `track` from its start on a thread of its own (inline if no thread can be
    /// started).
    fn open(track: SequencedTrack) -> Self {
        let (sender, opened) = mpsc::sync_channel(1);
        let open = StdArc::clone(&track.open);
        let start = track.start;
        let spawned = switchy_thread::thread::Builder::new()
            .name(format!("sequencer: open track {} ahead", track.tag.0))
            .spawn(move || {
                // Dropped with the sequencer's interest in it: the feed stops.
                let _ = sender.send(open(start));
            });
        match spawned {
            Ok(_) => Self::Opening { track, opened },
            Err(_) => match Sequencer::open(track.clone(), start) {
                Ok(active) => Self::Open(active),
                Err(error) => {
                    let (sender, opened) = mpsc::sync_channel(1);
                    let _ = sender.send(Err(error));
                    Self::Opening { track, opened }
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

    /// The track, once open (waiting for it if it is still opening). A track that failed
    /// to open is handed back, to be opened again when it is due.
    fn wait(self) -> std::result::Result<Active, SequencedTrack> {
        match self {
            Self::Open(active) => Ok(active),
            Self::Opening { track, opened } => match opened.recv() {
                Ok(Ok(feed)) => Ok(Active {
                    track,
                    feed,
                    format: None,
                    pending: VecDeque::new(),
                }),
                Ok(Err(_)) | Err(_) => Err(track),
            },
        }
    }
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
            },
            handle,
        )
    }

    fn open(track: SequencedTrack, from: Duration) -> Result<Active> {
        let feed = (track.open)(from)?;
        Ok(Active {
            track,
            feed,
            format: None,
            pending: VecDeque::new(),
        })
    }

    fn set_current(&mut self, active: Option<Active>) {
        self.handle
            .set_active_feed(active.as_ref().and_then(|a| a.feed.handle.clone()));
        self.current = active;
    }

    /// Makes the head of the queue current (from `from`, or its own start).
    fn advance(&mut self, from: Option<Duration>) -> Result<bool> {
        // One look at the queue, so a replacement made meanwhile cannot split it: the
        // current track and the one opened ahead always come from the same queue.
        let (head, following) = {
            let mut control = self.handle.lock();
            // Taking from the queue puts a replacement into effect (and makes a track
            // opened ahead from the old queue stale).
            let replaced = std::mem::take(&mut control.replaced);
            let reuse_next = self.next.is_some() && from.is_none() && !replaced;
            let head = if reuse_next {
                None
            } else if let Some(track) = control.queue.pop_front() {
                Some(track)
            } else {
                drop(control);
                self.set_current(None);
                self.next = None;
                return Ok(false);
            };
            (head, control.queue.pop_front())
        };
        match head {
            None => match self.next.take().map(Ahead::wait) {
                Some(Ok(active)) => self.set_current(Some(active)),
                // It failed to open ahead: try again now it is due, and fail if it still
                // cannot open.
                Some(Err(track)) => {
                    let start = track.start;
                    self.set_current(Some(Self::open(track, start)?));
                }
                None => self.set_current(None),
            },
            Some(track) => {
                self.next = None;
                let start = from.unwrap_or(track.start);
                self.set_current(Some(Self::open(track, start)?));
            }
        }
        // Open the following track now, so it is ready when this one ends (gapless).
        if let Some(track) = following {
            self.next = Some(Ahead::open(track));
        }
        Ok(true)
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
    fn hold(&mut self, block: crate::AudioBlock) {
        let keep = self.crossfade_frames(block.spec().sample_rate);
        if keep == 0 && self.held.is_empty() {
            self.ready.push_back(Item::Data(Data::Pcm(block)));
            return;
        }
        self.held_frames += block.frames();
        self.held.push_back(block);
        while let Some(front) = self.held.front()
            && self.held_frames - front.frames() >= keep
        {
            self.held_frames -= front.frames();
            if let Some(block) = self.held.pop_front() {
                self.ready.push_back(Item::Data(Data::Pcm(block)));
            }
        }
    }

    /// Queues every held block for output.
    fn release(&mut self) {
        self.held_frames = 0;
        while let Some(block) = self.held.pop_front() {
            self.ready.push_back(Item::Data(Data::Pcm(block)));
        }
    }

    /// Mixes the held tail into `opening` (the incoming track's first blocks, `collected`
    /// frames) with an equal-power crossfade, and queues the result as the incoming track.
    fn mix_into(
        &mut self,
        pool: &crate::BlockPool,
        tag: TrackTag,
        opening: Vec<crate::AudioBlock>,
        collected: usize,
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
        self.held.clear();
        self.held_frames = 0;

        // The overlap, an equal-power mix, belongs to the incoming track.
        self.ready
            .push_back(Item::Event(StreamEvent::Track(TrackInfo {
                tag,
                duration: None,
            })));
        let mut index = 0;
        #[allow(clippy::cast_precision_loss)]
        let span = overlap as f32;
        for mut block in opening {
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
            self.hold(block);
        }
    }

    /// The current track ended: continue with the next, mixing the held tail into its
    /// start when they crossfade.
    fn end_of_track(&mut self, pool: &crate::BlockPool) -> Result<()> {
        let crossfades = self.held_frames > 0
            && self
                .next
                .as_ref()
                .is_some_and(|next| next.track().crossfade_into);
        if !crossfades {
            self.release();
            return Ok(());
        }
        if !self.advance(None)? {
            self.release();
            return Ok(());
        }
        let Some(incoming) = &mut self.current else {
            self.release();
            return Ok(());
        };
        // The incoming track's opening, up to the length of the held tail.
        let mut format = None;
        let mut opening = vec![];
        let mut collected = 0;
        let mut ended = false;
        while collected < self.held_frames {
            match incoming.next_item()? {
                Some(Item::Event(StreamEvent::Format(info))) => format = Some(info),
                Some(Item::Data(Data::Pcm(block))) => {
                    // Raw: prepared only if mixed (otherwise processed again as usual).
                    collected += block.frames();
                    opening.push(block);
                }
                Some(Item::Event(StreamEvent::EndOfStream)) | None => {
                    ended = true;
                    break;
                }
                Some(_) => {}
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
        if !same_format || opening.is_empty() {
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
            self.release();
            return Ok(());
        }
        incoming.format = format;
        let tag = incoming.track.tag;
        let opening: Vec<_> = opening
            .into_iter()
            .map(|block| incoming.prepare(block))
            .collect();

        self.mix_into(pool, tag, opening, collected);
        if ended {
            // The incoming track was shorter than the overlap; it has ended too.
            self.set_current(None);
        }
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
            if self.current.is_none() && !self.advance(None)? {
                if self.held.is_empty() {
                    return Ok(Pull::End);
                }
                self.release();
                continue;
            }
            let Some(current) = &mut self.current else {
                return Ok(Pull::End);
            };
            match current.next_item()? {
                Some(Item::Event(StreamEvent::Format(format))) => {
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
                Some(Item::Data(Data::Pcm(block))) => {
                    let block = current.prepare(block);
                    self.hold(block);
                }
                Some(Item::Event(StreamEvent::EndOfStream)) | None => {
                    // The track ended: on to the next, in the same stream (gapless, or
                    // crossfaded).
                    self.set_current(None);
                    self.end_of_track(out.pool())?;
                }
                Some(_) => {}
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
        // What was buffered for output is from before the seek (format changes stay, so
        // downstream always knows the format announced).
        self.held.clear();
        self.held_frames = 0;
        self.ready
            .retain(|item| matches!(item, Item::Event(StreamEvent::Format(_))));
        let replaced = self.handle.lock().replaced;
        if replaced {
            // Play the new queue's head from `time`.
            self.set_current(None);
            self.next = None;
            self.advance(Some(time))?;
        } else if let Some(mut current) = self.current.take() {
            if current.feed.try_seek(time) {
                current.pending.clear();
                self.set_current(Some(current));
            } else {
                // Reopen the current track at `time` (the following one stays ready).
                let track = current.track.clone();
                self.handle.set_active_feed(None);
                drop(current);
                self.set_current(Some(Self::open(track, time)?));
            }
        } else {
            self.advance(Some(time))?;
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
