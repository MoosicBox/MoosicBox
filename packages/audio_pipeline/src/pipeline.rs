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
    reader::{BlockingByteReader, UpstreamSeek},
    registry::{NodeEntry, NodeRegistry},
    rt::SinkClock,
    segment::{
        Edge, EditOptions, InlineTap, ProcessorSlot, RunSummary, Segment, SinkNode, SinkSlot,
        SourceNode, SourceSlot, TapView, TeeOutput, check_ports, edge_description, miswired,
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
    /// How often a device sink's clock is read into `Progress`, `TrackStarted`,
    /// `TrackEnded`, and `Underrun` events.
    pub clock_interval: Duration,
}

impl Default for PipelineOptions {
    fn default() -> Self {
        Self {
            linger: false,
            event_capacity: DEFAULT_EVENT_CAPACITY,
            async_budget: 32,
            start_paused: false,
            clock_interval: Duration::from_millis(100),
        }
    }
}

enum PlanSource {
    Blocking(NodeId, Box<dyn Source>, NodeDescriptor),
    Async(NodeId, Box<dyn AsyncSource>, NodeDescriptor),
    Queue {
        capacity: u64,
    },
    Branch(BranchOptions),
    /// A source reading the previous segment's bytes through a [`BlockingByteReader`].
    Reader {
        id: NodeId,
        source: Box<dyn Source>,
        descriptor: NodeDescriptor,
        queue: Arc<BoundedQueue>,
        link: Arc<SeekLink>,
    },
}

struct SegmentPlan {
    source: PlanSource,
    processors: Vec<(NodeId, Box<dyn Processor>, NodeDescriptor)>,
    executor: Option<ExecutorKind>,
}

/// What a branch does when it cannot keep up with the trunk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BranchPolicy {
    /// The trunk waits for the branch: lossless, the slowest branch sets the pace.
    #[default]
    Block,
    /// The branch's oldest queued audio is dropped: it never slows the trunk or the other
    /// branches.
    DropOldest,
}

/// How a branch is fed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchOptions {
    /// The branch queue's capacity in cost units (frames for decoded audio).
    pub capacity: u64,
    /// What happens when the branch falls behind.
    pub policy: BranchPolicy,
    /// If the branch fails, detach it (announcing
    /// [`PipelineEvent::BranchDetached`]) and keep the rest of the pipeline running,
    /// instead of failing the whole pipeline.
    pub detach_on_failure: bool,
}

impl BranchOptions {
    /// A blocking branch with `capacity` that fails the pipeline if it fails.
    #[must_use]
    pub const fn new(capacity: u64) -> Self {
        Self {
            capacity,
            policy: BranchPolicy::Block,
            detach_on_failure: false,
        }
    }
}

/// Identifies a branch while building.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BranchId(usize);

enum Tail {
    Sink(Box<dyn Sink>),
    Branches(Vec<(BranchId, Box<dyn Sink>)>),
}

/// A segment's place in a path of nodes: (node, descriptor, segment index).
type PathNode = (NodeId, NodeDescriptor, usize);

/// Builds a pipeline: a source, processors, and queues splitting them into segments,
/// then a sink, or a tee into several branches each ending in its own sink.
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
    branches: Vec<SegmentPlan>,
    tee: Option<NodeId>,
    misuse: Option<String>,
    taps: BTreeMap<NodeId, Vec<InlineTap>>,
    next_node: u32,
    pool: BlockPool,
    options: PipelineOptions,
    label: Option<String>,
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
            branches: vec![],
            tee: None,
            misuse: None,
            taps: BTreeMap::new(),
            next_node: 1,
            pool: BlockPool::default(),
            options: PipelineOptions::default(),
            label: None,
        }
    }

    /// Sets pipeline-wide options.
    #[must_use]
    pub const fn with_options(mut self, options: PipelineOptions) -> Self {
        self.options = options;
        self
    }

    /// Lists the started pipeline in the process-wide [`PipelineRegistry`] under `label`
    /// (what it is for), where the HTTP API and admin pages find it, for as long as it is
    /// alive.
    ///
    /// [`PipelineRegistry`]: crate::live::PipelineRegistry
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Uses `pool` for every segment's blocks instead of a fresh one.
    #[must_use]
    pub fn with_pool(mut self, pool: BlockPool) -> Self {
        self.pool = pool;
        self
    }

    const fn allocate(&mut self) -> NodeId {
        let id = NodeId(self.next_node);
        self.next_node += 1;
        id
    }

    fn trunk_closed(&mut self, what: &str) -> bool {
        if self.tee.is_some() {
            self.misuse
                .get_or_insert_with(|| format!("{what} after the trunk was split into branches"));
            return true;
        }
        false
    }

    /// Appends a processor to the current trunk segment, returning its id.
    pub fn push(&mut self, processor: impl Processor) -> NodeId {
        self.push_boxed(Box::new(processor))
    }

    /// Appends a boxed processor to the current trunk segment, returning its id.
    pub fn push_boxed(&mut self, processor: Box<dyn Processor>) -> NodeId {
        let id = self.allocate();
        if self.trunk_closed("push") {
            return id;
        }
        let descriptor = processor.descriptor();
        if let Some(segment) = self.segments.last_mut() {
            segment.processors.push((id, processor, descriptor));
        }
        id
    }

    /// Ends the current trunk segment with a queue holding up to `capacity` cost units
    /// (frames for decoded audio, bytes otherwise) and starts a new segment fed by it.
    pub fn queue(&mut self, capacity: u64) -> QueueId {
        let id = QueueId(u32::try_from(self.segments.len() - 1).unwrap_or(u32::MAX));
        if !self.trunk_closed("queue") {
            self.segments.push(SegmentPlan {
                source: PlanSource::Queue { capacity },
                processors: vec![],
                executor: None,
            });
        }
        id
    }

    /// Ends the current trunk segment with a byte queue of `capacity` bytes and starts a new
    /// segment whose source reads those bytes through a [`BlockingByteReader`] (typically a
    /// demuxer). The reader's seeks restart the upstream byte source, so a time seek turns
    /// into an HTTP range request or a file seek. Returns the new source's id.
    pub fn reader<S: Source>(
        &mut self,
        capacity: u64,
        make: impl FnOnce(BlockingByteReader) -> S,
    ) -> NodeId {
        let id = self.allocate();
        if self.trunk_closed("reader") {
            return id;
        }
        let queue = Arc::new(BoundedQueue::new(
            QueueId(u32::try_from(self.segments.len() - 1).unwrap_or(u32::MAX)),
            moosicbox_audio_pipeline_models::CostUnit::Bytes,
            capacity,
        ));
        let link = Arc::new(SeekLink::default());
        let reader = BlockingByteReader::new(
            Arc::clone(&queue),
            Some(Arc::clone(&link) as Arc<dyn UpstreamSeek>),
        );
        let source = make(reader);
        let mut descriptor = source.descriptor();
        // It reads the upstream bytes: its input port is the byte queue.
        descriptor.input = Some(moosicbox_audio_pipeline_models::PortKind::Bytes);
        self.segments.push(SegmentPlan {
            source: PlanSource::Reader {
                id,
                source: Box::new(source),
                descriptor,
                queue,
                link,
            },
            processors: vec![],
            executor: None,
        });
        id
    }

    /// Runs the current trunk segment on `executor` instead of the default (a dedicated
    /// thread, or the async runtime for an async source).
    pub fn executor(&mut self, executor: ExecutorKind) {
        if !self.trunk_closed("executor")
            && let Some(segment) = self.segments.last_mut()
        {
            segment.executor = Some(executor);
        }
    }

    /// Splits the trunk here: adds a branch fed by its own queue. The trunk ends in a tee
    /// that copies everything to every branch; each branch runs on its own executor and ends
    /// in its own sink (see [`PipelineBuilder::start_branches`]).
    pub fn branch(&mut self, options: BranchOptions) -> BranchId {
        if self.tee.is_none() {
            self.tee = Some(self.allocate());
        }
        self.branches.push(SegmentPlan {
            source: PlanSource::Branch(options),
            processors: vec![],
            executor: None,
        });
        BranchId(self.branches.len() - 1)
    }

    /// Appends a processor to `branch`, returning its id.
    pub fn push_to(&mut self, branch: BranchId, processor: impl Processor) -> NodeId {
        let id = self.allocate();
        let processor: Box<dyn Processor> = Box::new(processor);
        let descriptor = processor.descriptor();
        match self.branches.get_mut(branch.0) {
            Some(plan) => plan.processors.push((id, processor, descriptor)),
            None => {
                self.misuse
                    .get_or_insert_with(|| format!("no branch {}", branch.0));
            }
        }
        id
    }

    /// Runs `branch` on `executor` instead of a dedicated thread.
    pub fn branch_executor(&mut self, branch: BranchId, executor: ExecutorKind) {
        if let Some(plan) = self.branches.get_mut(branch.0) {
            plan.executor = Some(executor);
        }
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
    /// * If the trunk was split into branches (use [`PipelineBuilder::start_branches`])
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
    pub fn start_boxed(self, sink: Box<dyn Sink>) -> Result<PipelineHandle> {
        self.start_graph(Tail::Sink(sink))
    }

    /// Finishes every branch with its sink and starts the pipeline.
    ///
    /// # Errors
    ///
    /// * If a branch has no sink or more than one, or there are no branches
    /// * See [`PipelineBuilder::start`]
    pub fn start_branches(self, sinks: Vec<(BranchId, Box<dyn Sink>)>) -> Result<PipelineHandle> {
        self.start_graph(Tail::Branches(sinks))
    }

    #[allow(clippy::too_many_lines)]
    fn start_graph(mut self, tail: Tail) -> Result<PipelineHandle> {
        if let Some(misuse) = self.misuse.take() {
            return Err(miswired(misuse));
        }
        let trunk_len = self.segments.len();
        let trunk_last = trunk_len - 1;

        // Sinks, by the segment they end.
        let mut sinks: BTreeMap<usize, (NodeId, Box<dyn Sink>, NodeDescriptor)> = BTreeMap::new();
        // The device clocks of the sinks playing to devices (the first is the primary).
        let mut clocks: Vec<(NodeId, SinkClock)> = vec![];
        match tail {
            Tail::Sink(sink) => {
                if self.tee.is_some() {
                    return Err(miswired(
                        "a pipeline split into branches is started with start_branches".into(),
                    ));
                }
                let id = self.allocate();
                let descriptor = sink.descriptor();
                clocks.extend(sink.clock().map(|clock| (id, clock)));
                sinks.insert(trunk_last, (id, sink, descriptor));
            }
            Tail::Branches(list) => {
                if self.branches.is_empty() {
                    return Err(miswired("start_branches needs at least one branch".into()));
                }
                for (branch, sink) in list {
                    if branch.0 >= self.branches.len() {
                        return Err(miswired(format!("no branch {}", branch.0)));
                    }
                    let id = self.allocate();
                    let descriptor = sink.descriptor();
                    clocks.extend(sink.clock().map(|clock| (id, clock)));
                    if sinks
                        .insert(trunk_len + branch.0, (id, sink, descriptor))
                        .is_some()
                    {
                        return Err(miswired(format!("branch {} has two sinks", branch.0)));
                    }
                }
                if sinks.len() != self.branches.len() {
                    return Err(miswired("every branch needs a sink".into()));
                }
            }
        }
        let mut plans = std::mem::take(&mut self.segments);
        plans.append(&mut self.branches);

        // The trunk path, then one path per branch (starting at the tee).
        let mut trunk: Vec<PathNode> = vec![];
        for (index, plan) in plans.iter().enumerate().take(trunk_len) {
            match &plan.source {
                PlanSource::Blocking(id, _, descriptor)
                | PlanSource::Async(id, _, descriptor)
                | PlanSource::Reader { id, descriptor, .. } => {
                    trunk.push((*id, descriptor.clone(), index));
                }
                PlanSource::Queue { .. } | PlanSource::Branch(_) => {
                    if plan.processors.is_empty() && index != trunk_last {
                        return Err(miswired(format!(
                            "segment {index} has no processors between its queues"
                        )));
                    }
                }
            }
            for (id, _, descriptor) in &plan.processors {
                trunk.push((*id, descriptor.clone(), index));
            }
        }
        let tee = self.tee.map(|id| {
            let kind = trunk
                .last()
                .and_then(|(_, descriptor, _)| descriptor.output)
                .unwrap_or(moosicbox_audio_pipeline_models::PortKind::Pcm);
            let descriptor = NodeDescriptor::new(
                "tee",
                moosicbox_audio_pipeline_models::NodeKind::Processor,
                Some(kind),
                Some(kind),
            )
            .with_config("branches", &(plans.len() - trunk_len));
            (id, descriptor)
        });
        let mut paths: Vec<Vec<PathNode>> = vec![];
        if let Some((id, descriptor)) = &tee {
            {
                let mut path = trunk;
                path.push((*id, descriptor.clone(), trunk_last));
                paths.push(path);
                for (index, plan) in plans.iter().enumerate().skip(trunk_len) {
                    let mut path = vec![(*id, descriptor.clone(), trunk_last)];
                    for (node, _, node_descriptor) in &plan.processors {
                        path.push((*node, node_descriptor.clone(), index));
                    }
                    let (sink, _, sink_descriptor) = &sinks[&index];
                    path.push((*sink, sink_descriptor.clone(), index));
                    paths.push(path);
                }
            }
        } else {
            let mut path = trunk;
            let (sink, _, sink_descriptor) = &sinks[&trunk_last];
            path.push((*sink, sink_descriptor.clone(), trunk_last));
            paths.push(path);
        }
        for node in self.taps.keys() {
            let tappable = paths
                .iter()
                .any(|path| path[..path.len() - 1].iter().any(|(id, ..)| id == node));
            if !tappable {
                return Err(miswired(format!("no node {} to tap after", node.0)));
            }
        }

        let bus = Arc::new(EventBus::new(self.options.event_capacity));
        let registry = Arc::new(NodeRegistry::new(self.next_node, Some(Arc::clone(&bus))));
        let tee_id = tee.as_ref().map(|(id, _)| *id);

        // One shared edge per connection; edges crossing a segment boundary get a queue.
        let mut queues: Vec<Arc<BoundedQueue>> = vec![];
        let mut inbound: BTreeMap<usize, (usize, Arc<EdgeShared>)> = BTreeMap::new();
        let mut outbound: BTreeMap<usize, usize> = BTreeMap::new();
        let mut tee_outputs = vec![];
        let mut edges: Vec<Arc<EdgeShared>> = vec![];
        for path in &paths {
            let kinds = check_ports(
                &path
                    .iter()
                    .map(|(id, descriptor, _)| (*id, descriptor))
                    .collect::<Vec<_>>(),
            )?;
            for (index, window) in path.windows(2).enumerate() {
                let (from, to) = ((window[0].0, window[0].2), (window[1].0, window[1].2));
                let crossing = (from.1 != to.1).then(|| {
                    let id = QueueId(u32::try_from(queues.len()).unwrap_or(u32::MAX));
                    let queue = match &plans[to.1].source {
                        PlanSource::Reader { queue, .. } => Arc::clone(queue),
                        PlanSource::Queue { capacity } => {
                            Arc::new(BoundedQueue::new(id, unit_for(kinds[index]), *capacity))
                        }
                        PlanSource::Branch(options) => Arc::new(BoundedQueue::new(
                            id,
                            unit_for(kinds[index]),
                            options.capacity,
                        )),
                        PlanSource::Blocking(..) | PlanSource::Async(..) => {
                            unreachable!("a node source starts the pipeline")
                        }
                    };
                    queues.push(queue);
                    (queues.len() - 1, queues[queues.len() - 1].id())
                });
                let edge = Arc::new(EdgeShared::new(
                    registry.allocate_edge(),
                    from.0,
                    to.0,
                    kinds[index],
                    crossing.map(|(_, id)| id),
                    Some(Arc::clone(&bus)),
                ));
                registry.add_edge(Arc::clone(&edge));
                if let Some((queue, _)) = crossing {
                    inbound.insert(to.1, (queue, Arc::clone(&edge)));
                    if Some(from.0) == tee_id {
                        let PlanSource::Branch(options) = plans[to.1].source else {
                            unreachable!("a tee feeds branches")
                        };
                        tee_outputs.push(TeeOutput {
                            queue: Arc::clone(&queues[queue]),
                            edge: Arc::clone(&edge),
                            policy: options.policy,
                            detach: options.detach_on_failure,
                            alive: true,
                        });
                    } else {
                        outbound.insert(from.1, queue);
                    }
                }
                edges.push(edge);
            }
        }

        let epoch = Arc::new(AtomicU64::new(0));
        let mut descriptions = vec![];
        let mut built = vec![];
        let mut detachable = vec![];
        let mut sink_ids = vec![];
        let mut readers = vec![];
        let mut tee_outputs = Some(tee_outputs);
        for (index, plan) in plans.into_iter().enumerate() {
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
            detachable.push(matches!(
                plan.source,
                PlanSource::Branch(BranchOptions {
                    detach_on_failure: true,
                    ..
                })
            ));

            let mut segment_edges = vec![];
            let source = match plan.source {
                PlanSource::Blocking(id, node, descriptor) => {
                    source_slot(id, SourceNode::Blocking(node), descriptor, &registry, index)
                }
                PlanSource::Async(id, node, descriptor) => {
                    source_slot(id, SourceNode::Async(node), descriptor, &registry, index)
                }
                PlanSource::Reader {
                    id,
                    source,
                    descriptor,
                    queue,
                    link,
                } => {
                    readers.push((index, queue, link));
                    source_slot(
                        id,
                        SourceNode::Blocking(source),
                        descriptor,
                        &registry,
                        index,
                    )
                }
                PlanSource::Queue { .. } | PlanSource::Branch(_) => {
                    let (queue, edge) = inbound
                        .get(&index)
                        .ok_or_else(|| miswired(format!("segment {index} has no inbound queue")))?;
                    segment_edges.push(Edge::new(Arc::clone(edge), vec![], false));
                    SourceSlot {
                        id: None,
                        node: SourceNode::Queue(Arc::clone(&queues[*queue])),
                        descriptor: None,
                        stats: Arc::default(),
                    }
                }
            };

            let mut processors = vec![];
            let mut members = vec![];
            for (id, node, descriptor) in plan.processors {
                let slot = ProcessorSlot::new(id, node, descriptor);
                registry.register(id, entry(&slot.descriptor, &slot.stats, index));
                members.push(id);
                processors.push(slot);
            }
            if let SourceNode::Blocking(_) | SourceNode::Async(_) = &source.node
                && let Some(id) = source.id
            {
                members.insert(0, id);
            }

            // The edges leaving this segment's nodes, in path order (the tee's own edges are
            // fed by the tee).
            for edge in &edges {
                if members.contains(&edge.from()) && Some(edge.from()) != tee_id {
                    let taps = self.taps.remove(&edge.from()).unwrap_or_default();
                    segment_edges.push(Edge::new(Arc::clone(edge), taps, true));
                }
            }

            let sink_slot = if let Some((id, sink, descriptor)) = sinks.remove(&index) {
                let stats = Arc::<NodeStatsCell>::default();
                registry.register(id, entry(&descriptor, &stats, index));
                sink_ids.push(Some(id));
                SinkSlot {
                    id: Some(id),
                    node: SinkNode::Node(sink),
                    descriptor: Some(descriptor),
                    stats,
                    adapter: None,
                }
            } else if let (Some((id, descriptor)), true) = (&tee, index == trunk_last) {
                let stats = Arc::<NodeStatsCell>::default();
                registry.register(*id, entry(descriptor, &stats, index));
                sink_ids.push(None);
                SinkSlot {
                    id: Some(*id),
                    node: SinkNode::Tee(tee_outputs.take().unwrap_or_default()),
                    descriptor: Some(descriptor.clone()),
                    stats,
                    adapter: None,
                }
            } else {
                sink_ids.push(None);
                let queue = outbound
                    .get(&index)
                    .ok_or_else(|| miswired(format!("segment {index} has no outbound queue")))?;
                SinkSlot {
                    id: None,
                    node: SinkNode::Queue {
                        queue: Arc::clone(&queues[*queue]),
                        blocking: executor != ExecutorKind::Async,
                        overflow: std::collections::VecDeque::new(),
                    },
                    descriptor: None,
                    stats: Arc::default(),
                    adapter: None,
                }
            };
            let terminal = matches!(sink_slot.node, SinkNode::Node(_));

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
            if terminal {
                segment.set_gate(Arc::clone(&epoch));
            }
            descriptions.push(SegmentDescription {
                id: segment_id,
                executor,
                nodes: segment.nodes().into_iter().map(|(id, ..)| id).collect(),
            });
            built.push((segment, executor));
        }
        // Time seeks go to the most downstream trunk segment whose source is a node.
        let seek_segment = (0..trunk_len)
            .rev()
            .find(|index| !built[*index].0.has_queue_source())
            .unwrap_or(0);
        let mut reader_inbound = vec![None; built.len()];
        for (index, queue, _) in &readers {
            reader_inbound[*index] = Some(Arc::clone(queue));
        }
        let terminals: Vec<usize> = sink_ids
            .iter()
            .enumerate()
            .filter(|(_, sink)| sink.is_some())
            .map(|(index, _)| index)
            .collect();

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

        let inbound_queues = built
            .iter()
            .map(|(segment, _)| segment.inbound_queue())
            .collect();
        let shared = Arc::new(Shared {
            epoch,
            terminals,
            detachable,
            sink_ids,
            inbound_queues,
            seek_segment,
            reader_inbound,
            ended: Mutex::new(std::collections::BTreeSet::new()),
            detached: Mutex::new(std::collections::BTreeSet::new()),
            paused: AtomicBool::new(self.options.start_paused),
            continuing: AtomicBool::new(false),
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
            clocks,
        });
        if self.options.start_paused {
            for (_, clock) in &shared.clocks {
                clock.pause();
            }
        }
        for (index, queue, link) in readers {
            link.bind(Arc::downgrade(&shared), index - 1, queue);
        }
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

        if !shared.clocks.is_empty() {
            let monitor = Arc::clone(&shared);
            threads.push(
                switchy_thread::thread::Builder::new()
                    .name("audio_pipeline: clock monitor".to_string())
                    .spawn(move || monitor_clock(&monitor))
                    .map_err(PipelineError::from)?,
            );
        }

        *shared
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = threads;

        let handle = PipelineHandle {
            inner: Arc::new(HandleInner {
                shared,
                live_id: std::sync::OnceLock::new(),
            }),
        };
        if let Some(label) = self.label.take() {
            crate::live::PipelineRegistry::global().register(&handle, label);
        }
        Ok(handle)
    }
}

/// Reads the device clock into events until the pipeline has exited: `TrackStarted` and
/// `TrackEnded` when the audible track changes, `Progress` as the played position moves,
/// and `Underrun` when the device ran dry. The only way playback position leaves the
/// device (K14, K15).
fn monitor_clock(shared: &Shared) {
    let mut track = None;
    let mut played = None;
    let mut underruns = 0;
    let mut ended = false;
    let mut followed = None;
    loop {
        let done = shared.exited.get().is_some();
        // Progress comes from the primary output, or the next one once that was detached.
        let Some((node, clock)) = shared.followed_clock() else {
            return;
        };
        if followed.replace(*node) != Some(*node) {
            underruns = clock.stats().underruns;
        }
        let stats = clock.stats();
        // In order: a new track starting (ending the one before), the position played,
        // then the end of the stream.
        if !stats.ended
            && let Some(current) = stats.track
            && track != Some(current)
        {
            if let Some(previous) = track {
                shared
                    .bus
                    .publish(PipelineEvent::TrackEnded { track: previous });
            }
            shared
                .bus
                .publish(PipelineEvent::TrackStarted { track: current });
            track = Some(current);
        }
        if stats.played != played {
            if let (Some(current), Some(position)) = (track, stats.played) {
                shared.bus.publish(PipelineEvent::Progress {
                    track: current,
                    position,
                });
            }
            played = stats.played;
        }
        if stats.ended && !ended {
            // Played to the end of the stream (a lingering session stays alive): the last
            // track ended, and the next play of any track starts afresh.
            if let Some(last) = track.take() {
                shared
                    .bus
                    .publish(PipelineEvent::TrackEnded { track: last });
            }
        }
        ended = stats.ended;
        if stats.underruns > underruns {
            underruns = stats.underruns;
            shared.bus.publish(PipelineEvent::Underrun {
                node: *node,
                total: underruns,
            });
        }
        if done {
            // Played to the end: the last track ended.
            if let Some(ended) = track
                && matches!(shared.outcome.get(), Some(Ok(())))
            {
                shared
                    .bus
                    .publish(PipelineEvent::TrackEnded { track: ended });
            }
            return;
        }
        switchy_thread::thread::sleep(shared.options.clock_interval);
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

/// A reader's way back to its byte source, bound when the pipeline starts.
#[derive(Default)]
struct SeekLink {
    target: std::sync::OnceLock<(std::sync::Weak<Shared>, usize, Arc<BoundedQueue>)>,
    epochs: AtomicU64,
}

impl SeekLink {
    fn bind(&self, shared: std::sync::Weak<Shared>, upstream: usize, queue: Arc<BoundedQueue>) {
        let _ = self.target.set((shared, upstream, queue));
    }
}

impl UpstreamSeek for SeekLink {
    fn seek_bytes(&self, offset: u64) -> Result<Epoch> {
        let (shared, upstream, queue) = self.target.get().ok_or_else(|| {
            PipelineError::new(ErrorKind::Unsupported, "the pipeline has not started")
        })?;
        let shared = shared
            .upgrade()
            .ok_or_else(|| PipelineError::new(ErrorKind::Closed, "the pipeline is gone"))?;
        let epoch = Epoch(self.epochs.fetch_add(1, Ordering::AcqRel) + 1);
        queue.flush_before(epoch);
        let reply = SeekReply::default();
        shared.send(
            *upstream,
            Command::Seek {
                to: SeekTarget::Byte(offset),
                epoch,
                internal: true,
                reply: Arc::clone(&reply),
            },
        );
        reply.wait()?;
        Ok(epoch)
    }
}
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
        /// A reader repositioning its byte source: no events, no state change.
        internal: bool,
        reply: SeekReply,
    },
    Edit {
        op: EditOp,
        options: EditOptions,
        reply: EditReply,
    },
    /// The source has more to play after its end.
    Continue,
}

struct Shared {
    epoch: Arc<AtomicU64>,
    /// Segments ending in a sink node.
    terminals: Vec<usize>,
    /// Per segment: a branch that is detached instead of failing the pipeline.
    detachable: Vec<bool>,
    /// Per segment: its sink node, if it ends in one.
    sink_ids: Vec<Option<NodeId>>,
    /// Per segment: the queue feeding it, if any.
    inbound_queues: Vec<Option<Arc<BoundedQueue>>>,
    /// The segment time seeks go to.
    seek_segment: usize,
    /// Per segment: the byte queue its reader source consumes, if it has one.
    reader_inbound: Vec<Option<Arc<BoundedQueue>>>,
    /// Terminals that consumed the current epoch's end of stream.
    ended: Mutex<std::collections::BTreeSet<usize>>,
    /// Branches that failed and were detached.
    detached: Mutex<std::collections::BTreeSet<usize>>,
    paused: AtomicBool,
    /// A [`Command::Continue`] is on its way: the end just reached isn't the end.
    continuing: AtomicBool,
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
    /// The device sinks and their clocks (the first is the primary, which progress follows).
    clocks: Vec<(NodeId, SinkClock)>,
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

    /// The device progress is read from.
    fn followed_clock(&self) -> Option<&(NodeId, SinkClock)> {
        self.clocks
            .iter()
            .find(|(_, clock)| !clock.is_closed())
            .or_else(|| self.clocks.first())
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

    fn is_terminal(&self, index: usize) -> bool {
        self.terminals.contains(&index)
    }

    /// Whether every terminal still attached has ended the current epoch.
    fn all_ended(&self) -> bool {
        let ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        let detached = self.detached.lock().unwrap_or_else(PoisonError::into_inner);
        self.terminals
            .iter()
            .all(|terminal| ended.contains(terminal) || detached.contains(terminal))
    }

    fn reached_end(&self, index: usize, epoch: Epoch) {
        if epoch != self.current_epoch() || self.continuing.load(Ordering::Acquire) {
            return;
        }
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(index);
        if self.all_ended() {
            self.bus.publish(PipelineEvent::EndOfStream);
            self.set_state(PipelineState::Finished);
            self.outcome.set(Ok(()));
        }
    }

    /// Fails the pipeline, or detaches segment `index` if it is a detachable branch.
    fn fail_from(&self, index: usize, error: &PipelineError) {
        if self.is_stopping() || error.is_cancelled() {
            return;
        }
        if self.detachable.get(index).copied().unwrap_or(false) {
            let all_detached = {
                let mut detached = self.detached.lock().unwrap_or_else(PoisonError::into_inner);
                detached.insert(index);
                let all = self
                    .terminals
                    .iter()
                    .all(|terminal| detached.contains(terminal));
                drop(detached);
                all
            };
            if !all_detached {
                if let Some(queue) = self.inbound_queues.get(index).and_then(Option::as_ref) {
                    queue.fail(error.clone());
                }
                if let Some(sink) = self.sink_ids.get(index).copied().flatten() {
                    // Its device is let go, and another one's progress followed
                    for (_, clock) in self.clocks.iter().filter(|(node, _)| *node == sink) {
                        clock.close();
                    }
                    self.bus.publish(PipelineEvent::BranchDetached {
                        sink,
                        message: error.message.clone(),
                    });
                }
                if self.all_ended() {
                    self.bus.publish(PipelineEvent::EndOfStream);
                    self.set_state(PipelineState::Finished);
                    self.outcome.set(Ok(()));
                }
                return;
            }
        }
        self.fail(error);
    }

    /// Fails the pipeline with `error`. The first failure is the one reported: failing
    /// fails every queue, so the nodes downstream of the one that failed fail in turn
    /// (a demuxer whose bytes stopped arriving), and their errors are consequences, not
    /// the cause.
    fn fail(&self, error: &PipelineError) {
        if self.is_stopping() || error.is_cancelled() {
            return;
        }
        let from = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let from = *state;
            if from == PipelineState::Failed {
                return;
            }
            if from != PipelineState::Cancelled {
                *state = PipelineState::Failed;
            }
            from
        };
        // Whoever hears of it finds the error
        self.outcome.replace(Some(Err(error.clone())));
        self.bus.publish(PipelineEvent::Failed {
            node: error.node,
            message: error.message.clone(),
        });
        if from != PipelineState::Cancelled {
            self.bus.publish(PipelineEvent::StateChanged {
                from,
                to: PipelineState::Failed,
            });
        }
        for (_, clock) in &self.clocks {
            clock.close();
        }
        for queue in &self.queues {
            queue.fail(error.clone());
        }
        self.kick_all();
    }

    fn stop(&self) {
        if self.stopping.swap(true, Ordering::AcqRel) {
            return;
        }
        for (_, clock) in &self.clocks {
            clock.close();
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

    /// Runs again after the end of stream.
    fn revive(&self) {
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        if matches!(self.state(), PipelineState::Finished) {
            self.outcome.replace(None);
            self.set_state(if self.is_paused() {
                PipelineState::Paused
            } else {
                PipelineState::Running
            });
        }
    }

    fn handle_seek(&self, segment: &mut Segment, to: SeekTarget, epoch: Epoch, reply: &SeekReply) {
        let result = segment.seek(to, epoch);
        match &result {
            Ok(landed) => {
                if let Some(at) = landed {
                    self.bus.publish(PipelineEvent::Seeked { epoch, to: *at });
                }
                self.revive();
            }
            Err(error) if error.kind == ErrorKind::Unsupported => {}
            Err(error) => self.fail(error),
        }
        reply.set(result);
    }

    /// Hands `command` to the runner of segment `index`, or answers it if that has exited.
    fn send(&self, index: usize, command: Command) {
        if let Err(command) = self.inboxes[index].send(command) {
            Self::reject(command);
        }
    }

    /// Answers a command that no runner will handle.
    fn reject(command: Command) {
        let error = PipelineError::new(ErrorKind::Closed, "the pipeline's source has exited");
        match command {
            Command::Seek { reply, .. } => {
                reply.set(Err(error));
            }
            Command::Edit { reply, .. } => {
                reply.set(Err(error));
            }
            Command::Continue => {}
        }
    }

    /// Runs `command` on `segment` (between blocks).
    fn handle_command(&self, segment: &mut Segment, command: Command) {
        match command {
            Command::Seek {
                to,
                epoch,
                internal: true,
                reply,
            } => {
                reply.set(segment.seek(to, epoch));
            }
            Command::Seek {
                to, epoch, reply, ..
            } => {
                self.handle_seek(segment, to, epoch, &reply);
            }
            Command::Edit { op, options, reply } => {
                reply.set(op.apply(segment, options));
            }
            Command::Continue => {
                segment.continue_stream();
                self.continuing.store(false, Ordering::Release);
                self.revive();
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
    if shared.is_terminal(index) && shared.is_paused() {
        return Next::Wait;
    }
    if segment.is_finished() {
        let feeds_reader = shared
            .reader_inbound
            .get(index + 1)
            .and_then(Option::as_ref);
        if let Some(queue) = feeds_reader {
            // Its reader may still seek back; it exits once the reader is gone.
            return if queue.is_closed() {
                Next::Exit
            } else {
                Next::Wait
            };
        }
        if segment.has_queue_source() || !shared.options.linger {
            return Next::Exit;
        }
        return Next::Wait;
    }
    Next::Step
}

fn after_step(segment: &Segment, index: usize, shared: &Shared) {
    if shared.is_terminal(index) && segment.take_end_of_stream() {
        shared.reached_end(index, segment.epoch());
    }
}

fn exit(segment: &Segment, index: usize, shared: &Shared) {
    for queue in segment.outbound_queues() {
        queue.close();
    }
    if let Some(queue) = shared.reader_inbound.get(index).and_then(Option::as_ref) {
        // The byte source upstream lingers for this reader's seeks; release it.
        queue.fail(PipelineError::cancelled());
        if let Some(upstream) = index.checked_sub(1) {
            shared.inboxes[upstream].kick();
        }
    }
    for command in shared.inboxes[index].close() {
        Shared::reject(command);
    }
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
                shared.fail_from(index, &error);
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
                    shared.fail_from(index, &error);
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

pub(crate) struct HandleInner {
    shared: Arc<Shared>,
    /// The id in the process-wide registry, once listed there.
    live_id: std::sync::OnceLock<moosicbox_audio_pipeline_models::PipelineId>,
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

    /// The pipeline's id in the process-wide [`PipelineRegistry`], if it is listed there
    /// (see [`PipelineBuilder::with_label`]).
    ///
    /// [`PipelineRegistry`]: crate::live::PipelineRegistry
    #[must_use]
    pub fn live_id(&self) -> Option<moosicbox_audio_pipeline_models::PipelineId> {
        self.inner.live_id.get().copied()
    }

    pub(crate) fn downgrade(&self) -> switchy_thread::sync::Weak<HandleInner> {
        Arc::downgrade(&self.inner)
    }

    pub(crate) fn upgrade(inner: &switchy_thread::sync::Weak<HandleInner>) -> Option<Self> {
        inner.upgrade().map(|inner| Self { inner })
    }

    pub(crate) fn set_live_id(&self, id: moosicbox_audio_pipeline_models::PipelineId) {
        let _ = self.inner.live_id.set(id);
    }

    /// The error the pipeline failed with, if it has failed (without waiting).
    #[must_use]
    pub fn failure(&self) -> Option<PipelineError> {
        match self.shared().outcome.get() {
            Some(Err(error)) if !error.is_cancelled() => Some(error),
            _ => None,
        }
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
    pub(crate) fn begin_seek(&self, to: SeekTarget) -> SeekReply {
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
        // The device drops what it holds now: a seek is heard at once (as silence until the
        // new position arrives), not after the buffered audio plays out.
        for (_, clock) in &shared.clocks {
            clock.flush(epoch);
        }
        // Flush what is downstream of the seeking segment (upstream queues carry bytes in
        // their own epochs, flushed by the reader's own seeks).
        for queue in shared
            .inbound_queues
            .iter()
            .skip(shared.seek_segment + 1)
            .flatten()
        {
            queue.flush_before(epoch);
        }
        shared.send(
            shared.seek_segment,
            Command::Seek {
                to,
                epoch,
                internal: false,
                reply: Arc::clone(&reply),
            },
        );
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

    /// Pulls from the source again after it ended, without a seek: what it now has goes
    /// right after what it played (a track added to a queue whose last track is still
    /// being heard).
    pub fn continue_stream(&self) {
        let shared = self.shared();
        if shared.is_stopping() || shared.live.load(Ordering::Acquire) == 0 {
            return;
        }
        shared.continuing.store(true, Ordering::Release);
        shared.send(shared.seek_segment, Command::Continue);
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
        shared.send(
            index,
            Command::Edit {
                op,
                options,
                reply: Arc::clone(&reply),
            },
        );
        // A segment waiting for input, or for room downstream (its consumer paused),
        // handles the edit now instead of after its next item.
        if let Some(queue) = shared.inbound_queues.get(index).and_then(Option::as_ref) {
            queue.interrupt_consumer();
        }
        if let Some(queue) = shared
            .inbound_queues
            .get(index + 1)
            .and_then(Option::as_ref)
        {
            queue.interrupt_producer();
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
        for (_, clock) in &shared.clocks {
            clock.pause();
        }
        if !shared.paused.swap(true, Ordering::AcqRel)
            && matches!(shared.state(), PipelineState::Running)
        {
            shared.set_state(PipelineState::Paused);
        }
    }

    /// Resumes after [`PipelineHandle::pause`].
    pub fn resume(&self) {
        let shared = self.shared();
        for (_, clock) in &shared.clocks {
            clock.resume();
        }
        if shared.paused.swap(false, Ordering::AcqRel) {
            if matches!(shared.state(), PipelineState::Paused) {
                shared.set_state(PipelineState::Running);
            }
            for terminal in &shared.terminals {
                shared.inboxes[*terminal].kick();
            }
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
            clock: shared.followed_clock().map(|(_, clock)| clock.stats()),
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
