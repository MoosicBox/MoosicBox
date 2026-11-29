//! Multi-segment pipelines: segments joined by bounded queues, each on its own executor,
//! controlled through a [`PipelineHandle`].
//!
//! ```text
//!  segment 0 (thread)            segment 1 (thread)              segment 2 (thread)
//!  source → processors ═queue═▶ processors ═queue═▶ processors → sink
//!        ▲ seek                                                   ▲ pause, epoch gate
//!        └──────────────── PipelineHandle (any thread or task) ───┘
//! ```
//!
//! Control travels out of band (commands into a segment's inbox, flags read between
//! steps); its effects travel in band (epochs and events), so they are ordered with the
//! data:
//!
//! * **seek** starts a new epoch: every queue drops older entries at once, the terminal
//!   sink drops older data at once, and the source segment seeks and announces a
//!   [`StreamEvent::Discontinuity`](crate::item::StreamEvent::Discontinuity) so stateful
//!   nodes reset;
//! * **pause** stops the terminal segment; upstream fills its queues and parks on
//!   backpressure, losing nothing;
//! * **stop** fails every queue with [`ErrorKind::Cancelled`] so every blocked segment wakes
//!   and exits.

use std::{
    collections::BTreeMap,
    future::poll_fn,
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    task::Poll,
    time::Duration,
};

use moosicbox_audio_pipeline_models::{
    Epoch, ExecutorKind, MediaPos, NodeDescriptor, NodeId, NodeSnapshot, PipelineDescription,
    PipelineEvent, PipelineSnapshot, PipelineState, QueueDescription, QueueId, SegmentDescription,
    SegmentId,
};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use crate::{
    buffer::BlockPool,
    error::{ErrorKind, PipelineError, Result},
    events::{DEFAULT_EVENT_CAPACITY, EventBus, EventStream},
    node::{AsyncSource, Processor, SeekTarget, Sink, Source},
    queue::{BoundedQueue, unit_for},
    registry::{NodeEntry, NodeRegistry},
    segment::{
        Edge, EditOptions, InlineTap, ProcessorSlot, RunSummary, Segment, SinkNode, SinkSlot,
        SourceNode, SourceSlot, TapView, check_ports, edge_description, miswired,
    },
    stats::NodeStatsCell,
    sync::{Cell, Inbox},
    tap::{EdgeShared, Tap, TapOptions, TapPoint},
};

/// Pipeline-wide settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipelineOptions {
    /// Keep the pipeline alive after the end of stream so it can be sought again (playback
    /// sessions). Without it, segments exit at the end of stream (transcodes).
    pub linger: bool,
    /// Events retained for lagging subscribers.
    pub event_capacity: usize,
    /// Steps an async segment takes before yielding to its executor.
    pub async_budget: u32,
    /// Start paused: upstream fills its queues (pre-buffering) until
    /// [`PipelineHandle::resume`].
    pub start_paused: bool,
}

impl Default for PipelineOptions {
    fn default() -> Self {
        Self {
            linger: false,
            event_capacity: DEFAULT_EVENT_CAPACITY,
            async_budget: 32,
            start_paused: false,
        }
    }
}

enum PlanSource {
    Blocking(NodeId, Box<dyn Source>, NodeDescriptor),
    Async(NodeId, Box<dyn AsyncSource>, NodeDescriptor),
    Queue { capacity: u64 },
}

struct SegmentPlan {
    source: PlanSource,
    processors: Vec<(NodeId, Box<dyn Processor>, NodeDescriptor)>,
    executor: Option<ExecutorKind>,
}

/// Builds a pipeline: a source, processors, and queues splitting them into segments,
/// then a sink.
///
/// ```rust
/// use moosicbox_audio_pipeline::{
///     models::{ChannelLayout, PortKind, SampleFormat, StreamSpec},
///     nodes::{Gain, NullSink, Signal, ToneSource},
///     pipeline::PipelineBuilder,
/// };
///
/// # fn main() -> Result<(), moosicbox_audio_pipeline::PipelineError> {
/// let spec = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32);
/// let tone = ToneSource::new(spec, Signal::Sine { frequency: 440.0, amplitude: 0.5 }, 48_000)?;
///
/// let mut builder = PipelineBuilder::new(tone);
/// builder.queue(4_800); // decode on one thread, process on another; 100 ms between them
/// builder.push(Gain::new());
/// let handle = builder.start(NullSink::new(PortKind::Pcm))?;
/// let summary = handle.blocking().finished()?;
/// assert_eq!(summary.description.segments.len(), 2);
/// # Ok(())
/// # }
/// ```
pub struct PipelineBuilder {
    segments: Vec<SegmentPlan>,
    taps: BTreeMap<NodeId, Vec<InlineTap>>,
    next_node: u32,
    pool: BlockPool,
    options: PipelineOptions,
}

impl PipelineBuilder {
    /// A pipeline starting at a blocking `source` (node 0).
    #[must_use]
    pub fn new(source: impl Source) -> Self {
        let descriptor = source.descriptor();
        Self::with_first(PlanSource::Blocking(
            NodeId(0),
            Box::new(source),
            descriptor,
        ))
    }

    /// A pipeline starting at an async `source` (node 0), polled on the async runtime.
    #[must_use]
    pub fn new_async(source: impl AsyncSource) -> Self {
        let descriptor = source.descriptor();
        Self::with_first(PlanSource::Async(NodeId(0), Box::new(source), descriptor))
    }

    fn with_first(source: PlanSource) -> Self {
        Self {
            segments: vec![SegmentPlan {
                source,
                processors: vec![],
                executor: None,
            }],
            taps: BTreeMap::new(),
            next_node: 1,
            pool: BlockPool::default(),
            options: PipelineOptions::default(),
        }
    }

    /// Sets pipeline-wide options.
    #[must_use]
    pub const fn with_options(mut self, options: PipelineOptions) -> Self {
        self.options = options;
        self
    }

    /// Uses `pool` for every segment's blocks instead of a fresh one.
    #[must_use]
    pub fn with_pool(mut self, pool: BlockPool) -> Self {
        self.pool = pool;
        self
    }

    fn current(&mut self) -> &mut SegmentPlan {
        self.segments
            .last_mut()
            .expect("a builder always has a segment")
    }

    /// Appends a processor to the current segment, returning its id.
    pub fn push(&mut self, processor: impl Processor) -> NodeId {
        self.push_boxed(Box::new(processor))
    }

    /// Appends a boxed processor to the current segment, returning its id.
    pub fn push_boxed(&mut self, processor: Box<dyn Processor>) -> NodeId {
        let id = NodeId(self.next_node);
        self.next_node += 1;
        let descriptor = processor.descriptor();
        self.current().processors.push((id, processor, descriptor));
        id
    }

    /// Ends the current segment with a queue holding up to `capacity` cost units (frames
    /// for decoded audio, bytes otherwise) and starts a new segment fed by it.
    pub fn queue(&mut self, capacity: u64) -> QueueId {
        let id = QueueId(u32::try_from(self.segments.len() - 1).unwrap_or(u32::MAX));
        self.segments.push(SegmentPlan {
            source: PlanSource::Queue { capacity },
            processors: vec![],
            executor: None,
        });
        id
    }

    /// Runs the current segment on `executor` instead of the default (a dedicated thread,
    /// or the async runtime for an async source).
    pub fn executor(&mut self, executor: ExecutorKind) {
        self.current().executor = Some(executor);
    }

    /// Runs `tap` synchronously on every item leaving `node`.
    pub fn tap_after(&mut self, node: NodeId, tap: impl FnMut(TapView<'_>) + Send + 'static) {
        self.taps.entry(node).or_default().push(Box::new(tap));
    }

    /// Finishes the pipeline with `sink` and starts it.
    ///
    /// # Errors
    ///
    /// * If adjacent nodes' port kinds do not match, a segment between queues is empty, or
    ///   a tap names an unknown node
    /// * If an async or blocking-pool segment is started outside an async runtime
    /// * If an async source is put on a thread executor
    pub fn start(self, sink: impl Sink) -> Result<PipelineHandle> {
        self.start_boxed(Box::new(sink))
    }

    /// Finishes the pipeline with a boxed `sink` and starts it.
    ///
    /// # Errors
    ///
    /// * See [`PipelineBuilder::start`]
    #[allow(clippy::too_many_lines)]
    pub fn start_boxed(mut self, sink: Box<dyn Sink>) -> Result<PipelineHandle> {
        let sink_id = NodeId(self.next_node);
        let sink_descriptor = sink.descriptor();

        // Every node in order, and which segment each belongs to.
        let mut order: Vec<(NodeId, NodeDescriptor, usize)> = vec![];
        for (index, plan) in self.segments.iter().enumerate() {
            match &plan.source {
                PlanSource::Blocking(id, _, descriptor) | PlanSource::Async(id, _, descriptor) => {
                    order.push((*id, descriptor.clone(), index));
                }
                PlanSource::Queue { .. } => {
                    if plan.processors.is_empty() && index + 1 < self.segments.len() {
                        return Err(miswired(format!(
                            "segment {index} has no processors between its queues"
                        )));
                    }
                }
            }
            for (id, _, descriptor) in &plan.processors {
                order.push((*id, descriptor.clone(), index));
            }
        }
        let last_segment = self.segments.len() - 1;
        order.push((sink_id, sink_descriptor.clone(), last_segment));
        for node in self.taps.keys() {
            if !order[..order.len() - 1].iter().any(|(id, ..)| id == node) {
                return Err(miswired(format!("no node {} to tap after", node.0)));
            }
        }
        let kinds = check_ports(
            &order
                .iter()
                .map(|(id, descriptor, _)| (*id, descriptor))
                .collect::<Vec<_>>(),
        )?;

        let bus = Arc::new(EventBus::new(self.options.event_capacity));
        let registry = Arc::new(NodeRegistry::new(sink_id.0 + 1, Some(Arc::clone(&bus))));

        // One shared edge per connection; edges crossing a segment boundary get a queue.
        let mut queues: Vec<Arc<BoundedQueue>> = vec![];
        let mut edges: Vec<Arc<EdgeShared>> = vec![];
        for (index, window) in order.windows(2).enumerate() {
            let (from, to) = ((window[0].0, window[0].2), (window[1].0, window[1].2));
            let queue = if from.1 == to.1 {
                None
            } else {
                let PlanSource::Queue { capacity } = self.segments[to.1].source else {
                    unreachable!("every segment after the first is fed by a queue")
                };
                let id = QueueId(u32::try_from(queues.len()).unwrap_or(u32::MAX));
                queues.push(Arc::new(BoundedQueue::new(
                    id,
                    unit_for(kinds[index]),
                    capacity,
                )));
                Some(id)
            };
            let edge = Arc::new(EdgeShared::new(
                registry.allocate_edge(),
                from.0,
                to.0,
                kinds[index],
                queue,
                Some(Arc::clone(&bus)),
            ));
            registry.add_edge(Arc::clone(&edge));
            edges.push(edge);
        }

        let epoch = Arc::new(AtomicU64::new(0));
        let mut descriptions = vec![];
        let mut built = vec![];
        let mut sink = Some(sink);
        for (index, plan) in std::mem::take(&mut self.segments).into_iter().enumerate() {
            let executor = match (&plan.source, plan.executor) {
                (PlanSource::Async(..), None | Some(ExecutorKind::Async)) => ExecutorKind::Async,
                (PlanSource::Async(..), Some(other)) => {
                    return Err(miswired(format!(
                        "an async source cannot run on a {other:?} executor"
                    )));
                }
                (_, Some(ExecutorKind::Inline)) => {
                    return Err(miswired(
                        "inline segments are run by Segment::run_to_end, not a pipeline"
                            .to_string(),
                    ));
                }
                (_, Some(executor)) => executor,
                (_, None) => ExecutorKind::Thread,
            };

            let mut segment_edges = vec![];
            let source = match plan.source {
                PlanSource::Blocking(id, node, descriptor) => {
                    source_slot(id, SourceNode::Blocking(node), descriptor, &registry, index)
                }
                PlanSource::Async(id, node, descriptor) => {
                    source_slot(id, SourceNode::Async(node), descriptor, &registry, index)
                }
                PlanSource::Queue { .. } => {
                    let inbound = edges
                        .iter()
                        .find(|edge| {
                            edge.queue.is_some()
                                && order
                                    .iter()
                                    .any(|(id, _, segment)| *segment == index && *id == edge.to())
                        })
                        .ok_or_else(|| miswired(format!("segment {index} has no inbound queue")))?;
                    let queue_id = inbound
                        .queue
                        .ok_or_else(|| miswired(format!("segment {index} has no inbound queue")))?;
                    let queue = Arc::clone(&queues[queue_id.0 as usize]);
                    segment_edges.push(Edge::new(Arc::clone(inbound), vec![], false));
                    SourceSlot {
                        id: None,
                        node: SourceNode::Queue(queue),
                        descriptor: None,
                        stats: Arc::default(),
                    }
                }
            };

            let mut processors = vec![];
            for (id, node, descriptor) in plan.processors {
                let slot = ProcessorSlot::new(id, node, descriptor);
                registry.register(id, entry(&slot.descriptor, &slot.stats, index));
                processors.push(slot);
            }

            // The edges leaving this segment's nodes, in order.
            for edge in &edges {
                let leaves_here = order
                    .iter()
                    .any(|(id, _, segment)| *segment == index && *id == edge.from());
                if leaves_here {
                    let taps = self.taps.remove(&edge.from()).unwrap_or_default();
                    segment_edges.push(Edge::new(Arc::clone(edge), taps, true));
                }
            }

            let sink_slot = if index == last_segment {
                let stats = Arc::<NodeStatsCell>::default();
                registry.register(sink_id, entry(&sink_descriptor, &stats, index));
                SinkSlot {
                    id: Some(sink_id),
                    node: SinkNode::Node(
                        sink.take()
                            .ok_or_else(|| miswired("the sink was used twice".to_string()))?,
                    ),
                    descriptor: Some(sink_descriptor.clone()),
                    stats,
                    adapter: None,
                }
            } else {
                SinkSlot {
                    id: None,
                    node: SinkNode::Queue {
                        queue: Arc::clone(&queues[index]),
                        blocking: executor != ExecutorKind::Async,
                    },
                    descriptor: None,
                    stats: Arc::default(),
                    adapter: None,
                }
            };

            let segment_id = SegmentId(u32::try_from(index).unwrap_or(u32::MAX));
            let mut segment = Segment::assemble(
                source,
                processors,
                segment_edges,
                sink_slot,
                self.pool.clone(),
                segment_id,
                Arc::clone(&registry),
            );
            if index == last_segment {
                segment.set_gate(Arc::clone(&epoch));
            }
            descriptions.push(SegmentDescription {
                id: segment_id,
                executor,
                nodes: segment.nodes().into_iter().map(|(id, ..)| id).collect(),
            });
            built.push((segment, executor));
        }

        let needs_runtime = built
            .iter()
            .any(|(_, executor)| *executor != ExecutorKind::Thread);
        let runtime = if needs_runtime {
            Some(switchy_async::runtime::Handle::try_current().map_err(|_| {
                PipelineError::new(
                    ErrorKind::Unsupported,
                    "async and blocking-pool segments need a running async runtime",
                )
            })?)
        } else {
            None
        };

        let shared = Arc::new(Shared {
            epoch,
            paused: AtomicBool::new(self.options.start_paused),
            stopping: AtomicBool::new(false),
            state: Mutex::new(PipelineState::Ready),
            outcome: Arc::default(),
            exited: Arc::default(),
            live: AtomicUsize::new(built.len()),
            bus,
            inboxes: built.iter().map(|_| Arc::default()).collect(),
            queues,
            registry,
            segments: descriptions,
            options: self.options,
            threads: Mutex::new(vec![]),
        });
        shared.set_state(if self.options.start_paused {
            PipelineState::Paused
        } else {
            PipelineState::Running
        });

        let mut threads = vec![];
        for (index, (segment, executor)) in built.into_iter().enumerate() {
            let shared = Arc::clone(&shared);
            let name = format!("audio_pipeline: segment {index}");
            match executor {
                ExecutorKind::Thread => {
                    let thread = switchy_thread::thread::Builder::new()
                        .name(name)
                        .spawn(move || run_blocking(segment, index, &shared))
                        .map_err(PipelineError::from)?;
                    threads.push(thread);
                }
                ExecutorKind::Blocking | ExecutorKind::Async => {
                    let Some(runtime) = &runtime else {
                        return Err(miswired("no runtime for a runtime segment".to_string()));
                    };
                    // Detached: the segment reports its exit through the shared state.
                    if executor == ExecutorKind::Blocking {
                        drop(runtime.spawn_blocking_with_name(&name, move || {
                            run_blocking(segment, index, &shared);
                        }));
                    } else {
                        drop(runtime.spawn_with_name(&name, run_async(segment, index, shared)));
                    }
                }
                ExecutorKind::Inline => unreachable!("rejected above"),
            }
        }

        *shared
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = threads;

        Ok(PipelineHandle {
            inner: Arc::new(HandleInner { shared }),
        })
    }
}

fn entry(descriptor: &NodeDescriptor, stats: &Arc<NodeStatsCell>, segment: usize) -> NodeEntry {
    NodeEntry {
        descriptor: descriptor.clone(),
        stats: Arc::clone(stats),
        segment: SegmentId(u32::try_from(segment).unwrap_or(u32::MAX)),
        bypassed: false,
    }
}

fn source_slot(
    id: NodeId,
    node: SourceNode,
    descriptor: NodeDescriptor,
    registry: &NodeRegistry,
    segment: usize,
) -> SourceSlot {
    let stats = Arc::<NodeStatsCell>::default();
    registry.register(id, entry(&descriptor, &stats, segment));
    SourceSlot {
        id: Some(id),
        node,
        descriptor: Some(descriptor),
        stats,
    }
}

type SeekReply = Arc<Cell<Result<Option<MediaPos>>>>;
type EditReply = Arc<Cell<Result<Option<NodeId>>>>;

/// A live edit, applied by the segment owning its target.
enum EditOp {
    InsertAfter(NodeId, Box<dyn Processor>),
    InsertBefore(NodeId, Box<dyn Processor>),
    Remove(NodeId),
    Replace(NodeId, Box<dyn Processor>),
    Bypass(NodeId, bool),
}

impl EditOp {
    const fn target(&self) -> NodeId {
        match self {
            Self::InsertAfter(node, _)
            | Self::InsertBefore(node, _)
            | Self::Remove(node)
            | Self::Replace(node, _)
            | Self::Bypass(node, _) => *node,
        }
    }

    fn apply(self, segment: &mut Segment, options: EditOptions) -> Result<Option<NodeId>> {
        match self {
            Self::InsertAfter(at, node) => segment.insert_after(at, node, options).map(Some),
            Self::InsertBefore(at, node) => segment.insert_before(at, node, options).map(Some),
            Self::Remove(node) => segment.remove(node, options).map(|()| None),
            Self::Replace(node, with) => segment.replace(node, with, options).map(Some),
            Self::Bypass(node, bypassed) => segment.bypass(node, bypassed, options).map(|()| None),
        }
    }
}

enum Command {
    Seek {
        to: SeekTarget,
        epoch: Epoch,
        reply: SeekReply,
    },
    Edit {
        op: EditOp,
        options: EditOptions,
        reply: EditReply,
    },
}

struct Shared {
    epoch: Arc<AtomicU64>,
    paused: AtomicBool,
    stopping: AtomicBool,
    state: Mutex<PipelineState>,
    /// Set when the pipeline reaches the end of stream, fails, or is stopped; cleared when
    /// a lingering pipeline is sought again.
    outcome: Arc<Cell<Result<()>>>,
    /// Set when every segment has exited.
    exited: Arc<Cell<()>>,
    live: AtomicUsize,
    bus: Arc<EventBus>,
    inboxes: Vec<Arc<Inbox<Command>>>,
    queues: Vec<Arc<BoundedQueue>>,
    registry: Arc<NodeRegistry>,
    segments: Vec<SegmentDescription>,
    options: PipelineOptions,
    /// Dedicated segment threads, joined by blocking waiters so none outlives the wait.
    threads: Mutex<Vec<switchy_thread::thread::JoinHandle<()>>>,
}

impl Shared {
    fn state(&self) -> PipelineState {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Moves to `to` unless already in a final state (`Cancelled`/`Failed` stick).
    fn set_state(&self, to: PipelineState) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let from = *state;
        if from == to || matches!(from, PipelineState::Cancelled | PipelineState::Failed) {
            return;
        }
        *state = to;
        drop(state);
        self.bus.publish(PipelineEvent::StateChanged { from, to });
    }

    fn current_epoch(&self) -> Epoch {
        Epoch(self.epoch.load(Ordering::Acquire))
    }

    fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    const fn terminal_segment(&self) -> usize {
        self.inboxes.len() - 1
    }

    fn reached_end(&self, epoch: Epoch) {
        if epoch != self.current_epoch() {
            return;
        }
        self.bus.publish(PipelineEvent::EndOfStream);
        self.set_state(PipelineState::Finished);
        self.outcome.set(Ok(()));
    }

    fn fail(&self, error: &PipelineError) {
        if self.is_stopping() || error.is_cancelled() {
            return;
        }
        self.bus.publish(PipelineEvent::Failed {
            node: error.node,
            message: error.message.clone(),
        });
        self.set_state(PipelineState::Failed);
        self.outcome.replace(Some(Err(error.clone())));
        for queue in &self.queues {
            queue.fail(error.clone());
        }
        self.kick_all();
    }

    fn stop(&self) {
        if self.stopping.swap(true, Ordering::AcqRel) {
            return;
        }
        if !matches!(self.state(), PipelineState::Failed) {
            self.set_state(PipelineState::Cancelled);
            if !matches!(self.outcome.get(), Some(Ok(()))) {
                self.outcome.replace(Some(Err(PipelineError::cancelled())));
            }
        }
        for queue in &self.queues {
            queue.fail(PipelineError::cancelled());
        }
        for edge in self.registry.edges() {
            edge.close_taps();
        }
        self.kick_all();
    }

    fn kick_all(&self) {
        for inbox in &self.inboxes {
            inbox.kick();
        }
    }

    fn segment_exited(&self) {
        if self.live.fetch_sub(1, Ordering::AcqRel) == 1 {
            for edge in self.registry.edges() {
                edge.close_taps();
            }
            if self.outcome.get().is_none() {
                self.outcome.replace(Some(Err(PipelineError::cancelled())));
                self.set_state(PipelineState::Cancelled);
            }
            self.bus.close();
            self.exited.set(());
        }
    }

    fn handle_seek(&self, segment: &mut Segment, to: SeekTarget, epoch: Epoch, reply: &SeekReply) {
        let result = segment.seek(to, epoch);
        match &result {
            Ok(landed) => {
                if let Some(at) = landed {
                    self.bus.publish(PipelineEvent::Seeked { epoch, to: *at });
                }
                if matches!(self.state(), PipelineState::Finished) {
                    self.outcome.replace(None);
                    self.set_state(if self.is_paused() {
                        PipelineState::Paused
                    } else {
                        PipelineState::Running
                    });
                }
            }
            Err(error) if error.kind == ErrorKind::Unsupported => {}
            Err(error) => self.fail(error),
        }
        reply.set(result);
    }

    fn reject_commands(inbox: &Inbox<Command>, error: &PipelineError) {
        for command in inbox.drain() {
            match command {
                Command::Seek { reply, .. } => {
                    reply.set(Err(error.clone()));
                }
                Command::Edit { reply, .. } => {
                    reply.set(Err(error.clone()));
                }
            }
        }
    }

    /// Runs `command` on `segment` (between blocks).
    fn handle_command(&self, segment: &mut Segment, command: Command) {
        match command {
            Command::Seek { to, epoch, reply } => {
                self.handle_seek(segment, to, epoch, &reply);
            }
            Command::Edit { op, options, reply } => {
                reply.set(op.apply(segment, options));
            }
        }
    }
}

/// What a runner should do after looking at its segment and the shared flags.
enum Next {
    Step,
    Wait,
    Exit,
}

fn next_action(segment: &Segment, index: usize, shared: &Shared) -> Next {
    if shared.is_stopping() || matches!(shared.state(), PipelineState::Failed) {
        return Next::Exit;
    }
    if index == shared.terminal_segment() && shared.is_paused() {
        return Next::Wait;
    }
    if segment.is_finished() {
        if segment.has_queue_source() || !shared.options.linger {
            return Next::Exit;
        }
        return Next::Wait;
    }
    Next::Step
}

fn after_step(segment: &Segment, index: usize, shared: &Shared) {
    if index == shared.terminal_segment() && segment.take_end_of_stream() {
        shared.reached_end(segment.epoch());
    }
}

fn exit(segment: &Segment, index: usize, shared: &Shared) {
    if let Some(queue) = segment.outbound_queue() {
        queue.close();
    }
    Shared::reject_commands(
        &shared.inboxes[index],
        &PipelineError::new(ErrorKind::Closed, "the pipeline's source has exited"),
    );
    shared.segment_exited();
}

fn run_blocking(mut segment: Segment, index: usize, shared: &Shared) {
    let inbox = Arc::clone(&shared.inboxes[index]);
    loop {
        for command in inbox.drain() {
            shared.handle_command(&mut segment, command);
        }
        match next_action(&segment, index, shared) {
            Next::Exit => break,
            Next::Wait => {
                inbox.wait();
                continue;
            }
            Next::Step => {}
        }
        match segment.step() {
            Ok(_) => after_step(&segment, index, shared),
            Err(error) => {
                shared.fail(&error);
                break;
            }
        }
    }
    exit(&segment, index, shared);
}

async fn run_async(mut segment: Segment, index: usize, shared: Arc<Shared>) {
    let inbox = Arc::clone(&shared.inboxes[index]);
    let budget = shared.options.async_budget.max(1);
    poll_fn(|cx| {
        let mut steps = 0;
        loop {
            for command in inbox.drain() {
                shared.handle_command(&mut segment, command);
            }
            match next_action(&segment, index, &shared) {
                Next::Exit => return Poll::Ready(()),
                Next::Wait => {
                    if inbox.poll_ready(cx).is_pending() {
                        return Poll::Pending;
                    }
                    continue;
                }
                Next::Step => {}
            }
            match segment.poll_step(cx) {
                Poll::Ready(Ok(_)) => after_step(&segment, index, &shared),
                Poll::Ready(Err(error)) => {
                    shared.fail(&error);
                    return Poll::Ready(());
                }
                Poll::Pending => {
                    // Also wake for commands (seek, stop) while the source waits.
                    if inbox.poll_ready(cx).is_ready() {
                        continue;
                    }
                    return Poll::Pending;
                }
            }
            steps += 1;
            if steps >= budget {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
        }
    })
    .await;
    exit(&segment, index, &shared);
}

struct HandleInner {
    shared: Arc<Shared>,
}

impl Drop for HandleInner {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

/// Controls and observes a running pipeline from any thread or task. Clones share the
/// pipeline; when the last clone is dropped, the pipeline stops.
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
        self.shared().state()
    }

    /// The current epoch.
    #[must_use]
    pub fn epoch(&self) -> Epoch {
        self.shared().current_epoch()
    }

    /// Starts a seek and returns the cell its result lands in.
    fn begin_seek(&self, to: SeekTarget) -> SeekReply {
        let shared = self.shared();
        let reply = SeekReply::default();
        if shared.is_stopping() || shared.live.load(Ordering::Acquire) == 0 {
            reply.set(Err(PipelineError::new(
                ErrorKind::Closed,
                "the pipeline has stopped",
            )));
            return reply;
        }
        let epoch = Epoch(shared.epoch.fetch_add(1, Ordering::AcqRel) + 1);
        for queue in &shared.queues {
            queue.flush_before(epoch);
        }
        shared.inboxes[0].send(Command::Seek {
            to,
            epoch,
            reply: Arc::clone(&reply),
        });
        reply
    }

    /// Seeks to `to` from the start of the stream. Audio from before the seek stops at
    /// once (queues and the sink drop it); resolves with where the source landed.
    ///
    /// # Errors
    ///
    /// * If the source cannot seek, the seek fails, or the pipeline has stopped
    pub async fn seek(&self, to: Duration) -> Result<MediaPos> {
        self.seek_to(SeekTarget::Time(to)).await
    }

    /// Seeks to `to`; see [`PipelineHandle::seek`].
    ///
    /// # Errors
    ///
    /// * If the source cannot seek, the seek fails, or the pipeline has stopped
    pub async fn seek_to(&self, to: SeekTarget) -> Result<MediaPos> {
        let reply = self.begin_seek(to);
        landed(reply.wait_async().await)
    }

    fn begin_edit(&self, op: EditOp, options: EditOptions) -> EditReply {
        let shared = self.shared();
        let reply = EditReply::default();
        let target = op.target();
        let Some(entry) = shared.registry.get(target) else {
            reply.set(Err(miswired(format!("no node {}", target.0))));
            return reply;
        };
        if shared.is_stopping() || shared.live.load(Ordering::Acquire) == 0 {
            reply.set(Err(PipelineError::new(
                ErrorKind::Closed,
                "the pipeline has stopped",
            )));
            return reply;
        }
        let index = entry.segment.0 as usize;
        shared.inboxes[index].send(Command::Edit {
            op,
            options,
            reply: Arc::clone(&reply),
        });
        // A segment waiting for input handles the edit now instead of after its next item.
        if let Some(queue) = index.checked_sub(1).and_then(|i| shared.queues.get(i)) {
            queue.interrupt_consumer();
        }
        reply
    }

    /// Inserts `processor` right after node `at`, crossfading it in. Applied between
    /// blocks by the segment running `at`; resolves with the new node's id.
    ///
    /// # Errors
    ///
    /// * If `at` is unknown or a sink, the processor does not fit the edge, or it rejects
    ///   the format
    pub async fn insert_after(&self, at: NodeId, processor: impl Processor) -> Result<NodeId> {
        let reply = self.begin_edit(
            EditOp::InsertAfter(at, Box::new(processor)),
            EditOptions::default(),
        );
        edited(reply.wait_async().await)
    }

    /// Inserts `processor` right before node `at`; see [`PipelineHandle::insert_after`].
    ///
    /// # Errors
    ///
    /// * If `at` is unknown or a source, the processor does not fit the edge, or it rejects
    ///   the format
    pub async fn insert_before(&self, at: NodeId, processor: impl Processor) -> Result<NodeId> {
        let reply = self.begin_edit(
            EditOp::InsertBefore(at, Box::new(processor)),
            EditOptions::default(),
        );
        edited(reply.wait_async().await)
    }

    /// Removes processor `node`, crossfading it out.
    ///
    /// # Errors
    ///
    /// * If `node` is unknown or not a processor
    pub async fn remove(&self, node: NodeId) -> Result<()> {
        let reply = self.begin_edit(EditOp::Remove(node), EditOptions::default());
        reply.wait_async().await.map(|_| ())
    }

    /// Replaces processor `node` with `processor`, crossfading between them; resolves with
    /// the new node's id.
    ///
    /// # Errors
    ///
    /// * If `node` is unknown, the processors' ports differ, or the new one rejects the
    ///   format (the old one stays)
    pub async fn replace(&self, node: NodeId, processor: impl Processor) -> Result<NodeId> {
        let reply = self.begin_edit(
            EditOp::Replace(node, Box::new(processor)),
            EditOptions::default(),
        );
        edited(reply.wait_async().await)
    }

    /// Bypasses (or re-enables) processor `node`, crossfading.
    ///
    /// # Errors
    ///
    /// * If `node` is unknown or changes the kind of data
    pub async fn bypass(&self, node: NodeId, bypassed: bool) -> Result<()> {
        let reply = self.begin_edit(EditOp::Bypass(node, bypassed), EditOptions::default());
        reply.wait_async().await.map(|_| ())
    }

    /// Pauses at the sink: upstream fills its queues and waits, losing nothing.
    pub fn pause(&self) {
        let shared = self.shared();
        if !shared.paused.swap(true, Ordering::AcqRel)
            && matches!(shared.state(), PipelineState::Running)
        {
            shared.set_state(PipelineState::Paused);
        }
    }

    /// Resumes after [`PipelineHandle::pause`].
    pub fn resume(&self) {
        let shared = self.shared();
        if shared.paused.swap(false, Ordering::AcqRel) {
            if matches!(shared.state(), PipelineState::Paused) {
                shared.set_state(PipelineState::Running);
            }
            shared.inboxes[shared.terminal_segment()].kick();
        }
    }

    /// Stops the pipeline and waits for every segment to exit.
    pub async fn stop(&self) {
        self.shared().stop();
        self.shared().exited.wait_async().await;
    }

    /// Resolves when the pipeline reaches the end of stream (with every node's final
    /// counters), fails, or is stopped.
    ///
    /// # Errors
    ///
    /// * The pipeline's error, or [`ErrorKind::Cancelled`] if it was stopped
    pub async fn finished(&self) -> Result<RunSummary> {
        self.shared().outcome.wait_async().await?;
        Ok(self.summary())
    }

    /// Events from now on.
    #[must_use]
    pub fn events(&self) -> EventStream {
        self.shared().bus.subscribe()
    }

    /// Every event still retained, then new ones.
    #[must_use]
    pub fn events_from_start(&self) -> EventStream {
        self.shared().bus.subscribe_from_start()
    }

    /// Attaches an async tap at `at`.
    ///
    /// # Errors
    ///
    /// * If no edge matches `at`
    pub fn tap(&self, at: TapPoint, options: TapOptions) -> Result<Tap> {
        let edge = self
            .shared()
            .registry
            .edges()
            .into_iter()
            .find(|edge| match at {
                TapPoint::After(node) => edge.from() == node,
                TapPoint::Before(node) => edge.to() == node,
                TapPoint::Edge(id) => edge.id == id,
            })
            .ok_or_else(|| miswired(format!("no edge at {at:?}")))?;
        Ok(edge.attach(options))
    }

    /// Everything measurable, as of now (reads counters; takes no segment locks).
    #[must_use]
    pub fn snapshot(&self) -> PipelineSnapshot {
        let shared = self.shared();
        PipelineSnapshot {
            state: shared.state(),
            epoch: shared.current_epoch(),
            nodes: self.node_snapshots(),
            queues: shared
                .queues
                .iter()
                .map(|queue| (queue.id(), queue.stats()))
                .collect(),
            clock: None,
        }
    }

    fn node_snapshots(&self) -> BTreeMap<NodeId, NodeSnapshot> {
        self.shared().registry.snapshot()
    }

    /// The pipeline's shape: nodes, edges with negotiated formats, segments with their
    /// executors, and queues.
    #[must_use]
    pub fn describe(&self) -> PipelineDescription {
        let shared = self.shared();
        PipelineDescription {
            nodes: shared.registry.descriptors(),
            edges: shared
                .registry
                .edges()
                .iter()
                .map(|edge| edge_description(edge))
                .collect(),
            segments: shared
                .segments
                .iter()
                .map(|segment| SegmentDescription {
                    nodes: shared.registry.segment_nodes(segment.id),
                    ..segment.clone()
                })
                .collect(),
            queues: shared
                .queues
                .iter()
                .map(|queue| {
                    let stats = queue.stats();
                    (
                        queue.id(),
                        QueueDescription {
                            id: queue.id(),
                            unit: stats.unit,
                            capacity: stats.capacity,
                        },
                    )
                })
                .collect(),
        }
    }

    fn summary(&self) -> RunSummary {
        RunSummary {
            nodes: self.node_snapshots(),
            description: self.describe(),
        }
    }

    /// The same controls for blocking callers.
    #[must_use]
    pub const fn blocking(&self) -> BlockingPipelineHandle<'_> {
        BlockingPipelineHandle { handle: self }
    }
}

fn edited(result: Result<Option<NodeId>>) -> Result<NodeId> {
    result?.ok_or_else(|| PipelineError::new(ErrorKind::Internal, "an insert produced no node"))
}

fn landed(result: Result<Option<MediaPos>>) -> Result<MediaPos> {
    result?.ok_or_else(|| {
        PipelineError::new(
            ErrorKind::Unsupported,
            "an async source reports its landing position in band",
        )
    })
}

/// [`PipelineHandle`] controls for code that is not async.
#[derive(Debug, Clone, Copy)]
pub struct BlockingPipelineHandle<'a> {
    handle: &'a PipelineHandle,
}

impl BlockingPipelineHandle<'_> {
    /// Seeks to `to`, blocking until the source landed.
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::seek`]
    pub fn seek(&self, to: Duration) -> Result<MediaPos> {
        self.seek_to(SeekTarget::Time(to))
    }

    /// Seeks to `to`, blocking until the source landed.
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::seek`]
    pub fn seek_to(&self, to: SeekTarget) -> Result<MediaPos> {
        landed(self.handle.begin_seek(to).wait())
    }

    /// Inserts `processor` after `at`; see [`PipelineHandle::insert_after`].
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::insert_after`]
    pub fn insert_after(&self, at: NodeId, processor: impl Processor) -> Result<NodeId> {
        self.insert_after_with(at, Box::new(processor), EditOptions::default())
    }

    /// Inserts `processor` after `at` with explicit edit options.
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::insert_after`]
    pub fn insert_after_with(
        &self,
        at: NodeId,
        processor: Box<dyn Processor>,
        options: EditOptions,
    ) -> Result<NodeId> {
        edited(
            self.handle
                .begin_edit(EditOp::InsertAfter(at, processor), options)
                .wait(),
        )
    }

    /// Inserts `processor` before `at`; see [`PipelineHandle::insert_before`].
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::insert_before`]
    pub fn insert_before(&self, at: NodeId, processor: impl Processor) -> Result<NodeId> {
        edited(
            self.handle
                .begin_edit(
                    EditOp::InsertBefore(at, Box::new(processor)),
                    EditOptions::default(),
                )
                .wait(),
        )
    }

    /// Removes `node`; see [`PipelineHandle::remove`].
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::remove`]
    pub fn remove(&self, node: NodeId) -> Result<()> {
        self.handle
            .begin_edit(EditOp::Remove(node), EditOptions::default())
            .wait()
            .map(|_| ())
    }

    /// Replaces `node`; see [`PipelineHandle::replace`].
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::replace`]
    pub fn replace(&self, node: NodeId, processor: impl Processor) -> Result<NodeId> {
        edited(
            self.handle
                .begin_edit(
                    EditOp::Replace(node, Box::new(processor)),
                    EditOptions::default(),
                )
                .wait(),
        )
    }

    /// Bypasses or re-enables `node`; see [`PipelineHandle::bypass`].
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::bypass`]
    pub fn bypass(&self, node: NodeId, bypassed: bool) -> Result<()> {
        self.handle
            .begin_edit(EditOp::Bypass(node, bypassed), EditOptions::default())
            .wait()
            .map(|_| ())
    }

    /// Stops the pipeline, blocking until every segment exited.
    pub fn stop(&self) {
        self.handle.shared().stop();
        self.wait_exited();
    }

    /// Blocks until the pipeline finishes, fails, or is stopped.
    ///
    /// # Errors
    ///
    /// * See [`PipelineHandle::finished`]
    pub fn finished(&self) -> Result<RunSummary> {
        self.handle.shared().outcome.wait()?;
        Ok(self.handle.summary())
    }

    /// Blocks until every segment has exited (and every segment thread has returned).
    pub fn wait_exited(&self) {
        let shared = self.handle.shared();
        let () = shared.exited.wait();
        let threads = std::mem::take(
            &mut *shared
                .threads
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for thread in threads {
            let _ = thread.join();
        }
    }
}
