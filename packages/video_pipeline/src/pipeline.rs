//! Chains and the pipelines they start: segments joined by bounded queues, each on its own
//! thread, controlled through a [`PipelineHandle`].
//!
//! ```text
//!  segment 0 (thread)            segment 1 (thread)              segment 2 (thread)
//!  source → processors ═queue═▶ processors ═queue═▶ processors → sink
//!        ▲ seek                                                   ▲ epoch gate
//!        └──────────────── PipelineHandle (any thread or task) ───┘
//! ```
//!
//! Control travels out of band; its effects travel in band (epochs and events), so they are
//! ordered with the data:
//!
//! * **seek** starts a new epoch: every queue drops older entries at once, the sink drops
//!   older data at once, and the source segment seeks and announces a
//!   [`StreamEvent::Discontinuity`](crate::StreamEvent::Discontinuity) so stateful nodes
//!   reset;
//! * **stop** fails every queue with [`ErrorKind::Cancelled`], so every blocked segment
//!   wakes and exits;
//! * a **failure** does the same with the error that caused it.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
};

use moosicbox_audio_pipeline_models::{Epoch, NodeId, PipelineState, QueueId};
use moosicbox_video_pipeline_models::Timestamp;
use switchy_thread::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread::JoinHandle,
};

use crate::{
    convert::ConverterRegistry,
    error::{ErrorKind, PipelineError, Result},
    frame::FramePool,
    item::PortKind,
    node::{Downstream, NodeDescriptor, Processor, Sink, Source},
    queue::{BoundedQueue, QueueStats},
    segment::{RunSummary, Segment, SegmentShared, SinkNode, SourceNode},
    stats::{NodeSnapshot, NodeTable},
    sync::{Cell, Inbox},
    tee::TeeOutput,
};

fn miswired(message: impl Into<String>) -> PipelineError {
    PipelineError::new(ErrorKind::Internal, message)
}

fn ended() -> PipelineError {
    PipelineError::new(ErrorKind::Closed, "the pipeline has ended")
}

/// The nodes of one segment, before it is assembled.
#[derive(Default)]
struct SegmentPlan {
    processors: Vec<(NodeId, Box<dyn Processor>)>,
}

/// Builds a pipeline: a source, then processors in order, then a sink, optionally split by
/// queues into segments that run on threads of their own.
///
/// ```rust
/// use moosicbox_video_pipeline::{
///     Chain, FrameStreamSpec, PortKind,
///     models::{FrameSpec, PixelFormat, Rational},
///     nodes::{CaptureSink, MemorySource},
/// };
///
/// # fn main() -> Result<(), moosicbox_video_pipeline::PipelineError> {
/// let frames = FrameStreamSpec {
///     frame: FrameSpec::new(PixelFormat::Yuv420p, 64, 48).unwrap(),
///     frame_rate: Some(Rational::new(25, 1).unwrap()),
///     time_base: Rational::MILLISECONDS,
/// };
/// let (sink, captured) = CaptureSink::new(PortKind::Frames);
///
/// let mut chain = Chain::new(MemorySource::black_frames(frames, 10)?);
/// chain.queue(4); // read on one thread, consume on another, at most 4 frames between them
/// chain.start(sink)?.blocking().finished()?;
/// assert_eq!(captured.data().len(), 10);
/// # Ok(())
/// # }
/// ```
pub struct Chain {
    source: SourceNode,
    segments: Vec<SegmentPlan>,
    /// The capacity of the queue before each segment but the first.
    capacities: Vec<usize>,
    /// Every node so far with its ports, to check the wiring.
    descriptors: Vec<NodeDescriptor>,
    next_id: u32,
    pool: FramePool,
    converters: Arc<ConverterRegistry>,
}

impl Chain {
    /// A chain starting at `source` (node 0).
    #[must_use]
    pub fn new(source: impl Source) -> Self {
        Self::from_boxed(Box::new(source))
    }

    /// A chain starting at a boxed `source` (node 0).
    #[must_use]
    pub fn from_boxed(source: Box<dyn Source>) -> Self {
        let descriptor = source.descriptor();
        Self::with_source(SourceNode::Node(NodeId(0), source), descriptor)
    }

    /// A chain fed by a tee's output: it runs beside the pipeline ending in the
    /// [`Tee`](crate::Tee), follows its seeks, and ends or fails with it.
    #[must_use]
    pub fn from_tee(output: TeeOutput) -> Self {
        let descriptor = NodeDescriptor::source("tee_output", output.kind());
        Self::with_source(SourceNode::Tee(output), descriptor)
    }

    fn with_source(source: SourceNode, descriptor: NodeDescriptor) -> Self {
        Self {
            source,
            segments: vec![SegmentPlan::default()],
            capacities: vec![],
            descriptors: vec![descriptor],
            next_id: 1,
            pool: FramePool::default(),
            converters: Arc::default(),
        }
    }

    /// Uses `pool` for the pipeline's frames instead of a fresh one.
    #[must_use]
    pub fn with_pool(mut self, pool: FramePool) -> Self {
        self.pool = pool;
        self
    }

    /// Lets negotiation insert `converters` in front of nodes that require other frames
    /// than they are given. Without any, such a node fails the pipeline.
    #[must_use]
    pub fn with_converters(mut self, converters: Arc<ConverterRegistry>) -> Self {
        self.converters = converters;
        self
    }

    /// Appends a processor, returning its id.
    pub fn push(&mut self, processor: impl Processor) -> NodeId {
        self.push_boxed(Box::new(processor))
    }

    /// Appends a boxed processor, returning its id.
    pub fn push_boxed(&mut self, processor: Box<dyn Processor>) -> NodeId {
        let id = NodeId(self.next_id);
        self.next_id += 1;
        self.descriptors.push(processor.descriptor());
        if let Some(segment) = self.segments.last_mut() {
            segment.processors.push((id, processor));
        }
        id
    }

    /// Splits the chain here: what follows runs on another thread, fed by a queue of up to
    /// `capacity` packets or frames (at least one). A full queue holds back what is before
    /// it.
    pub fn queue(&mut self, capacity: usize) -> QueueId {
        let id = QueueId(u32::try_from(self.capacities.len()).unwrap_or(u32::MAX));
        self.capacities.push(capacity);
        self.segments.push(SegmentPlan::default());
        id
    }

    /// The kind of data on every edge, once the ports of adjacent nodes are checked.
    fn check_ports(&self, sink: &NodeDescriptor) -> Result<Vec<PortKind>> {
        self.descriptors
            .iter()
            .zip(self.descriptors.iter().skip(1).chain([sink]))
            .map(|(from, to)| match (from.output, to.input) {
                (Some(output), Some(input)) if output == input => Ok(output),
                (output, input) => Err(miswired(format!(
                    "{} outputs {output:?} but {} takes {input:?}",
                    from.name, to.name
                ))),
            })
            .collect()
    }

    /// Finishes the chain with `sink`, to be run by the caller on its own thread.
    ///
    /// # Errors
    ///
    /// * If adjacent nodes' ports do not fit
    /// * If the chain was split with [`Chain::queue`] (use [`Chain::start`])
    pub fn into_segment(self, sink: impl Sink) -> Result<Segment> {
        self.into_segment_boxed(Box::new(sink))
    }

    /// Finishes the chain with a boxed `sink`; see [`Chain::into_segment`].
    ///
    /// # Errors
    ///
    /// * See [`Chain::into_segment`]
    pub fn into_segment_boxed(self, sink: Box<dyn Sink>) -> Result<Segment> {
        if !self.capacities.is_empty() {
            return Err(miswired(
                "a chain split by queues needs threads: use Chain::start",
            ));
        }
        let (mut segments, _) = self.build(sink, None)?;
        segments
            .pop()
            .ok_or_else(|| miswired("a chain has at least one segment"))
    }

    /// Finishes the chain with `sink` and starts it, each segment on a thread of its own.
    ///
    /// # Errors
    ///
    /// * If adjacent nodes' ports do not fit
    /// * If a thread cannot be spawned
    pub fn start(self, sink: impl Sink) -> Result<PipelineHandle> {
        self.start_boxed(Box::new(sink))
    }

    /// Finishes the chain with a boxed `sink` and starts it; see [`Chain::start`].
    ///
    /// # Errors
    ///
    /// * See [`Chain::start`]
    pub fn start_boxed(self, sink: Box<dyn Sink>) -> Result<PipelineHandle> {
        let gate = Arc::new(Gate::default());
        let seekable =
            matches!(&self.source, SourceNode::Node(_, source) if source.capabilities().seekable);
        let fed_by = match &self.source {
            SourceNode::Tee(output) => Some(output.link()),
            SourceNode::Node(..) | SourceNode::Queue(_) => None,
        };
        let inbound = self.source.queue().map(Arc::clone);
        let downstream = sink.downstream();
        let (segments, nodes) = self.build(sink, Some(&gate))?;
        let queues = segments
            .iter()
            .filter_map(Segment::outbound_queue)
            .map(Arc::clone)
            .collect();
        let shared = Arc::new(Shared {
            gate,
            seekable,
            queues,
            inbound,
            downstream,
            nodes,
            inbox: Inbox::default(),
            outcome: Arc::default(),
            exited: Arc::default(),
            running: Mutex::new(segments.len()),
            threads: Mutex::new(vec![]),
        });
        if let Some(link) = fed_by {
            link.connect(Arc::downgrade(&shared) as _);
        }

        let mut segments = segments.into_iter().enumerate();
        while let Some((index, segment)) = segments.next() {
            let runner = Arc::clone(&shared);
            let spawned = switchy_thread::thread::Builder::new()
                .name(format!("video_pipeline: segment {index}"))
                .spawn(move || run(segment, &runner));
            match spawned {
                Ok(thread) => shared.threads().push(thread),
                Err(error) => {
                    let error = PipelineError::from(error);
                    shared.fail(&error);
                    // This one and those not reached never run.
                    for _ in 0..=segments.len() {
                        shared.segment_exited();
                    }
                    shared.wait_exited();
                    return Err(error);
                }
            }
        }
        Ok(PipelineHandle {
            inner: Arc::new(HandleInner { shared }),
        })
    }

    /// Every segment, upstream first, and the table of their nodes.
    fn build(
        self,
        sink: Box<dyn Sink>,
        gate: Option<&Arc<Gate>>,
    ) -> Result<(Vec<Segment>, Arc<NodeTable>)> {
        let kinds = self.check_ports(&sink.descriptor())?;
        let sink_id = NodeId(self.next_id);
        let nodes = Arc::new(NodeTable::new(sink_id.0 + 1));
        let shared = SegmentShared {
            pool: self.pool,
            converters: self.converters,
            nodes: Arc::clone(&nodes),
            gate: gate.map(Arc::clone),
        };
        let mut segments = vec![];
        let mut source = self.source;
        let mut sink = Some(sink);
        let mut capacities = self.capacities.into_iter();
        // Edges before the segment's first; a queue's edge belongs to both its ends.
        let mut edge = 0;
        for (index, plan) in self.segments.into_iter().enumerate() {
            let edges = &kinds[edge..=edge + plan.processors.len()];
            edge += plan.processors.len();
            let (sink, next) = if let Some(capacity) = capacities.next() {
                let id = QueueId(u32::try_from(index).unwrap_or(u32::MAX));
                let queue = Arc::new(BoundedQueue::new(id, capacity));
                (SinkNode::Queue(Arc::clone(&queue)), Some(queue))
            } else {
                let node = sink
                    .take()
                    .ok_or_else(|| miswired("one queue between segments"))?;
                (
                    SinkNode::Node {
                        id: sink_id,
                        node,
                        stats: Arc::default(),
                        adapter: None,
                    },
                    None,
                )
            };
            segments.push(Segment::assemble(
                source,
                plan.processors,
                sink,
                edges,
                shared.clone(),
            ));
            let Some(queue) = next else {
                break;
            };
            source = SourceNode::Queue(queue);
        }
        Ok((segments, nodes))
    }
}

impl std::fmt::Debug for Chain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<_> = self.descriptors.iter().map(|d| d.name.as_str()).collect();
        f.debug_struct("Chain")
            .field("nodes", &names)
            .field("queues", &self.capacities)
            .finish_non_exhaustive()
    }
}

/// Orders seeks, the end of the stream, failures, and stops: whichever comes first decides.
pub struct Gate {
    /// The current epoch, for checking data without the lock. A `std` atomic: it changes
    /// under the lock only, and data racing with a seek may go either way.
    epoch: AtomicU64,
    state: Mutex<GateState>,
}

struct GateState {
    state: PipelineState,
    /// The sink is consuming the current epoch's end: too late to seek.
    sealed: bool,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            epoch: AtomicU64::new(Epoch::INITIAL.0),
            state: Mutex::new(GateState {
                state: PipelineState::Running,
                sealed: false,
            }),
        }
    }
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn epoch(&self) -> Epoch {
        Epoch(self.epoch.load(Ordering::Acquire))
    }

    /// Whether a seek happened since data of `epoch` was produced.
    pub fn is_stale(&self, epoch: Epoch) -> bool {
        epoch < self.epoch()
    }

    /// Commits to the end of `epoch`, after which there are no more seeks; `false` if there
    /// was one since.
    pub fn seal(&self, epoch: Epoch) -> bool {
        let mut state = self.lock();
        if epoch < self.epoch() {
            return false;
        }
        state.sealed = true;
        true
    }

    /// Ends in `state`, unless something else ended it before; returns whether this did.
    fn end(&self, state: PipelineState) -> bool {
        let mut current = self.lock();
        if current.state.is_terminal() {
            return false;
        }
        current.state = state;
        true
    }

    fn state(&self) -> PipelineState {
        self.lock().state
    }
}

type SeekReply = Arc<Cell<Result<Timestamp>>>;

struct Seek {
    to: Timestamp,
    epoch: Epoch,
    reply: SeekReply,
}

struct Shared {
    gate: Arc<Gate>,
    /// Whether the source can be sought.
    seekable: bool,
    /// The queues between segments.
    queues: Vec<Arc<BoundedQueue>>,
    /// The queue of the tee output feeding the pipeline, if one does.
    inbound: Option<Arc<BoundedQueue>>,
    /// What the sink feeds, if anything.
    downstream: Option<Arc<dyn Downstream>>,
    nodes: Arc<NodeTable>,
    /// Seeks for the source segment.
    inbox: Inbox<Seek>,
    outcome: Arc<Cell<Result<()>>>,
    /// Set when every segment has exited.
    exited: Arc<Cell<()>>,
    /// Segments still running.
    running: Mutex<usize>,
    /// Joined by whoever waits for the exit, so that none outlives the wait.
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Shared {
    fn threads(&self) -> MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.threads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn all_queues(&self) -> impl Iterator<Item = &Arc<BoundedQueue>> {
        self.inbound.iter().chain(&self.queues)
    }

    /// The sink has consumed the end of the stream.
    fn finish(&self) {
        if self.gate.end(PipelineState::Finished) {
            for queue in self.all_queues() {
                queue.close();
            }
            self.outcome.set(Ok(()));
            self.inbox.kick();
        }
    }

    /// Fails everything with `error`. The first failure is the one reported: those that
    /// follow from it, as neighbours find their queues failed, are not the cause.
    fn fail(&self, error: &PipelineError) {
        let state = if error.is_cancelled() {
            PipelineState::Cancelled
        } else {
            PipelineState::Failed
        };
        if self.gate.end(state) {
            for queue in self.all_queues() {
                queue.fail(error.clone());
            }
            if let Some(downstream) = &self.downstream {
                downstream.fail(error);
            }
            self.outcome.set(Err(error.clone()));
            self.inbox.kick();
        }
    }

    fn segment_exited(&self) {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        *running -= 1;
        let last = *running == 0;
        drop(running);
        if last {
            // A tee closed the output without an end of stream or an error.
            self.fail(&PipelineError::cancelled());
            self.exited.set(());
        }
    }

    fn wait_exited(&self) {
        self.exited.wait();
        let threads = std::mem::take(&mut *self.threads());
        for thread in threads {
            let _ = thread.join();
        }
    }

    fn begin_seek(&self, to: Timestamp) -> SeekReply {
        let reply = SeekReply::default();
        if !self.seekable {
            reply.set(Err(PipelineError::new(
                ErrorKind::Unsupported,
                "the source cannot seek",
            )));
            return reply;
        }
        // Held to the end: seeks reach the source in the order of their epochs, and the
        // stream cannot end in between.
        let gate = self.gate.lock();
        if gate.state.is_terminal() || gate.sealed {
            drop(gate);
            reply.set(Err(ended()));
            return reply;
        }
        let epoch = self.gate.epoch().next();
        self.gate.epoch.store(epoch.0, Ordering::Release);
        self.flush(epoch);
        let rejected = self
            .inbox
            .send(Seek {
                to,
                epoch,
                reply: Arc::clone(&reply),
            })
            .is_err();
        drop(gate);
        if rejected {
            reply.set(Err(ended()));
        }
        reply
    }

    fn flush(&self, epoch: Epoch) {
        for queue in self.all_queues() {
            queue.flush_before(epoch);
        }
        if let Some(downstream) = &self.downstream {
            downstream.flush_before(epoch);
        }
    }
}

/// A pipeline fed by a tee follows the seeks of the one ending in it.
impl Downstream for Shared {
    fn flush_before(&self, epoch: Epoch) {
        let gate = self.gate.lock();
        if !gate.state.is_terminal() && epoch > self.gate.epoch() {
            self.gate.epoch.store(epoch.0, Ordering::Release);
            self.flush(epoch);
        }
        drop(gate);
    }

    fn fail(&self, error: &PipelineError) {
        Self::fail(self, error);
    }
}

/// Runs one segment until the pipeline ends.
fn run(mut segment: Segment, shared: &Shared) {
    let seeks = segment.has_source_node();
    loop {
        if seeks {
            for Seek { to, epoch, reply } in shared.inbox.drain() {
                if shared.gate.state().is_terminal() {
                    reply.set(Err(ended()));
                    continue;
                }
                let result = segment.seek_in(to, epoch);
                if let Err(error) = &result {
                    shared.fail(error);
                }
                reply.set(result);
            }
        }
        if shared.gate.state().is_terminal() {
            break;
        }
        if segment.is_finished() {
            if !seeks {
                break;
            }
            // The rest of the pipeline is still busy; until it ends there may be a seek.
            shared.inbox.wait();
            continue;
        }
        match segment.step() {
            Ok(_) if segment.has_ended() => shared.finish(),
            Ok(_) => {}
            Err(error) => shared.fail(&error),
        }
    }
    if seeks {
        for seek in shared.inbox.close() {
            seek.reply.set(Err(ended()));
        }
    }
    // Before the exit is announced: dropping a tee ends its outputs, and dropping nodes may
    // release devices the caller wants back.
    drop(segment);
    shared.segment_exited();
}

struct HandleInner {
    shared: Arc<Shared>,
}

impl Drop for HandleInner {
    fn drop(&mut self) {
        self.shared.fail(&PipelineError::cancelled());
    }
}

/// Everything measurable about a pipeline at one moment.
#[derive(Debug, Clone)]
pub struct PipelineSnapshot {
    /// Its lifecycle state.
    pub state: PipelineState,
    /// The current epoch.
    pub epoch: Epoch,
    /// Every node, converters included.
    pub nodes: BTreeMap<NodeId, NodeSnapshot>,
    /// The queues between its segments.
    pub queues: BTreeMap<QueueId, QueueStats>,
}

/// Controls and observes a running pipeline from any thread or task. Clones share the
/// pipeline; when the last clone is dropped, the pipeline stops.
///
/// Waiting on a pipeline from one of its own nodes would never return.
#[derive(Clone)]
pub struct PipelineHandle {
    inner: Arc<HandleInner>,
}

impl std::fmt::Debug for PipelineHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PipelineHandle")
            .field("state", &self.state())
            .field("epoch", &self.epoch())
            .finish_non_exhaustive()
    }
}

impl PipelineHandle {
    fn shared(&self) -> &Shared {
        &self.inner.shared
    }

    /// The lifecycle state.
    #[must_use]
    pub fn state(&self) -> PipelineState {
        self.shared().gate.state()
    }

    /// The current epoch: how many seeks there have been.
    #[must_use]
    pub fn epoch(&self) -> Epoch {
        self.shared().gate.epoch()
    }

    /// Seeks to the last point at or before `to` from which decoding can start, resolving
    /// with where that is. What was produced before is dropped at once, wherever it is.
    ///
    /// The pipeline can be sought until its sink receives the end of the stream.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Unsupported`] if the source cannot seek (a pipeline fed by a tee
    ///   follows the seeks of the one ending in it)
    /// * [`ErrorKind::Closed`] if the pipeline has ended
    /// * If the seek fails, which fails the pipeline
    pub async fn seek(&self, to: Timestamp) -> Result<Timestamp> {
        let reply = self.shared().begin_seek(to);
        reply.wait_async().await
    }

    /// Resolves when the sink has consumed the end of the stream, with every node's
    /// counters.
    ///
    /// # Errors
    ///
    /// * The error the pipeline failed with, or [`ErrorKind::Cancelled`] if it was stopped
    pub async fn finished(&self) -> Result<RunSummary> {
        self.shared().outcome.wait_async().await?;
        Ok(self.summary())
    }

    /// Stops the pipeline and waits for every segment to exit. Does nothing to one that has
    /// ended.
    pub async fn stop(&self) {
        self.shared().fail(&PipelineError::cancelled());
        self.shared().exited.wait_async().await;
    }

    /// The error the pipeline has failed with, if it has (without waiting).
    #[must_use]
    pub fn failure(&self) -> Option<PipelineError> {
        match self.shared().outcome.get() {
            Some(Err(error)) if !error.is_cancelled() => Some(error),
            _ => None,
        }
    }

    /// Everything measurable, as of now.
    #[must_use]
    pub fn snapshot(&self) -> PipelineSnapshot {
        let shared = self.shared();
        PipelineSnapshot {
            state: self.state(),
            epoch: self.epoch(),
            nodes: shared.nodes.snapshot(),
            queues: shared
                .queues
                .iter()
                .map(|queue| (queue.id(), queue.stats()))
                .collect(),
        }
    }

    fn summary(&self) -> RunSummary {
        RunSummary {
            nodes: self.shared().nodes.snapshot(),
        }
    }

    /// The same controls for blocking callers.
    #[must_use]
    pub const fn blocking(&self) -> BlockingPipelineHandle<'_> {
        BlockingPipelineHandle { handle: self }
    }
}

/// [`PipelineHandle`] controls for code that is not async.
#[derive(Debug, Clone, Copy)]
pub struct BlockingPipelineHandle<'a> {
    handle: &'a PipelineHandle,
}

impl BlockingPipelineHandle<'_> {
    /// Seeks, blocking until the source has landed; see [`PipelineHandle::seek`].
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::seek`]
    pub fn seek(&self, to: Timestamp) -> Result<Timestamp> {
        self.handle.shared().begin_seek(to).wait()
    }

    /// Blocks until the pipeline finishes, fails, or is stopped; see
    /// [`PipelineHandle::finished`].
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::finished`]
    pub fn finished(&self) -> Result<RunSummary> {
        self.handle.shared().outcome.wait()?;
        Ok(self.handle.summary())
    }

    /// Stops the pipeline, blocking until every segment has exited.
    pub fn stop(&self) {
        self.handle.shared().fail(&PipelineError::cancelled());
        self.wait_exited();
    }

    /// Blocks until every segment has exited and its nodes are dropped.
    pub fn wait_exited(&self) {
        self.handle.shared().wait_exited();
    }
}
