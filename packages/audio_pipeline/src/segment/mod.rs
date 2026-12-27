//! Segments: a source, processors, and a sink run synchronously on one executor.
//!
//! Inside a segment, data moves by direct calls through an [`Emitter`]: no channels, no
//! locks, no copies. The emitter also stamps data with the current epoch, runs the taps on
//! each edge, keeps each node's counters, negotiates formats as format events pass, and
//! attributes errors to the node that raised them.
//!
//! A segment's source is a node ([`Source`] or [`AsyncSource`]) or the queue from the
//! previous segment; its sink is a node ([`Sink`]) or the queue to the next segment.

use std::{
    cell::Cell,
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicU64, Ordering},
    task::{Context, Poll},
};

use moosicbox_audio_pipeline_models::{
    EdgeDescription, Epoch, ExecutorKind, MediaPos, NodeDescriptor, NodeId, NodeKind, NodeSnapshot,
    PipelineDescription, PortKind, SegmentDescription, SegmentId,
};
use switchy_thread::sync::Arc;

mod edit;

pub use edit::EditOptions;

use crate::{
    adapter::Adapter,
    buffer::BlockPool,
    error::{ErrorKind, PipelineError, Result},
    item::{Data, FormatInfo, Item, StreamEvent},
    node::{AsyncSource, Negotiated, Processor, Pull, SeekTarget, Sink, Source, SourceCaps},
    queue::{BoundedQueue, Popped},
    registry::{NodeEntry, NodeRegistry},
    stats::NodeStatsCell,
    tap::EdgeShared,
};

/// What an inline tap sees: a borrowed item on its edge.
#[derive(Debug, Clone, Copy)]
pub enum TapView<'a> {
    /// Data passing the edge.
    Data(&'a Data),
    /// An event passing the edge.
    Event(&'a StreamEvent),
}

/// An observer run synchronously, in the segment, for every item on an edge. It must be
/// cheap: it runs on the audio path.
pub type InlineTap = Box<dyn FnMut(TapView<'_>) + Send>;

pub(crate) struct Edge {
    shared: Arc<EdgeShared>,
    format: Option<FormatInfo>,
    taps: Vec<InlineTap>,
    /// Whether this side of the edge publishes formats and feeds taps (false on the
    /// consuming side of a queue, so a cross-segment edge is observed once).
    observe: bool,
}

impl Edge {
    pub(crate) fn new(shared: Arc<EdgeShared>, taps: Vec<InlineTap>, observe: bool) -> Self {
        Self {
            shared,
            format: None,
            taps,
            observe,
        }
    }
}

pub(crate) enum SourceNode {
    Blocking(Box<dyn Source>),
    Async(Box<dyn AsyncSource>),
    Queue(Arc<BoundedQueue>),
}

pub(crate) struct SourceSlot {
    pub(crate) id: Option<NodeId>,
    pub(crate) node: SourceNode,
    pub(crate) descriptor: Option<NodeDescriptor>,
    pub(crate) stats: Arc<NodeStatsCell>,
}

pub(crate) struct ProcessorSlot {
    pub(crate) id: NodeId,
    pub(crate) node: Box<dyn Processor>,
    pub(crate) descriptor: NodeDescriptor,
    pub(crate) stats: Arc<NodeStatsCell>,
    /// Converters the runtime put in front of the node during negotiation.
    pub(crate) adapter: Option<Adapter>,
    /// Bypassed: data and formats pass straight through.
    pub(crate) bypassed: bool,
    /// Removed but still in place until the next block boundary (acts bypassed).
    pub(crate) removed: bool,
    /// A crossfade in progress after a live edit.
    pub(crate) transition: Option<edit::Transition>,
}

impl ProcessorSlot {
    pub(crate) fn new(id: NodeId, node: Box<dyn Processor>, descriptor: NodeDescriptor) -> Self {
        Self {
            id,
            node,
            descriptor,
            stats: Arc::default(),
            adapter: None,
            bypassed: false,
            removed: false,
            transition: None,
        }
    }

    /// Whether the slot passes everything through untouched.
    const fn passes_through(&self) -> bool {
        (self.bypassed || self.removed) && self.transition.is_none()
    }
}

/// One branch fed by a tee.
pub(crate) struct TeeOutput {
    pub(crate) queue: Arc<BoundedQueue>,
    pub(crate) edge: Arc<EdgeShared>,
    pub(crate) policy: crate::pipeline::BranchPolicy,
    pub(crate) detach: bool,
    pub(crate) alive: bool,
}

pub(crate) enum SinkNode {
    Node(Box<dyn Sink>),
    /// Copies everything to several branches' queues.
    Tee(Vec<TeeOutput>),
    /// The queue to the next segment; `blocking` producers wait for room, async ones
    /// reserve room before pulling.
    Queue {
        queue: Arc<BoundedQueue>,
        blocking: bool,
        /// Output produced while a command interrupted a wait for room (at most one
        /// pull's worth), sent before the segment pulls again.
        overflow: std::collections::VecDeque<(Epoch, Item)>,
    },
}

pub(crate) struct SinkSlot {
    pub(crate) id: Option<NodeId>,
    pub(crate) node: SinkNode,
    pub(crate) descriptor: Option<NodeDescriptor>,
    pub(crate) stats: Arc<NodeStatsCell>,
    /// Converters the runtime put in front of the sink during negotiation.
    pub(crate) adapter: Option<Adapter>,
}

/// One step in this many is timed for the busy counters (see [`Segment::step`]): reading
/// the clock costs a system call on machines without a usable TSC, which per block would
/// dominate cheap nodes.
pub(crate) const TIMED_STEP_INTERVAL: u64 = 16;

/// Nanoseconds since `start`; 0 for an untimed step.
fn elapsed_nanos(start: Option<std::time::Instant>) -> u64 {
    start.map_or(0, |start| {
        u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
    })
}

/// Pushes a node's output into the rest of its segment.
pub struct Emitter<'a> {
    producer: &'a NodeStatsCell,
    edges: &'a mut [Edge],
    slots: &'a mut [ProcessorSlot],
    sink: &'a mut SinkSlot,
    pool: &'a BlockPool,
    current: &'a Cell<Option<NodeId>>,
    eos: &'a Cell<bool>,
    gate: Option<&'a AtomicU64>,
    registry: &'a NodeRegistry,
    segment: SegmentId,
    epoch: Epoch,
    downstream_nanos: u64,
    /// Whether this step is timed (one in [`TIMED_STEP_INTERVAL`]).
    timed: bool,
}

/// An emitter for the node after `$self`'s producer: the remaining edges and slots, the
/// same sink and segment state. A macro (not a method) so the borrows stay field-disjoint.
macro_rules! child_emitter {
    ($self:ident, $producer:expr, $slots:expr) => {
        Emitter {
            producer: $producer,
            edges: &mut $self.edges[1..],
            slots: $slots,
            sink: &mut *$self.sink,
            pool: $self.pool,
            current: $self.current,
            eos: $self.eos,
            gate: $self.gate,
            registry: $self.registry,
            segment: $self.segment,
            epoch: $self.epoch,
            downstream_nanos: 0,
            timed: $self.timed,
        }
    };
}

impl Emitter<'_> {
    /// The segment's block pool, for allocating output blocks.
    #[must_use]
    pub const fn pool(&self) -> &BlockPool {
        self.pool
    }

    /// The producing node's counters (for recording recovered errors).
    #[must_use]
    pub const fn stats(&self) -> &NodeStatsCell {
        self.producer
    }

    /// Announces `event` to those who watch the pipeline.
    pub(crate) fn publish(&self, event: moosicbox_audio_pipeline_models::PipelineEvent) {
        if let Some(bus) = self.registry.bus() {
            bus.publish(event);
        }
    }

    /// The epoch of the data being emitted.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// The negotiated format of the edge this emitter writes to, once known.
    #[must_use]
    pub const fn format(&self) -> Option<&FormatInfo> {
        self.edges[0].format.as_ref()
    }

    /// Sends `data` downstream, returning once every downstream node has handled it.
    ///
    /// The data is stamped with the current epoch; a terminal sink drops data from an
    /// epoch older than the pipeline's current one (a seek happened meanwhile).
    ///
    /// # Errors
    ///
    /// * If `data` is not the kind of data this edge carries
    /// * If a downstream node fails (the error names that node)
    pub fn emit(&mut self, mut data: Data) -> Result<()> {
        data.set_epoch(self.epoch);
        {
            let edge = &mut self.edges[0];
            if data.port_kind() != edge.shared.kind {
                return Err(PipelineError::new(
                    ErrorKind::Internal,
                    format!(
                        "emitted {:?} on a {:?} edge",
                        data.port_kind(),
                        edge.shared.kind
                    ),
                ));
            }
            if edge.observe {
                for tap in &mut edge.taps {
                    tap(TapView::Data(&data));
                }
                if edge.shared.has_taps() {
                    edge.shared.offer_data(&data, self.pool);
                }
            }
        }
        self.producer.record_out(&data);

        let timed = self.timed;
        let start = timed.then(switchy_time::instant_now);
        let result = if let Some((next, slots)) = self.slots.split_first_mut() {
            let previous = self.current.replace(Some(next.id));
            let epoch = self.epoch;
            let pool = self.pool;
            let mut child = child_emitter!(self, &next.stats, slots);
            let call_start = timed.then(switchy_time::instant_now);
            let mut converting = 0;
            let result = if next.passes_through() {
                child.emit(data)
            } else if next.transition.is_some() {
                edit::through_transition(
                    &mut next.transition,
                    &mut next.node,
                    &mut next.bypassed,
                    &mut next.removed,
                    data,
                    pool,
                    epoch,
                    &mut child,
                )
            } else {
                match (&mut next.adapter, data) {
                    (Some(adapter), Data::Pcm(block)) => {
                        let adapter_id = adapter.id();
                        let adapter_stats = Arc::clone(adapter.stats());
                        adapter_stats.record_block_in(&block);
                        let convert_start = timed.then(switchy_time::instant_now);
                        let converted = adapter.run(block, pool);
                        converting = elapsed_nanos(convert_start);
                        if timed {
                            adapter_stats.record_call(converting);
                        }
                        match converted {
                            Ok(blocks) => {
                                let mut result = Ok(());
                                for mut block in blocks.drain(..) {
                                    block.set_epoch(epoch);
                                    let data = Data::Pcm(block);
                                    adapter_stats.record_out(&data);
                                    next.stats.record_in(&data);
                                    result = next.node.process(data, &mut child);
                                    if result.is_err() {
                                        break;
                                    }
                                }
                                result
                            }
                            Err(error) => Err(error.at(adapter_id)),
                        }
                    }
                    (_, data) => {
                        next.stats.record_in(&data);
                        next.node.process(data, &mut child)
                    }
                }
            };
            let downstream = child.downstream_nanos;
            if timed {
                next.stats.record_call(
                    elapsed_nanos(call_start)
                        .saturating_sub(downstream)
                        .saturating_sub(converting),
                );
            }
            self.current.set(previous);
            result.map_err(|e| e.at(next.id))
        } else {
            self.deliver(Item::Data(data))
        };
        self.downstream_nanos = self.downstream_nanos.saturating_add(elapsed_nanos(start));
        result
    }

    /// Sends an in-band event downstream. A [`StreamEvent::Format`] is negotiated with the
    /// next node, which forwards its own output format; other events go to the next node's
    /// [`Processor::on_event`].
    ///
    /// # Errors
    ///
    /// * If a format event's kind does not match this edge
    /// * If the next node rejects the format
    /// * If a downstream node fails (the error names that node)
    pub fn emit_event(&mut self, event: StreamEvent) -> Result<()> {
        {
            let edge = &mut self.edges[0];
            if let StreamEvent::Format(info) = &event {
                if info.format.port_kind() != edge.shared.kind {
                    return Err(PipelineError::new(
                        ErrorKind::Internal,
                        format!(
                            "announced a {:?} format on a {:?} edge",
                            info.format.port_kind(),
                            edge.shared.kind
                        ),
                    ));
                }
                edge.format = Some(info.clone());
                if edge.observe {
                    edge.shared.set_format(&info.format);
                }
            }
            if edge.observe {
                for tap in &mut edge.taps {
                    tap(TapView::Event(&event));
                }
                if edge.shared.has_taps() {
                    edge.shared.offer_event(&event);
                }
            }
        }

        let timed = self.timed;
        let start = timed.then(switchy_time::instant_now);
        let result = if let Some((next, slots)) = self.slots.split_first_mut() {
            let previous = self.current.replace(Some(next.id));
            let (epoch, pool, registry, segment) =
                (self.epoch, self.pool, self.registry, self.segment);
            // Any event ends a crossfade at once (formats, seeks, and the end of stream are
            // not crossfaded).
            edit::finish_now(&mut next.transition, &mut next.bypassed, &mut next.removed);
            let passes_through = next.passes_through();
            let mut child = child_emitter!(self, &next.stats, slots);
            let call_start = timed.then(switchy_time::instant_now);
            let result = match &event {
                _ if passes_through => child.emit_event(event.clone()),
                StreamEvent::Format(info) => {
                    // Audio the old converters still hold belongs before the new format.
                    let flushed = flush_adapter(&mut next.adapter, pool, epoch, |data| {
                        next.stats.record_in(&data);
                        next.node.process(data, &mut child)
                    });
                    let node = &mut next.node;
                    flushed
                        .and_then(|()| {
                            negotiate_slot(
                                &next.descriptor.name,
                                |input| node.negotiate(input),
                                &mut next.adapter,
                                next.id,
                                segment,
                                info,
                                registry,
                            )
                        })
                        .and_then(|output| child.emit_event(StreamEvent::Format(output)))
                }
                StreamEvent::EndOfStream | StreamEvent::Retract { .. } => {
                    flush_adapter(&mut next.adapter, pool, epoch, |data| {
                        next.stats.record_in(&data);
                        next.node.process(data, &mut child)
                    })
                    .and_then(|()| next.node.on_event(&event, &mut child))
                }
                StreamEvent::Discontinuity { .. } => {
                    if let Some(adapter) = &mut next.adapter {
                        adapter.reset();
                    }
                    next.node.on_event(&event, &mut child)
                }
                StreamEvent::Track(_) => next.node.on_event(&event, &mut child),
            };
            let downstream = child.downstream_nanos;
            if timed {
                next.stats
                    .record_call(elapsed_nanos(call_start).saturating_sub(downstream));
            }
            self.current.set(previous);
            result.map_err(|e| e.at(next.id))
        } else {
            self.deliver(Item::Event(event))
        };
        self.downstream_nanos = self.downstream_nanos.saturating_add(elapsed_nanos(start));
        result
    }

    /// Hands an item to the segment's sink (a node or the outbound queue).
    fn deliver(&mut self, item: Item) -> Result<()> {
        let sink = &mut *self.sink;
        let previous = self.current.replace(sink.id);
        let timed = self.timed;
        let call_start = timed.then(switchy_time::instant_now);
        let result = match &mut sink.node {
            SinkNode::Tee(outputs) => tee(outputs, item, self.pool, self.epoch),
            SinkNode::Queue {
                queue,
                blocking,
                overflow,
            } => {
                if *blocking {
                    // Once interrupted, the rest of this pull's output waits behind it.
                    if overflow.is_empty() {
                        queue
                            .push_interruptible(self.epoch, item)
                            .map(|rest| overflow.extend(rest.map(|item| (self.epoch, item))))
                    } else {
                        overflow.push_back((self.epoch, item));
                        Ok(())
                    }
                } else {
                    queue.push_now(self.epoch, item)
                }
            }
            SinkNode::Node(node) => match item {
                Item::Data(data) => {
                    let stale = self
                        .gate
                        .is_some_and(|gate| data.epoch().0 < gate.load(Ordering::Acquire));
                    if stale {
                        Ok(())
                    } else {
                        consume_data(
                            node.as_mut(),
                            &mut sink.adapter,
                            &sink.stats,
                            data,
                            self.pool,
                            self.epoch,
                        )
                    }
                }
                Item::Event(StreamEvent::Format(info)) => {
                    let epoch = self.epoch;
                    let stats = &sink.stats;
                    let flushed = flush_adapter(&mut sink.adapter, self.pool, epoch, |data| {
                        stats.record_in(&data);
                        node.consume(Item::Data(data))
                    });
                    let name = sink
                        .descriptor
                        .as_ref()
                        .map_or_else(|| "sink".to_string(), |d| d.name.clone());
                    flushed
                        .and_then(|()| {
                            negotiate_slot(
                                &name,
                                |input| node.negotiate(input),
                                &mut sink.adapter,
                                sink.id.unwrap_or(NodeId(u32::MAX)),
                                self.segment,
                                &info,
                                self.registry,
                            )
                        })
                        .and_then(|output| node.consume(Item::Event(StreamEvent::Format(output))))
                }
                Item::Event(event) => {
                    let mut result = Ok(());
                    match &event {
                        StreamEvent::EndOfStream | StreamEvent::Retract { .. } => {
                            let stats = &sink.stats;
                            result =
                                flush_adapter(&mut sink.adapter, self.pool, self.epoch, |data| {
                                    stats.record_in(&data);
                                    node.consume(Item::Data(data))
                                });
                            self.eos.set(matches!(event, StreamEvent::EndOfStream));
                        }
                        StreamEvent::Discontinuity { .. } => {
                            if let Some(adapter) = &mut sink.adapter {
                                adapter.reset();
                            }
                            self.eos.set(false);
                        }
                        _ => {}
                    }
                    result.and_then(|()| node.consume(Item::Event(event)))
                }
            },
        };
        if timed {
            sink.stats.record_call(elapsed_nanos(call_start));
        }
        self.current.set(previous);
        match sink.id {
            Some(id) => result.map_err(|e| e.at(id)),
            None => result,
        }
    }
}

/// Copies `item` to every live branch, observing each branch edge.
fn tee(outputs: &mut [TeeOutput], item: Item, pool: &BlockPool, epoch: Epoch) -> Result<()> {
    let live: Vec<usize> = (0..outputs.len()).filter(|i| outputs[*i].alive).collect();
    let Some(&last) = live.last() else {
        return Ok(());
    };
    let mut item = Some(item);
    for index in live {
        let copy = if index == last {
            item.take().expect("the last branch takes the original")
        } else {
            copy_item(item.as_ref().expect("still held"), pool)
        };
        let output = &mut outputs[index];
        match &copy {
            Item::Data(data) => {
                if output.edge.has_taps() {
                    output.edge.offer_data(data, pool);
                }
            }
            Item::Event(event) => {
                if let StreamEvent::Format(info) = event {
                    output.edge.set_format(&info.format);
                }
                if output.edge.has_taps() {
                    output.edge.offer_event(event);
                }
            }
        }
        let pushed = match output.policy {
            crate::pipeline::BranchPolicy::Block => output.queue.push_blocking(epoch, copy),
            crate::pipeline::BranchPolicy::DropOldest => {
                output.queue.push_dropping_oldest(epoch, copy)
            }
        };
        if let Err(error) = pushed {
            if output.detach && !error.is_cancelled() {
                output.alive = false;
            } else {
                return Err(error);
            }
        }
    }
    Ok(())
}

fn copy_item(item: &Item, pool: &BlockPool) -> Item {
    match item {
        Item::Data(Data::Pcm(block)) => {
            let mut copy = pool.block(*block.spec(), block.frames(), block.pts());
            copy.samples_mut().copy_from_slice(block.samples());
            copy.set_epoch(block.epoch());
            copy.set_track(block.track());
            Item::Data(Data::Pcm(copy))
        }
        Item::Data(Data::Packet(packet)) => Item::Data(Data::Packet(packet.clone())),
        Item::Data(Data::Bytes(chunk)) => Item::Data(Data::Bytes(chunk.clone())),
        Item::Event(event) => Item::Event(event.clone()),
    }
}

/// Hands data to a sink node, through its converters if it has any.
fn consume_data(
    node: &mut dyn Sink,
    adapter: &mut Option<Adapter>,
    stats: &NodeStatsCell,
    data: Data,
    pool: &BlockPool,
    epoch: Epoch,
) -> Result<()> {
    let (adapter, block) = match (adapter, data) {
        (Some(adapter), Data::Pcm(block)) => (adapter, block),
        (_, data) => {
            stats.record_in(&data);
            return node.consume(Item::Data(data));
        }
    };
    let adapter_id = adapter.id();
    let adapter_stats = Arc::clone(adapter.stats());
    adapter_stats.record_block_in(&block);
    let blocks = adapter.run(block, pool).map_err(|e| e.at(adapter_id))?;
    for mut block in blocks.drain(..) {
        block.set_epoch(epoch);
        let data = Data::Pcm(block);
        adapter_stats.record_out(&data);
        stats.record_in(&data);
        node.consume(Item::Data(data))?;
    }
    Ok(())
}

fn unmet(
    name: &str,
    input: &FormatInfo,
    constraint: &crate::node::FormatConstraint,
) -> PipelineError {
    PipelineError::new(
        ErrorKind::Negotiation,
        format!(
            "{name} requires {constraint:?} but receives {:?}",
            input.format
        ),
    )
}

/// Flushes `adapter`'s held audio (if any) into `deliver`, stamped with `epoch`.
fn flush_adapter(
    adapter: &mut Option<Adapter>,
    pool: &BlockPool,
    epoch: Epoch,
    mut deliver: impl FnMut(Data) -> Result<()>,
) -> Result<()> {
    let Some(adapter) = adapter else {
        return Ok(());
    };
    let id = adapter.id();
    let stats = Arc::clone(adapter.stats());
    let blocks = adapter.flush(pool).map_err(|e| e.at(id))?;
    for mut block in blocks.drain(..) {
        block.set_epoch(epoch);
        let data = Data::Pcm(block);
        stats.record_out(&data);
        deliver(data)?;
    }
    Ok(())
}

/// Negotiates `input` with a node, putting converters in front of it if it requires a
/// different PCM format (and removing them once it no longer does). Returns the node's
/// output format.
fn negotiate_slot(
    name: &str,
    mut negotiate: impl FnMut(&FormatInfo) -> Result<Negotiated>,
    adapter: &mut Option<Adapter>,
    node: NodeId,
    segment: SegmentId,
    input: &FormatInfo,
    registry: &NodeRegistry,
) -> Result<FormatInfo> {
    let constraint = match negotiate(input)? {
        Negotiated::Output(output) => {
            if let Some(removed) = adapter.take() {
                registry.remove(removed.id());
            }
            return Ok(output);
        }
        Negotiated::Requires(constraint) => constraint,
    };
    let moosicbox_audio_pipeline_models::Format::Pcm(spec) = &input.format else {
        return Err(unmet(name, input, &constraint));
    };
    let (transforms, converted) = Adapter::plan(spec, &constraint)
        .map_err(|e| unmet_because(name, input, &constraint, &e))?;
    let converted_input = FormatInfo {
        format: moosicbox_audio_pipeline_models::Format::Pcm(converted),
        private: input.private.clone(),
    };
    let output = match negotiate(&converted_input)? {
        Negotiated::Output(output) => output,
        Negotiated::Requires(again) => return Err(unmet(name, &converted_input, &again)),
    };
    let id = adapter
        .as_ref()
        .map_or_else(|| registry.allocate(), Adapter::id);
    let installed = Adapter::new(id, node, transforms);
    registry.insert(
        id,
        NodeEntry {
            descriptor: installed.descriptor(),
            stats: Arc::clone(installed.stats()),
            segment,
            bypassed: false,
        },
    );
    *adapter = Some(installed);
    Ok(output)
}

fn unmet_because(
    name: &str,
    input: &FormatInfo,
    constraint: &crate::node::FormatConstraint,
    cause: &PipelineError,
) -> PipelineError {
    PipelineError::new(
        cause.kind,
        format!(
            "{name} requires {constraint:?} but receives {:?}, and it cannot be converted: {}",
            input.format, cause.message
        ),
    )
}

/// Builds a single [`Segment`]: a source, then processors in order, then a sink. For
/// multi-segment pipelines with queues, threads, and a control handle, see
/// [`crate::pipeline::PipelineBuilder`].
pub struct Chain {
    source: Box<dyn Source>,
    source_descriptor: NodeDescriptor,
    processors: Vec<(NodeId, Box<dyn Processor>, NodeDescriptor)>,
    taps: BTreeMap<NodeId, Vec<InlineTap>>,
    pool: BlockPool,
    next_id: u32,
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
        let source_descriptor = source.descriptor();
        Self {
            source,
            source_descriptor,
            processors: vec![],
            taps: BTreeMap::new(),
            pool: BlockPool::default(),
            next_id: 1,
        }
    }

    /// The source's id.
    #[must_use]
    pub const fn source_id(&self) -> NodeId {
        NodeId(0)
    }

    /// Uses `pool` for the segment's blocks instead of a fresh one.
    #[must_use]
    pub fn with_pool(mut self, pool: BlockPool) -> Self {
        self.pool = pool;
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
        let descriptor = processor.descriptor();
        self.processors.push((id, processor, descriptor));
        id
    }

    /// Runs `tap` on every item leaving `node`.
    ///
    /// # Errors
    ///
    /// * If `node` is not the source or a processor of this chain
    pub fn tap_after(
        &mut self,
        node: NodeId,
        tap: impl FnMut(TapView<'_>) + Send + 'static,
    ) -> Result<()> {
        let known = node == NodeId(0) || self.processors.iter().any(|(id, ..)| *id == node);
        if !known {
            return Err(miswired(format!("no node {} to tap after", node.0)));
        }
        self.taps.entry(node).or_default().push(Box::new(tap));
        Ok(())
    }

    /// Finishes the chain with `sink`.
    ///
    /// # Errors
    ///
    /// * If adjacent nodes' port kinds do not match
    pub fn into_segment(self, sink: impl Sink) -> Result<Segment> {
        self.into_segment_boxed(Box::new(sink))
    }

    /// Finishes the chain with a boxed `sink`.
    ///
    /// # Errors
    ///
    /// * If adjacent nodes' port kinds do not match
    pub fn into_segment_boxed(mut self, sink: Box<dyn Sink>) -> Result<Segment> {
        let sink_descriptor = sink.descriptor();
        let sink_id = NodeId(self.next_id);
        let kinds = {
            let mut descriptors: Vec<(NodeId, &NodeDescriptor)> =
                vec![(NodeId(0), &self.source_descriptor)];
            descriptors.extend(self.processors.iter().map(|(id, _, d)| (*id, d)));
            descriptors.push((sink_id, &sink_descriptor));
            check_ports(&descriptors)?
        };
        let mut ids = vec![NodeId(0)];
        ids.extend(self.processors.iter().map(|(id, ..)| *id));
        ids.push(sink_id);

        let registry = Arc::new(NodeRegistry::new(sink_id.0 + 1, None));
        let mut edges = vec![];
        for (index, window) in ids.windows(2).enumerate() {
            let (from, to) = (window[0], window[1]);
            let shared = Arc::new(EdgeShared::new(
                registry.allocate_edge(),
                from,
                to,
                kinds[index],
                None,
                None,
            ));
            registry.add_edge(Arc::clone(&shared));
            edges.push(Edge::new(
                shared,
                self.taps.remove(&from).unwrap_or_default(),
                true,
            ));
        }

        Ok(Segment::assemble(
            SourceSlot {
                id: Some(NodeId(0)),
                node: SourceNode::Blocking(self.source),
                descriptor: Some(self.source_descriptor),
                stats: Arc::default(),
            },
            self.processors
                .into_iter()
                .map(|(id, node, descriptor)| ProcessorSlot::new(id, node, descriptor))
                .collect(),
            edges,
            SinkSlot {
                id: Some(sink_id),
                node: SinkNode::Node(sink),
                descriptor: Some(sink_descriptor),
                stats: Arc::default(),
                adapter: None,
            },
            self.pool,
            SegmentId(0),
            registry,
        ))
    }
}

/// Checks that each node's output kind matches the next node's input kind, returning the
/// kind of each edge.
pub(crate) fn check_ports(nodes: &[(NodeId, &NodeDescriptor)]) -> Result<Vec<PortKind>> {
    nodes
        .windows(2)
        .map(|window| {
            let (from, to) = (window[0].1, window[1].1);
            let output = from
                .output
                .ok_or_else(|| miswired(format!("{} has no output port", from.name)))?;
            let input = to
                .input
                .ok_or_else(|| miswired(format!("{} has no input port", to.name)))?;
            if output == input {
                Ok(output)
            } else {
                Err(miswired(format!(
                    "{} outputs {output:?} but {} takes {input:?}",
                    from.name, to.name
                )))
            }
        })
        .collect()
}

pub(crate) fn miswired(message: String) -> PipelineError {
    PipelineError::new(ErrorKind::Internal, message)
}

/// The result of running a segment to the end.
#[derive(Debug, Clone)]
pub struct RunSummary {
    /// Every node's descriptor and final counters.
    pub nodes: BTreeMap<NodeId, NodeSnapshot>,
    /// The shape with its negotiated formats.
    pub description: PipelineDescription,
}

/// A runnable chain: a source, processors, and a sink, executed synchronously by whoever
/// drives it ([`Segment::step`] / [`Segment::run_to_end`] for blocking sources,
/// [`Segment::poll_step`] for async ones).
///
/// A node that panics is caught at the segment boundary and reported as an
/// [`ErrorKind::Internal`] error naming that node.
pub struct Segment {
    id: SegmentId,
    source: SourceSlot,
    slots: Vec<ProcessorSlot>,
    edges: Vec<Edge>,
    sink: SinkSlot,
    pool: BlockPool,
    current: Cell<Option<NodeId>>,
    eos: Cell<bool>,
    gate: Option<Arc<AtomicU64>>,
    registry: Arc<NodeRegistry>,
    epoch: Epoch,
    started: bool,
    finished: bool,
    /// Steps taken, for timing one in [`TIMED_STEP_INTERVAL`].
    steps: u64,
}

impl Segment {
    /// Assembles a segment, registering any of its nodes `registry` does not know yet.
    pub(crate) fn assemble(
        source: SourceSlot,
        slots: Vec<ProcessorSlot>,
        edges: Vec<Edge>,
        sink: SinkSlot,
        pool: BlockPool,
        id: SegmentId,
        registry: Arc<NodeRegistry>,
    ) -> Self {
        let segment = Self {
            id,
            source,
            slots,
            edges,
            sink,
            pool,
            current: Cell::new(None),
            eos: Cell::new(false),
            gate: None,
            registry,
            epoch: Epoch::INITIAL,
            started: false,
            steps: 0,
            finished: false,
        };
        for (node, descriptor, stats) in segment.nodes() {
            if segment.registry.get(node).is_none() {
                segment.registry.register(
                    node,
                    NodeEntry {
                        descriptor: descriptor.clone(),
                        stats: Arc::clone(stats),
                        segment: id,
                        bypassed: false,
                    },
                );
            }
        }
        segment
    }

    /// Drops data from epochs older than `gate` at this segment's sink.
    pub(crate) fn set_gate(&mut self, gate: Arc<AtomicU64>) {
        self.gate = Some(gate);
    }

    /// The segment's block pool.
    #[must_use]
    pub const fn pool(&self) -> &BlockPool {
        &self.pool
    }

    /// Whether the segment has delivered its end of stream.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished && !self.holds_output()
    }

    /// Whether output held back by an interrupted wait for room is still to be sent.
    fn holds_output(&self) -> bool {
        matches!(&self.sink.node, SinkNode::Queue { overflow, .. } if !overflow.is_empty())
    }

    /// The epoch the segment is producing.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// Whether the sink consumed an end of stream since the last discontinuity, clearing
    /// the flag. A device that didn't play to an end hasn't: more follows after all.
    pub(crate) fn take_end_of_stream(&self) -> bool {
        self.eos.replace(false)
            && match &self.sink.node {
                SinkNode::Node(node) => node.clock().is_none_or(|clock| clock.is_ended()),
                SinkNode::Queue { .. } | SinkNode::Tee(_) => true,
            }
    }

    /// The source's capabilities (none for a queue-fed segment).
    #[must_use]
    pub fn source_capabilities(&self) -> SourceCaps {
        match &self.source.node {
            SourceNode::Blocking(source) => source.capabilities(),
            SourceNode::Async(source) => source.capabilities(),
            SourceNode::Queue(_) => SourceCaps::default(),
        }
    }

    pub(crate) const fn has_queue_source(&self) -> bool {
        matches!(self.source.node, SourceNode::Queue(_))
    }

    pub(crate) const fn has_async_source(&self) -> bool {
        matches!(self.source.node, SourceNode::Async(_))
    }

    pub(crate) const fn outbound_queue(&self) -> Option<&Arc<BoundedQueue>> {
        match &self.sink.node {
            SinkNode::Queue { queue, .. } => Some(queue),
            SinkNode::Node(_) | SinkNode::Tee(_) => None,
        }
    }

    /// Every queue this segment feeds (one, or one per branch for a tee).
    pub(crate) fn outbound_queues(&self) -> Vec<Arc<BoundedQueue>> {
        match &self.sink.node {
            SinkNode::Queue { queue, .. } => vec![Arc::clone(queue)],
            SinkNode::Tee(outputs) => outputs
                .iter()
                .map(|output| Arc::clone(&output.queue))
                .collect(),
            SinkNode::Node(_) => vec![],
        }
    }

    /// The queue feeding this segment, if any.
    pub(crate) fn inbound_queue(&self) -> Option<Arc<BoundedQueue>> {
        match &self.source.node {
            SourceNode::Queue(queue) => Some(Arc::clone(queue)),
            SourceNode::Blocking(_) | SourceNode::Async(_) => None,
        }
    }

    /// Runs `f` with an emitter fed by the source at `epoch`.
    fn with_emitter<T>(
        &mut self,
        epoch: Epoch,
        f: impl FnOnce(&mut SourceNode, &mut Emitter<'_>) -> Result<T>,
    ) -> Result<T> {
        let Self {
            id: segment,
            source,
            slots,
            edges,
            sink,
            pool,
            current,
            eos,
            gate,
            registry,
            steps,
            ..
        } = self;
        current.set(source.id);
        // Timing every step would cost several clock reads per block (system calls on
        // some machines); one step in TIMED_STEP_INTERVAL is timed and weighted.
        let timed = *steps % TIMED_STEP_INTERVAL == 0;
        *steps += 1;
        let mut out = Emitter {
            producer: &source.stats,
            edges,
            slots,
            sink,
            pool,
            current,
            eos,
            gate: gate.as_deref(),
            registry,
            segment: *segment,
            epoch,
            downstream_nanos: 0,
            timed,
        };
        let call_start = timed.then(switchy_time::instant_now);
        let result = f(&mut source.node, &mut out);
        let downstream = out.downstream_nanos;
        if timed {
            source
                .stats
                .record_call(elapsed_nanos(call_start).saturating_sub(downstream));
        }
        match source.id {
            Some(id) => result.map_err(|e| e.at(id)),
            None => result,
        }
    }

    /// Starts the source and announces its format downstream (negotiating every node).
    /// A queue-fed segment receives the upstream format through the queue instead.
    ///
    /// # Errors
    ///
    /// * If the source fails to start, a node rejects the format, or a node panics
    /// * If called on an async source (use [`Segment::poll_step`])
    pub fn start(&mut self) -> Result<()> {
        if self.started {
            return Ok(());
        }
        self.started = true;
        let epoch = self.epoch;
        self.guarded(|segment| {
            segment.with_emitter(epoch, |source, out| match source {
                SourceNode::Blocking(source) => {
                    let format = source.start()?;
                    out.emit_event(StreamEvent::Format(format))
                }
                SourceNode::Queue(_) => Ok(()),
                SourceNode::Async(_) => Err(PipelineError::new(
                    ErrorKind::Internal,
                    "async sources are started by poll_step",
                )),
            })
        })
    }

    /// Sends output held back by an interrupted wait for room; `false` when interrupted
    /// again before all of it went out.
    fn flush_overflow(&mut self) -> Result<bool> {
        let SinkNode::Queue {
            queue, overflow, ..
        } = &mut self.sink.node
        else {
            return Ok(true);
        };
        while let Some((epoch, item)) = overflow.pop_front() {
            if let Some(item) = queue.push_interruptible(epoch, item)? {
                overflow.push_front((epoch, item));
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Pulls once from the source (or pops one item from the inbound queue), pushing it
    /// through the segment. Delivers the end of stream when a node source ends.
    ///
    /// # Errors
    ///
    /// * If any node fails or panics, or the inbound queue was failed
    /// * If called on an async source (use [`Segment::poll_step`])
    pub fn step(&mut self) -> Result<Pull> {
        if !self.flush_overflow()? {
            // Interrupted again: the runner handles its commands first.
            return Ok(Pull::More);
        }
        if self.finished {
            return Ok(Pull::End);
        }
        self.start()?;
        if let SourceNode::Queue(queue) = &self.source.node {
            let queue = Arc::clone(queue);
            return self.guarded(|segment| match queue.pop_interruptible()? {
                Popped::Interrupted => Ok(Pull::More),
                Popped::End => {
                    segment.finished = true;
                    Ok(Pull::End)
                }
                Popped::Item(epoch, item) => {
                    segment.epoch = epoch;
                    segment.with_emitter(epoch, |_, out| match item {
                        Item::Data(data) => out.emit(data),
                        Item::Event(event) => out.emit_event(event),
                    })?;
                    segment.apply_pending_removals()?;
                    Ok(Pull::More)
                }
            });
        }
        let epoch = self.epoch;
        let pull = self.guarded(|segment| {
            segment.with_emitter(epoch, |source, out| match source {
                SourceNode::Blocking(source) => source.pull(out),
                SourceNode::Async(_) => Err(PipelineError::new(
                    ErrorKind::Internal,
                    "async sources are pulled by poll_step",
                )),
                SourceNode::Queue(_) => unreachable!("handled above"),
            })
        })?;
        if pull == Pull::End {
            self.finish()?;
        }
        self.apply_pending_removals()?;
        Ok(pull)
    }

    /// Polls an async source once: starts it, waits for room in the outbound queue, then
    /// pulls, pushing its output through the segment. Other sources are stepped.
    ///
    /// # Errors
    ///
    /// * If any node fails or panics, or the outbound queue was failed
    pub fn poll_step(&mut self, cx: &mut Context<'_>) -> Poll<Result<Pull>> {
        if self.holds_output() {
            return Poll::Ready(self.flush_overflow().map(|_| Pull::More));
        }
        if self.finished {
            return Poll::Ready(Ok(Pull::End));
        }
        if !self.has_async_source() {
            return Poll::Ready(self.step());
        }
        let epoch = self.epoch;
        if !self.started {
            let started = self.guarded(|segment| {
                segment.with_emitter(epoch, |source, out| {
                    let SourceNode::Async(source) = source else {
                        unreachable!("checked above")
                    };
                    match source.poll_start(cx) {
                        Poll::Ready(Ok(format)) => {
                            out.emit_event(StreamEvent::Format(format))?;
                            Ok(true)
                        }
                        Poll::Ready(Err(error)) => Err(error),
                        Poll::Pending => Ok(false),
                    }
                })
            });
            match started {
                Ok(true) => self.started = true,
                Ok(false) => return Poll::Pending,
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
        if let Some(queue) = self.outbound_queue() {
            match queue.poll_reserve(cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
        let pull = self.guarded(|segment| {
            segment.with_emitter(epoch, |source, out| {
                let SourceNode::Async(source) = source else {
                    unreachable!("checked above")
                };
                match source.poll_pull(cx, out) {
                    Poll::Ready(result) => result.map(Some),
                    Poll::Pending => Ok(None),
                }
            })
        });
        match pull {
            Ok(Some(Pull::End)) => Poll::Ready(
                self.finish()
                    .and_then(|()| self.apply_pending_removals())
                    .map(|()| Pull::End),
            ),
            Ok(Some(Pull::More)) => Poll::Ready(self.apply_pending_removals().map(|()| Pull::More)),
            Ok(None) => Poll::Pending,
            Err(error) => Poll::Ready(Err(error)),
        }
    }

    /// Delivers the end of stream (once).
    ///
    /// # Errors
    ///
    /// * If a node fails or panics while flushing
    pub fn finish(&mut self) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let epoch = self.epoch;
        self.guarded(|segment| {
            segment.with_emitter(epoch, |_, out| out.emit_event(StreamEvent::EndOfStream))
        })
    }

    /// Pulls from the source again after it ended, in the same stream: it has more to
    /// play after all.
    pub(crate) fn continue_stream(&mut self) {
        self.finished = false;
        self.eos.set(false);
    }

    /// Seeks the source to `to` and starts producing `epoch`: announces a
    /// [`StreamEvent::Discontinuity`] downstream (stateful nodes reset) and, if the
    /// segment had finished, resumes it. Returns where the source landed (`None` for
    /// async sources, which land asynchronously).
    ///
    /// # Errors
    ///
    /// * If the source cannot seek or the seek fails
    /// * If a node fails while handling the discontinuity
    pub fn seek(&mut self, to: SeekTarget, epoch: Epoch) -> Result<Option<MediaPos>> {
        if !self.has_async_source() {
            self.start()?;
        }
        let landed = self.guarded(|segment| {
            segment.with_emitter(epoch, |source, out| {
                let at = match source {
                    SourceNode::Blocking(source) => Some(source.seek(to)?),
                    SourceNode::Async(source) => {
                        source.start_seek(to)?;
                        None
                    }
                    SourceNode::Queue(_) => {
                        return Err(PipelineError::new(
                            ErrorKind::Unsupported,
                            "a queue-fed segment cannot seek",
                        ));
                    }
                };
                out.emit_event(StreamEvent::Discontinuity { epoch, at })?;
                Ok(at)
            })
        })?;
        self.epoch = epoch;
        self.finished = false;
        self.eos.set(false);
        Ok(landed)
    }

    /// Runs the segment until its source ends.
    ///
    /// # Errors
    ///
    /// * If any node fails or panics
    pub fn run_to_end(&mut self) -> Result<RunSummary> {
        while self.step()? == Pull::More {}
        Ok(RunSummary {
            nodes: self.snapshot(),
            description: self.describe(),
        })
    }

    /// Every node's descriptor and counters (including converters the runtime inserted).
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<NodeId, moosicbox_audio_pipeline_models::NodeSnapshot> {
        self.registry
            .snapshot()
            .into_iter()
            .filter(|(id, _)| {
                self.registry
                    .get(*id)
                    .is_some_and(|entry| entry.segment == self.id)
            })
            .collect()
    }

    /// This segment's nodes (excluding queue endpoints), upstream first.
    pub(crate) fn nodes(&self) -> Vec<(NodeId, &NodeDescriptor, &Arc<NodeStatsCell>)> {
        let mut nodes = vec![];
        if let (Some(id), Some(descriptor)) = (self.source.id, &self.source.descriptor) {
            nodes.push((id, descriptor, &self.source.stats));
        }
        for slot in &self.slots {
            nodes.push((slot.id, &slot.descriptor, &slot.stats));
        }
        if let (Some(id), Some(descriptor)) = (self.sink.id, &self.sink.descriptor) {
            nodes.push((id, descriptor, &self.sink.stats));
        }
        nodes
    }

    /// The segment's shape: nodes, edges with their negotiated formats, and its executor.
    #[must_use]
    pub fn describe(&self) -> PipelineDescription {
        let mut description = PipelineDescription::default();
        let nodes = self.registry.segment_nodes(self.id);
        for id in &nodes {
            if let Some(entry) = self.registry.get(*id) {
                description.nodes.insert(*id, entry.descriptor);
            }
        }
        description.edges = self
            .edges
            .iter()
            .filter(|edge| edge.observe)
            .map(|edge| edge_description(&edge.shared))
            .collect();
        description.segments.push(SegmentDescription {
            id: self.id,
            executor: ExecutorKind::Inline,
            nodes,
        });
        description
    }

    fn stats_of(&self, node: NodeId) -> Option<Arc<NodeStatsCell>> {
        self.registry.get(node).map(|entry| entry.stats)
    }

    /// Runs `f`, turning a node panic into an error naming the node, and recording the
    /// error on the node it is attributed to. A failed segment is finished.
    fn guarded<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let result = match catch_unwind(AssertUnwindSafe(|| f(self))) {
            Ok(result) => result,
            Err(payload) => {
                let message = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("non-string panic payload");
                let mut error =
                    PipelineError::new(ErrorKind::Internal, format!("node panicked: {message}"));
                error.node = self.current.get();
                Err(error)
            }
        };
        if let Err(error) = &result {
            self.finished = true;
            if !error.is_cancelled()
                && let Some(stats) = error.node.and_then(|node| self.stats_of(node))
            {
                stats.set_last_error(error.to_string());
            }
        }
        result
    }
}

pub(crate) fn edge_description(shared: &EdgeShared) -> EdgeDescription {
    EdgeDescription {
        id: shared.id,
        from: shared.from(),
        to: shared.to(),
        kind: shared.kind,
        format: shared.format(),
        queue: shared.queue,
    }
}

impl std::fmt::Debug for Segment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Segment")
            .field("id", &self.id)
            .field(
                "nodes",
                &self
                    .nodes()
                    .iter()
                    .map(|(_, descriptor, _)| descriptor.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("epoch", &self.epoch)
            .field("started", &self.started)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

/// A descriptor for a source producing `output`.
#[must_use]
pub fn source_descriptor(name: &str, output: PortKind) -> NodeDescriptor {
    NodeDescriptor::new(name, NodeKind::Source, None, Some(output))
}

/// A descriptor for a processor from `input` to `output`.
#[must_use]
pub fn processor_descriptor(name: &str, input: PortKind, output: PortKind) -> NodeDescriptor {
    NodeDescriptor::new(name, NodeKind::Processor, Some(input), Some(output))
}

/// A descriptor for a sink taking `input`.
#[must_use]
pub fn sink_descriptor(name: &str, input: PortKind) -> NodeDescriptor {
    NodeDescriptor::new(name, NodeKind::Sink, Some(input), None)
}
