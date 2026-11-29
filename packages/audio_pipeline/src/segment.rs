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
    EdgeDescription, EdgeId, Epoch, ExecutorKind, MediaPos, NodeDescriptor, NodeId, NodeKind,
    NodeSnapshot, PipelineDescription, PortKind, SegmentDescription, SegmentId,
};
use switchy_thread::sync::Arc;

use crate::{
    buffer::BlockPool,
    error::{ErrorKind, PipelineError, Result},
    item::{Data, FormatInfo, Item, StreamEvent},
    node::{AsyncSource, Negotiated, Processor, Pull, SeekTarget, Sink, Source, SourceCaps},
    queue::BoundedQueue,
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
}

pub(crate) enum SinkNode {
    Node(Box<dyn Sink>),
    /// The queue to the next segment; `blocking` producers wait for room, async ones
    /// reserve room before pulling.
    Queue {
        queue: Arc<BoundedQueue>,
        blocking: bool,
    },
}

pub(crate) struct SinkSlot {
    pub(crate) id: Option<NodeId>,
    pub(crate) node: SinkNode,
    pub(crate) descriptor: Option<NodeDescriptor>,
    pub(crate) stats: Arc<NodeStatsCell>,
}

fn elapsed_nanos(start: std::time::Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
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
    epoch: Epoch,
    downstream_nanos: u64,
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
            epoch: $self.epoch,
            downstream_nanos: 0,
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

        let start = switchy_time::instant_now();
        let result = if let Some((next, slots)) = self.slots.split_first_mut() {
            next.stats.record_in(&data);
            let previous = self.current.replace(Some(next.id));
            let mut child = child_emitter!(self, &next.stats, slots);
            let call_start = switchy_time::instant_now();
            let result = next.node.process(data, &mut child);
            let downstream = child.downstream_nanos;
            next.stats
                .record_call(elapsed_nanos(call_start).saturating_sub(downstream));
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

        let start = switchy_time::instant_now();
        let result = if let Some((next, slots)) = self.slots.split_first_mut() {
            let previous = self.current.replace(Some(next.id));
            let mut child = child_emitter!(self, &next.stats, slots);
            let call_start = switchy_time::instant_now();
            let result = match &event {
                StreamEvent::Format(info) => match next.node.negotiate(info) {
                    Ok(Negotiated::Output(output)) => child.emit_event(StreamEvent::Format(output)),
                    Ok(Negotiated::Requires(constraint)) => {
                        Err(unmet(&next.descriptor.name, info, &constraint))
                    }
                    Err(error) => Err(error),
                },
                _ => next.node.on_event(&event, &mut child),
            };
            let downstream = child.downstream_nanos;
            next.stats
                .record_call(elapsed_nanos(call_start).saturating_sub(downstream));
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
        let call_start = switchy_time::instant_now();
        let result = match &mut sink.node {
            SinkNode::Queue { queue, blocking } => {
                if *blocking {
                    queue.push_blocking(self.epoch, item)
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
                        sink.stats.record_in(&data);
                        node.consume(Item::Data(data))
                    }
                }
                Item::Event(StreamEvent::Format(info)) => match node.negotiate(&info) {
                    Ok(Negotiated::Output(_)) => {
                        node.consume(Item::Event(StreamEvent::Format(info)))
                    }
                    Ok(Negotiated::Requires(constraint)) => Err(unmet(
                        sink.descriptor.as_ref().map_or("sink", |d| d.name.as_str()),
                        &info,
                        &constraint,
                    )),
                    Err(error) => Err(error),
                },
                Item::Event(event) => {
                    match &event {
                        StreamEvent::EndOfStream => self.eos.set(true),
                        StreamEvent::Discontinuity { .. } => self.eos.set(false),
                        _ => {}
                    }
                    node.consume(Item::Event(event))
                }
            },
        };
        sink.stats.record_call(elapsed_nanos(call_start));
        self.current.set(previous);
        match sink.id {
            Some(id) => result.map_err(|e| e.at(id)),
            None => result,
        }
    }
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

        let mut edges = vec![];
        for (index, window) in ids.windows(2).enumerate() {
            let (from, to) = (window[0], window[1]);
            let shared = Arc::new(EdgeShared::new(
                EdgeId(u32::try_from(index).unwrap_or(u32::MAX)),
                from,
                to,
                kinds[index],
                None,
                None,
            ));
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
                .map(|(id, node, descriptor)| ProcessorSlot {
                    id,
                    node,
                    descriptor,
                    stats: Arc::default(),
                })
                .collect(),
            edges,
            SinkSlot {
                id: Some(sink_id),
                node: SinkNode::Node(sink),
                descriptor: Some(sink_descriptor),
                stats: Arc::default(),
            },
            self.pool,
            SegmentId(0),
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
    epoch: Epoch,
    started: bool,
    finished: bool,
}

impl Segment {
    pub(crate) const fn assemble(
        source: SourceSlot,
        slots: Vec<ProcessorSlot>,
        edges: Vec<Edge>,
        sink: SinkSlot,
        pool: BlockPool,
        id: SegmentId,
    ) -> Self {
        Self {
            id,
            source,
            slots,
            edges,
            sink,
            pool,
            current: Cell::new(None),
            eos: Cell::new(false),
            gate: None,
            epoch: Epoch::INITIAL,
            started: false,
            finished: false,
        }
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
    pub const fn is_finished(&self) -> bool {
        self.finished
    }

    /// The epoch the segment is producing.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// Whether the sink consumed an end of stream since the last discontinuity, clearing
    /// the flag.
    pub(crate) const fn take_end_of_stream(&self) -> bool {
        self.eos.replace(false)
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
            SinkNode::Node(_) => None,
        }
    }

    /// Runs `f` with an emitter fed by the source at `epoch`.
    fn with_emitter<T>(
        &mut self,
        epoch: Epoch,
        f: impl FnOnce(&mut SourceNode, &mut Emitter<'_>) -> Result<T>,
    ) -> Result<T> {
        let Self {
            source,
            slots,
            edges,
            sink,
            pool,
            current,
            eos,
            gate,
            ..
        } = self;
        current.set(source.id);
        let mut out = Emitter {
            producer: &source.stats,
            edges,
            slots,
            sink,
            pool,
            current,
            eos,
            gate: gate.as_deref(),
            epoch,
            downstream_nanos: 0,
        };
        let call_start = switchy_time::instant_now();
        let result = f(&mut source.node, &mut out);
        let downstream = out.downstream_nanos;
        source
            .stats
            .record_call(elapsed_nanos(call_start).saturating_sub(downstream));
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

    /// Pulls once from the source (or pops one item from the inbound queue), pushing it
    /// through the segment. Delivers the end of stream when a node source ends.
    ///
    /// # Errors
    ///
    /// * If any node fails or panics, or the inbound queue was failed
    /// * If called on an async source (use [`Segment::poll_step`])
    pub fn step(&mut self) -> Result<Pull> {
        if self.finished {
            return Ok(Pull::End);
        }
        self.start()?;
        if let SourceNode::Queue(queue) = &self.source.node {
            let queue = Arc::clone(queue);
            return self.guarded(|segment| match queue.pop_blocking()? {
                None => {
                    segment.finished = true;
                    Ok(Pull::End)
                }
                Some((epoch, item)) => {
                    segment.epoch = epoch;
                    segment.with_emitter(epoch, |_, out| match item {
                        Item::Data(data) => out.emit(data),
                        Item::Event(event) => out.emit_event(event),
                    })?;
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
        Ok(pull)
    }

    /// Polls an async source once: starts it, waits for room in the outbound queue, then
    /// pulls, pushing its output through the segment. Other sources are stepped.
    ///
    /// # Errors
    ///
    /// * If any node fails or panics, or the outbound queue was failed
    pub fn poll_step(&mut self, cx: &mut Context<'_>) -> Poll<Result<Pull>> {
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
            Ok(Some(Pull::End)) => Poll::Ready(self.finish().map(|()| Pull::End)),
            Ok(Some(Pull::More)) => Poll::Ready(Ok(Pull::More)),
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

    /// Every node's descriptor and counters.
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<NodeId, NodeSnapshot> {
        self.nodes()
            .into_iter()
            .map(|(id, descriptor, stats)| {
                (
                    id,
                    NodeSnapshot {
                        descriptor: descriptor.clone(),
                        stats: stats.snapshot(),
                        bypassed: false,
                    },
                )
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
        for (id, descriptor, _) in self.nodes() {
            description.nodes.insert(id, descriptor.clone());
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
            nodes: self.nodes().into_iter().map(|(id, ..)| id).collect(),
        });
        description
    }

    fn stats_of(&self, node: NodeId) -> Option<Arc<NodeStatsCell>> {
        self.nodes()
            .into_iter()
            .find(|(id, ..)| *id == node)
            .map(|(_, _, stats)| Arc::clone(stats))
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
        from: shared.from,
        to: shared.to,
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
