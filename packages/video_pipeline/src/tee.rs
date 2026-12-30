//! Fan-out: one stream handed to several pipelines (V6).
//!
//! A [`Tee`] is a sink; each of its outputs feeds a pipeline of its own through a bounded
//! queue ([`Chain::from_tee`](crate::Chain::from_tee)). Outputs come and go while the tee
//! runs, through its [`TeeHandle`]. Frames and packets are shared, not copied.

use std::collections::BTreeMap;

use moosicbox_audio_pipeline_models::{Epoch, QueueId};
use moosicbox_video_pipeline_models::Timestamp;
use switchy_thread::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::{
    error::{ErrorKind, PipelineError, Result},
    item::{Data, Format, Item, PortKind, StreamEvent},
    node::{Downstream, Negotiated, NodeDescriptor, Sink},
    queue::{BoundedQueue, QueueStats},
};

/// Identifies one output of a tee.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TeeOutputId(pub u32);

/// What an output does when its consumer cannot keep up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TeePolicy {
    /// The tee waits: nothing is lost, and the slowest output sets the pace of all.
    #[default]
    Block,
    /// The output's oldest queued data is dropped, so it never holds the others back. Only
    /// for frames, or packets that are not decoded: later packets depend on earlier ones.
    DropOldest,
}

/// How an output is fed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeeOptions {
    /// The most packets or frames queued for it (at least one).
    pub capacity: usize,
    /// What happens when it is full.
    pub policy: TeePolicy,
    /// Whether the pipeline it feeds may fail alone. Otherwise its failure fails the tee's
    /// pipeline, and with it every other output. (Stopping it only ever detaches it.)
    pub detach_on_failure: bool,
    /// Skips data shown before this instant, so an output added to a running tee starts at
    /// a segment boundary.
    pub from: Option<Timestamp>,
}

impl TeeOptions {
    /// A lossless output with room for `capacity` packets or frames, fed from the next one
    /// on, whose failure fails the tee.
    #[must_use]
    pub const fn new(capacity: usize) -> Self {
        Self {
            capacity,
            policy: TeePolicy::Block,
            detach_on_failure: false,
            from: None,
        }
    }
}

/// The queue of an output and the pipeline it feeds, once that has started.
pub struct Link {
    queue: Arc<BoundedQueue>,
    pipeline: Mutex<Option<Weak<dyn Downstream>>>,
}

struct Output {
    link: Arc<Link>,
    options: TeeOptions,
    /// Ends the output before data shown at or after this instant.
    until: Option<Timestamp>,
}

struct State {
    outputs: BTreeMap<TeeOutputId, Output>,
    next_id: u32,
    format: Option<Format>,
    /// The newest epoch announced, in band or by a flush.
    epoch: Epoch,
    /// Whether the stream has ended in that epoch.
    ended: bool,
    /// Whether the tee is gone.
    closed: bool,
}

struct Shared {
    kind: PortKind,
    state: Mutex<State>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Link {
    /// Connects the pipeline the output feeds, bringing it to the tee's epoch.
    pub fn connect(&self, pipeline: Weak<dyn Downstream>) {
        *lock(&self.pipeline) = Some(pipeline);
        // A seek from here on reaches the pipeline through the link; one before it is in
        // the queue.
        self.flush_pipeline(self.queue.min_epoch());
    }

    fn flush_pipeline(&self, epoch: Epoch) {
        let pipeline = lock(&self.pipeline).as_ref().and_then(Weak::upgrade);
        if let Some(pipeline) = pipeline {
            pipeline.flush_before(epoch);
        }
    }
}

/// A sink that hands every item to each of its outputs. With no outputs it discards them.
///
/// ```rust
/// use moosicbox_video_pipeline::{
///     Chain, FrameStreamSpec, PortKind, Tee, TeeOptions,
///     models::{FrameSpec, PixelFormat, Rational},
///     nodes::{CaptureSink, MemorySource},
/// };
///
/// # fn main() -> Result<(), moosicbox_video_pipeline::PipelineError> {
/// let frames = FrameStreamSpec {
///     frame: FrameSpec::new(PixelFormat::Yuv420p, 64, 48).unwrap(),
///     frame_rate: None,
///     time_base: Rational::MILLISECONDS,
/// };
/// let (tee, outputs) = Tee::new(PortKind::Frames);
/// let mut rungs = vec![];
/// for _ in 0..3 {
///     let (sink, captured) = CaptureSink::new(PortKind::Frames);
///     let chain = Chain::from_tee(outputs.add(TeeOptions::new(2))?);
///     rungs.push((chain.start(sink)?, captured));
/// }
/// let decode = Chain::new(MemorySource::black_frames(frames, 10)?).start(tee)?;
/// for (rung, captured) in rungs {
///     rung.blocking().finished()?;
///     assert_eq!(captured.data().len(), 10);
/// }
/// decode.blocking().finished()?;
/// # Ok(())
/// # }
/// ```
pub struct Tee {
    shared: Arc<Shared>,
    /// The epoch of the last item.
    epoch: Epoch,
}

impl Tee {
    /// A tee for `kind` data with no outputs yet, and the handle that adds them. Add those
    /// that must see the stream from its start before starting the tee.
    #[must_use]
    #[allow(clippy::new_ret_no_self)]
    pub fn new(kind: PortKind) -> (Self, TeeHandle) {
        let shared = Arc::new(Shared {
            kind,
            state: Mutex::new(State {
                outputs: BTreeMap::new(),
                next_id: 0,
                format: None,
                epoch: Epoch::INITIAL,
                ended: false,
                closed: false,
            }),
        });
        (
            Self {
                shared: Arc::clone(&shared),
                epoch: Epoch::INITIAL,
            },
            TeeHandle { shared },
        )
    }
}

impl std::fmt::Debug for Tee {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tee")
            .field("kind", &self.shared.kind)
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

impl Shared {
    /// Notes what `item` changes and returns the outputs it goes to: only those there now,
    /// as later ones are given the state it leaves.
    fn route(
        &self,
        item: &Item,
        epoch: Epoch,
    ) -> Vec<(TeeOutputId, Arc<BoundedQueue>, TeeOptions)> {
        let mut state = lock(&self.state);
        match item {
            Item::Data(data) => state.apply_bounds(data),
            Item::Event(StreamEvent::Format(format)) => state.format = Some(format.clone()),
            Item::Event(StreamEvent::Discontinuity { .. }) => {
                state.epoch = state.epoch.max(epoch);
                state.ended = false;
            }
            Item::Event(StreamEvent::EndOfStream) => state.ended = true,
        }
        state
            .outputs
            .iter()
            .filter(|(_, output)| matches!(item, Item::Event(_)) || output.options.from.is_none())
            .map(|(id, output)| (*id, Arc::clone(&output.link.queue), output.options))
            .collect()
    }
}

impl State {
    /// Ends the outputs whose time has passed with `data`, and starts those whose time has
    /// come.
    fn apply_bounds(&mut self, data: &Data) {
        let pts = data.pts();
        self.outputs.retain(|_, output| {
            if output.until.is_some_and(|until| pts >= until) {
                output.link.queue.finish();
                return false;
            }
            if output.options.from.is_some_and(|from| pts >= from) {
                output.options.from = None;
            }
            true
        });
    }
}

impl Sink for Tee {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::sink("tee", self.shared.kind)
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        match &item {
            Item::Data(data) => self.epoch = data.epoch(),
            Item::Event(StreamEvent::Discontinuity { epoch, .. }) => self.epoch = *epoch,
            Item::Event(_) => {}
        }
        // The state is not locked while pushing, which may wait: outputs can be added and
        // removed meanwhile, and removing the one waited for ends the wait.
        for (id, queue, options) in self.shared.route(&item, self.epoch) {
            let pushed = match options.policy {
                TeePolicy::Block => queue.push(self.epoch, item.clone()),
                TeePolicy::DropOldest => queue.push_dropping_oldest(self.epoch, item.clone()),
            };
            let Err(error) = pushed else {
                continue;
            };
            lock(&self.shared.state).outputs.remove(&id);
            // Ended or stopped by its consumer or removed, rather than failed.
            let left = matches!(error.kind, ErrorKind::Closed | ErrorKind::Cancelled);
            if !left && !options.detach_on_failure {
                // The node it names is one of another pipeline.
                return Err(PipelineError::new(
                    error.kind,
                    format!("tee output {} failed: {error}", id.0),
                ));
            }
        }
        Ok(())
    }

    fn downstream(&self) -> Option<Arc<dyn Downstream>> {
        Some(Arc::clone(&self.shared) as _)
    }
}

impl Downstream for Shared {
    fn flush_before(&self, epoch: Epoch) {
        let mut state = lock(&self.state);
        state.epoch = state.epoch.max(epoch);
        for output in state.outputs.values() {
            output.link.queue.flush_before(epoch);
            output.link.flush_pipeline(epoch);
        }
        drop(state);
    }

    fn fail(&self, error: &PipelineError) {
        for output in lock(&self.state).outputs.values() {
            output.link.queue.fail(error.clone());
        }
    }
}

impl Drop for Tee {
    fn drop(&mut self) {
        let mut state = lock(&self.shared.state);
        state.closed = true;
        let ended = state.ended;
        let outputs = std::mem::take(&mut state.outputs);
        drop(state);
        for output in outputs.into_values() {
            if ended {
                output.link.queue.close();
            } else {
                output.link.queue.fail(PipelineError::cancelled());
            }
        }
    }
}

/// Adds and removes a [`Tee`]'s outputs, before and while it runs.
#[derive(Clone)]
pub struct TeeHandle {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for TeeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TeeHandle")
            .field("kind", &self.shared.kind)
            .field("outputs", &self.outputs())
            .finish()
    }
}

impl TeeHandle {
    /// Adds an output. It receives the format in force, then what the tee consumes from now
    /// on (or from [`TeeOptions::from`]).
    ///
    /// Give it to [`Chain::from_tee`](crate::Chain::from_tee) and run that soon: a blocking
    /// output nobody reads holds back the others once its queue is full. Dropping it
    /// removes it.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Closed`] if the tee is gone
    pub fn add(&self, options: TeeOptions) -> Result<TeeOutput> {
        let mut state = lock(&self.shared.state);
        if state.closed {
            drop(state);
            return Err(PipelineError::new(ErrorKind::Closed, "the tee is gone"));
        }
        let id = TeeOutputId(state.next_id);
        state.next_id += 1;
        let queue = Arc::new(BoundedQueue::new(QueueId(id.0), options.capacity));
        queue.flush_before(state.epoch);
        if let Some(format) = &state.format {
            let event = StreamEvent::Format(format.clone());
            queue.push(state.epoch, Item::Event(event))?;
        }
        if state.ended {
            queue.push(state.epoch, Item::Event(StreamEvent::EndOfStream))?;
        }
        let link = Arc::new(Link {
            queue,
            pipeline: Mutex::new(None),
        });
        state.outputs.insert(
            id,
            Output {
                link: Arc::clone(&link),
                options,
                until: None,
            },
        );
        drop(state);
        Ok(TeeOutput {
            id,
            kind: self.shared.kind,
            link,
        })
    }

    /// Ends output `id` now: its pipeline finishes with what it was given. Returns whether
    /// there was such an output.
    #[allow(clippy::must_use_candidate)] // the answer rarely matters
    pub fn remove(&self, id: TeeOutputId) -> bool {
        let removed = lock(&self.shared.state).outputs.remove(&id);
        removed.is_some_and(|output| {
            output.link.queue.finish();
            true
        })
    }

    /// Ends output `id` before the first data shown at or after `at` (a segment boundary).
    /// Returns whether there was such an output.
    #[allow(clippy::must_use_candidate)] // as for `remove`
    pub fn remove_at(&self, id: TeeOutputId, at: Timestamp) -> bool {
        lock(&self.shared.state)
            .outputs
            .get_mut(&id)
            .is_some_and(|output| {
                output.until = Some(at);
                true
            })
    }

    /// The outputs there are, with their queues' counters.
    #[must_use]
    pub fn outputs(&self) -> BTreeMap<TeeOutputId, QueueStats> {
        lock(&self.shared.state)
            .outputs
            .iter()
            .map(|(id, output)| (*id, output.link.queue.stats()))
            .collect()
    }
}

/// One output of a [`Tee`]: the source of a chain made with
/// [`Chain::from_tee`](crate::Chain::from_tee). Dropping it detaches it from the tee.
pub struct TeeOutput {
    id: TeeOutputId,
    kind: PortKind,
    link: Arc<Link>,
}

impl std::fmt::Debug for TeeOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TeeOutput")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl TeeOutput {
    /// The output's id, for [`TeeHandle::remove`].
    #[must_use]
    pub const fn id(&self) -> TeeOutputId {
        self.id
    }

    /// The kind of data it carries.
    #[must_use]
    pub const fn kind(&self) -> PortKind {
        self.kind
    }

    pub(crate) fn queue(&self) -> &Arc<BoundedQueue> {
        &self.link.queue
    }

    pub(crate) fn link(&self) -> Arc<Link> {
        Arc::clone(&self.link)
    }
}

impl Drop for TeeOutput {
    fn drop(&mut self) {
        self.link.queue.fail(PipelineError::cancelled());
    }
}
