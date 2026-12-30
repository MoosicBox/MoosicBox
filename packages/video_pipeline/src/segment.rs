//! Segments: a source, processors, and a sink run synchronously on one executor.
//!
//! Inside a segment, data moves by direct calls through an [`Emitter`]: no channels, no
//! locks, no copies. The emitter also stamps data with the current epoch, keeps each node's
//! counters, negotiates formats as format events pass, runs the converters negotiation
//! inserted, and attributes errors to the node that raised them.
//!
//! A segment's source is a [`Source`] node, the queue from the previous segment, or a
//! [`Tee`](crate::Tee) output; its sink is a [`Sink`] node or the queue to the next segment.

use std::{
    cell::Cell,
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    time::{Duration, Instant},
};

use moosicbox_audio_pipeline_models::{Epoch, NodeId};
use moosicbox_video_pipeline_models::{FrameSpec, Timestamp};
use switchy_thread::sync::Arc;

use crate::{
    convert::{ConversionStep, ConverterRegistry, FrameConverter, describe},
    error::{ErrorKind, PipelineError, Result},
    frame::{FramePool, VideoFrame},
    item::{Data, Format, FrameStreamSpec, Item, PortKind, StreamEvent},
    node::{Negotiated, NodeDescriptor, Processor, Pull, Sink, Source},
    pipeline::Gate,
    queue::BoundedQueue,
    stats::{NodeSnapshot, NodeStatsCell, NodeTable},
    tee::TeeOutput,
};

/// The connection between two adjacent nodes.
pub struct Edge {
    kind: PortKind,
    format: Option<Format>,
}

impl Edge {
    pub const fn new(kind: PortKind) -> Self {
        Self { kind, format: None }
    }

    /// Checks that `data` is what the edge's format announced.
    fn check(&self, data: &Data) -> Result<()> {
        match (&self.format, data) {
            (Some(Format::Packets(_)), Data::Packet(_)) => Ok(()),
            (Some(Format::Frames(stream)), Data::Frame(frame)) if stream.frame == *frame.spec() => {
                Ok(())
            }
            (Some(Format::Frames(stream)), Data::Frame(frame)) => Err(internal(format!(
                "emitted a frame of {:?} after announcing {:?}",
                frame.spec(),
                stream.frame
            ))),
            (None, _) => Err(internal("emitted data before a format".to_string())),
            _ => Err(internal(format!(
                "emitted {:?} on a {:?} edge",
                data.port_kind(),
                self.kind
            ))),
        }
    }
}

/// What feeds a segment.
pub enum SourceNode {
    /// A node, with its id.
    Node(NodeId, Box<dyn Source>),
    /// The queue from the previous segment.
    Queue(Arc<BoundedQueue>),
    /// An output of another pipeline's tee.
    Tee(TeeOutput),
}

impl SourceNode {
    pub fn queue(&self) -> Option<&Arc<BoundedQueue>> {
        match self {
            Self::Node(..) => None,
            Self::Queue(queue) => Some(queue),
            Self::Tee(output) => Some(output.queue()),
        }
    }
}

/// A processor in a segment.
pub struct ProcessorSlot {
    id: NodeId,
    node: Box<dyn Processor>,
    stats: Arc<NodeStatsCell>,
    adapter: Option<Adapter>,
}

/// What a segment feeds.
pub enum SinkNode {
    /// A node, with its id.
    Node {
        id: NodeId,
        node: Box<dyn Sink>,
        stats: Arc<NodeStatsCell>,
        adapter: Option<Adapter>,
    },
    /// The queue to the next segment.
    Queue(Arc<BoundedQueue>),
}

/// Converters the runtime put in front of a node during negotiation.
pub struct Adapter {
    id: NodeId,
    steps: Vec<(ConversionStep, Box<dyn FrameConverter>)>,
    stats: Arc<NodeStatsCell>,
}

impl Adapter {
    fn run(&mut self, input: &VideoFrame, pool: &FramePool) -> Result<VideoFrame> {
        let start = switchy_time::instant_now();
        let mut converted: Option<VideoFrame> = None;
        for (step, converter) in &mut self.steps {
            let mut next = converter
                .convert(converted.as_ref().unwrap_or(input), pool)
                .map_err(|e| e.at(self.id))?;
            if *next.spec() != step.to {
                return Err(internal(format!(
                    "{} produced {:?} instead of {:?}",
                    step.name(),
                    next.spec(),
                    step.to
                ))
                .at(self.id));
            }
            next.copy_timing_from(input);
            converted = Some(next);
        }
        self.stats.record_call(elapsed(start));
        Ok(converted.unwrap_or_else(|| input.clone()))
    }

    /// `data` as the node behind the adapter takes it.
    fn convert(adapter: &mut Option<Self>, data: Data, pool: &FramePool) -> Result<Data> {
        match (adapter, data) {
            (Some(adapter), Data::Frame(frame)) => {
                let input = Data::Frame(frame);
                adapter.stats.record_in(&input);
                let Data::Frame(frame) = &input else {
                    unreachable!("just made")
                };
                let output = Data::Frame(adapter.run(frame, pool)?);
                adapter.stats.record_out(&output);
                Ok(output)
            }
            (_, data) => Ok(data),
        }
    }
}

fn elapsed(start: Instant) -> Duration {
    switchy_time::instant_now().saturating_duration_since(start)
}

fn internal(message: String) -> PipelineError {
    PipelineError::new(ErrorKind::Internal, message)
}

/// What every emitter of a segment shares.
struct Context<'a> {
    pool: &'a FramePool,
    converters: &'a ConverterRegistry,
    nodes: &'a NodeTable,
    /// The node running, for attributing panics.
    current: &'a Cell<Option<NodeId>>,
    /// Whether the sink has consumed the end of the stream.
    ended: &'a Cell<bool>,
    gate: Option<&'a Gate>,
}

/// Pushes a node's output into the rest of its segment.
pub struct Emitter<'a> {
    /// The node emitting (`None` for a queue).
    producer: Option<(NodeId, &'a NodeStatsCell)>,
    edges: &'a mut [Edge],
    slots: &'a mut [ProcessorSlot],
    sink: &'a mut SinkNode,
    context: &'a Context<'a>,
    epoch: Epoch,
    /// Time spent in the nodes after the producer.
    downstream: Duration,
}

/// An emitter for the node after `$self`'s producer: the remaining edges and slots, the
/// same sink and segment state. A macro (not a method) so the borrows stay field-disjoint.
macro_rules! child_emitter {
    ($self:ident, $id:expr, $stats:expr, $slots:expr) => {
        Emitter {
            producer: Some(($id, $stats)),
            edges: &mut $self.edges[1..],
            slots: $slots,
            sink: &mut *$self.sink,
            context: $self.context,
            epoch: $self.epoch,
            downstream: Duration::ZERO,
        }
    };
}

impl Emitter<'_> {
    /// The pipeline's frame pool, for allocating output frames.
    #[must_use]
    pub const fn pool(&self) -> &FramePool {
        self.context.pool
    }

    /// Counts an error the producing node recovered from.
    pub fn record_recovered_error(&self, message: impl Into<String>) {
        if let Some((_, stats)) = self.producer {
            stats.record_recovered_error(message);
        }
    }

    /// The epoch of the data being emitted.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// The format last announced on the edge this emitter writes to.
    #[must_use]
    pub const fn format(&self) -> Option<&Format> {
        self.edges[0].format.as_ref()
    }

    /// Sends a packet or frame downstream, stamped with the current epoch, returning once
    /// every node of the segment after this one has handled it (or, at the end of the
    /// segment, once the queue had room for it).
    ///
    /// # Errors
    ///
    /// * If the data is not what the last format event announced
    /// * If a downstream node fails (the error names that node)
    pub fn emit(&mut self, data: impl Into<Data>) -> Result<()> {
        self.emit_data(data.into())
    }

    fn emit_data(&mut self, mut data: Data) -> Result<()> {
        data.set_epoch(self.epoch);
        self.edges[0].check(&data)?;
        if let Some((_, stats)) = self.producer {
            stats.record_out(&data);
        }

        let start = switchy_time::instant_now();
        let result = if let Some((next, slots)) = self.slots.split_first_mut() {
            let previous = self.context.current.replace(Some(next.id));
            let mut child = child_emitter!(self, next.id, &next.stats, slots);
            let result =
                Adapter::convert(&mut next.adapter, data, self.context.pool).and_then(|data| {
                    next.stats.record_in(&data);
                    let start = switchy_time::instant_now();
                    let result = next.node.process(data, &mut child);
                    next.stats
                        .record_call(elapsed(start).saturating_sub(child.downstream));
                    result
                });
            self.context.current.set(previous);
            result.map_err(|e| e.at(next.id))
        } else {
            self.deliver(Item::Data(data))
        };
        self.downstream += elapsed(start);
        result
    }

    /// Sends an in-band event downstream. A [`StreamEvent::Format`] is negotiated with the
    /// next node, whose own output format goes on from there (announcing the format already
    /// in force does nothing); other events go to the next node's [`Processor::on_event`].
    ///
    /// # Errors
    ///
    /// * If a format is of another kind than this edge carries
    /// * If the next node rejects the format, or needs a conversion no converter provides
    /// * If a downstream node fails (the error names that node)
    pub fn emit_event(&mut self, event: StreamEvent) -> Result<()> {
        let mut changes_format = false;
        if let StreamEvent::Format(format) = &event {
            let edge = &mut self.edges[0];
            if format.port_kind() != edge.kind {
                return Err(internal(format!(
                    "announced a {:?} format on a {:?} edge",
                    format.port_kind(),
                    edge.kind
                )));
            }
            if edge.format.as_ref() == Some(format) {
                return Ok(());
            }
            changes_format = edge.format.replace(format.clone()).is_some();
            if let Some((id, _)) = self.producer {
                self.context.nodes.set_output(id, format);
            }
        }

        let start = switchy_time::instant_now();
        let result = if let Some((next, slots)) = self.slots.split_first_mut() {
            let previous = self.context.current.replace(Some(next.id));
            let mut child = child_emitter!(self, next.id, &next.stats, slots);
            let start = switchy_time::instant_now();
            // Pictures the node still holds belong before the new format and the end.
            let drained = if changes_format || event == StreamEvent::EndOfStream {
                next.node.drain(&mut child)
            } else {
                Ok(())
            };
            let node = &mut next.node;
            let result = drained.and_then(|()| match &event {
                StreamEvent::Format(format) => {
                    let output = negotiate_with(
                        |input| node.negotiate(input),
                        &mut next.adapter,
                        next.id,
                        format,
                        self.context,
                    )?;
                    child.emit_event(StreamEvent::Format(output))
                }
                event => node.on_event(event, &mut child),
            });
            next.stats
                .record_call(elapsed(start).saturating_sub(child.downstream));
            self.context.current.set(previous);
            result.map_err(|e| e.at(next.id))
        } else {
            self.deliver(Item::Event(event))
        };
        self.downstream += elapsed(start);
        result
    }

    /// Hands an item to the segment's sink (a node or the outbound queue).
    fn deliver(&mut self, item: Item) -> Result<()> {
        let context = self.context;
        let (id, node, stats, adapter) = match &mut *self.sink {
            SinkNode::Queue(queue) => return queue.push(self.epoch, item),
            SinkNode::Node {
                id,
                node,
                stats,
                adapter,
            } => (*id, node, stats, adapter),
        };
        let previous = context.current.replace(Some(id));
        let result = match item {
            // A seek happened since this was produced.
            Item::Data(data) if context.gate.is_some_and(|g| g.is_stale(data.epoch())) => Ok(()),
            Item::Data(data) => Adapter::convert(adapter, data, context.pool).and_then(|data| {
                stats.record_in(&data);
                let start = switchy_time::instant_now();
                let result = node.consume(Item::Data(data));
                stats.record_call(elapsed(start));
                result
            }),
            Item::Event(StreamEvent::Format(format)) => {
                negotiate_with(|input| node.negotiate(input), adapter, id, &format, context)
                    .and_then(|taken| node.consume(Item::Event(StreamEvent::Format(taken))))
            }
            Item::Event(StreamEvent::EndOfStream) => {
                // From here on the pipeline cannot be sought any more, unless a seek came
                // first: then this is the end of data nobody wants.
                if context.gate.is_none_or(|gate| gate.seal(self.epoch)) {
                    node.consume(Item::Event(StreamEvent::EndOfStream))
                        .inspect(|()| context.ended.set(true))
                } else {
                    Ok(())
                }
            }
            Item::Event(event) => node.consume(Item::Event(event)),
        };
        context.current.set(previous);
        result.map_err(|e| e.at(id))
    }
}

/// Negotiates `input` with node `id`, putting converters in front of it if it requires
/// other frames (and removing them once it no longer does). Returns the node's output
/// format.
fn negotiate_with(
    mut negotiate: impl FnMut(&Format) -> Result<Negotiated>,
    adapter: &mut Option<Adapter>,
    id: NodeId,
    input: &Format,
    context: &Context<'_>,
) -> Result<Format> {
    // Those of the previous format.
    if let Some(old) = adapter.take() {
        context.nodes.remove(old.id);
    }
    let constraint = match negotiate(input)? {
        Negotiated::Output(output) => return Ok(output),
        Negotiated::Requires(constraint) => constraint,
    };
    let unmet = |why: &str| {
        PipelineError::new(
            ErrorKind::Negotiation,
            format!("the node requires {constraint:?} but receives {input:?}: {why}"),
        )
    };
    let Format::Frames(stream) = input else {
        return Err(unmet("packets cannot be converted"));
    };
    let target = constraint
        .target(&stream.frame)
        .ok_or_else(|| unmet("it takes no pixel format"))?;
    if target == stream.frame {
        return Err(unmet("they satisfy it already"));
    }
    let steps = context
        .converters
        .plan(&stream.frame, &target)
        .map_err(|e| unmet(&e.message))?;
    let converted = Format::Frames(FrameStreamSpec {
        frame: target,
        ..*stream
    });
    let output = match negotiate(&converted)? {
        Negotiated::Output(output) => output,
        Negotiated::Requires(again) => {
            return Err(unmet(&format!(
                "converted to {}, it requires {again:?}",
                describe(&target)
            )));
        }
    };
    let descriptor = adapter_descriptor(id, &stream.frame, &steps);
    let adapter_id = context.nodes.allocate();
    let steps = steps
        .into_iter()
        .map(|step| {
            let opened = step.open()?;
            Ok((step, opened))
        })
        .collect::<Result<_>>()?;
    let stats = Arc::<NodeStatsCell>::default();
    context
        .nodes
        .insert(adapter_id, descriptor, Arc::clone(&stats));
    context.nodes.set_output(adapter_id, &converted);
    *adapter = Some(Adapter {
        id: adapter_id,
        steps,
        stats,
    });
    Ok(output)
}

fn adapter_descriptor(
    before: NodeId,
    from: &FrameSpec,
    steps: &[ConversionStep],
) -> NodeDescriptor {
    let path: Vec<String> = steps
        .iter()
        .map(|step| format!("{} -> {}", step.name(), describe(&step.to)))
        .collect();
    NodeDescriptor::processor("convert", PortKind::Frames, PortKind::Frames)
        .auto()
        .with_config("before", &before.0)
        .with_config("from", &describe(from))
        .with_config("steps", &path.join(", "))
}

/// The result of running a pipeline to its end.
#[derive(Debug, Clone)]
pub struct RunSummary {
    /// Every node, converters included, with its negotiated output and final counters.
    pub nodes: BTreeMap<NodeId, NodeSnapshot>,
}

/// A run of nodes executed synchronously by whoever drives it: the caller
/// ([`Segment::step`], [`Segment::run_to_end`]) or a pipeline's thread
/// ([`Chain::start`](crate::Chain::start)).
///
/// A node that panics is caught at the segment boundary and reported as an
/// [`ErrorKind::Internal`] error naming that node.
pub struct Segment {
    source: SourceNode,
    source_stats: Arc<NodeStatsCell>,
    slots: Vec<ProcessorSlot>,
    edges: Vec<Edge>,
    sink: SinkNode,
    pool: FramePool,
    converters: Arc<ConverterRegistry>,
    nodes: Arc<NodeTable>,
    gate: Option<Arc<Gate>>,
    current: Cell<Option<NodeId>>,
    ended: Cell<bool>,
    epoch: Epoch,
    started: bool,
    finished: bool,
}

/// What a segment shares with the rest of its pipeline.
#[derive(Clone)]
pub struct SegmentShared {
    pub pool: FramePool,
    pub converters: Arc<ConverterRegistry>,
    pub nodes: Arc<NodeTable>,
    pub gate: Option<Arc<Gate>>,
}

impl Segment {
    /// Assembles a segment from nodes whose ports fit: `kinds` are those of the edges
    /// between them.
    pub(crate) fn assemble(
        source: SourceNode,
        processors: Vec<(NodeId, Box<dyn Processor>)>,
        sink: SinkNode,
        kinds: &[PortKind],
        shared: SegmentShared,
    ) -> Self {
        let SegmentShared {
            pool,
            converters,
            nodes,
            gate,
        } = shared;
        let source_stats = Arc::<NodeStatsCell>::default();
        if let SourceNode::Node(id, node) = &source {
            nodes.insert(*id, node.descriptor(), Arc::clone(&source_stats));
        }
        let slots = processors
            .into_iter()
            .map(|(id, node)| {
                let stats = Arc::default();
                nodes.insert(id, node.descriptor(), Arc::clone(&stats));
                ProcessorSlot {
                    id,
                    node,
                    stats,
                    adapter: None,
                }
            })
            .collect();
        if let SinkNode::Node {
            id, node, stats, ..
        } = &sink
        {
            nodes.insert(*id, node.descriptor(), Arc::clone(stats));
        }
        Self {
            source,
            source_stats,
            slots,
            edges: kinds.iter().copied().map(Edge::new).collect(),
            sink,
            pool,
            converters,
            nodes,
            gate,
            current: Cell::new(None),
            ended: Cell::new(false),
            epoch: Epoch::INITIAL,
            started: false,
            finished: false,
        }
    }

    /// The pipeline's frame pool.
    #[must_use]
    pub const fn pool(&self) -> &FramePool {
        &self.pool
    }

    /// Whether the source has ended (or the segment has failed) and nothing more happens
    /// without a seek.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        self.finished
    }

    /// The epoch being produced.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// Whether the sink node has consumed the end of the stream since the last seek.
    pub(crate) const fn has_ended(&self) -> bool {
        self.ended.get()
    }

    pub(crate) const fn has_source_node(&self) -> bool {
        matches!(self.source, SourceNode::Node(..))
    }

    pub(crate) const fn outbound_queue(&self) -> Option<&Arc<BoundedQueue>> {
        match &self.sink {
            SinkNode::Queue(queue) => Some(queue),
            SinkNode::Node { .. } => None,
        }
    }

    /// Runs `f` with the source and an emitter for its output in `epoch`.
    fn with_emitter<T>(
        &mut self,
        epoch: Epoch,
        f: impl FnOnce(&mut SourceNode, &mut Emitter<'_>) -> Result<T>,
    ) -> Result<T> {
        let id = match &self.source {
            SourceNode::Node(id, _) => Some(*id),
            SourceNode::Queue(_) | SourceNode::Tee(_) => None,
        };
        self.current.set(id);
        let context = Context {
            pool: &self.pool,
            converters: &self.converters,
            nodes: &self.nodes,
            current: &self.current,
            ended: &self.ended,
            gate: self.gate.as_deref(),
        };
        let mut out = Emitter {
            producer: id.map(|id| (id, &*self.source_stats)),
            edges: &mut self.edges,
            slots: &mut self.slots,
            sink: &mut self.sink,
            context: &context,
            epoch,
            downstream: Duration::ZERO,
        };
        let start = switchy_time::instant_now();
        let result = f(&mut self.source, &mut out);
        self.source_stats
            .record_call(elapsed(start).saturating_sub(out.downstream));
        match id {
            Some(id) => result.map_err(|e| e.at(id)),
            None => result,
        }
    }

    /// Starts the source and announces its format downstream, negotiating every node. A
    /// segment fed by a queue receives the format through it instead. Done by the first
    /// [`Segment::step`] if not before.
    ///
    /// # Errors
    ///
    /// * If the source fails to start, a node rejects the format, or a node panics
    pub fn start(&mut self) -> Result<()> {
        if self.started {
            return Ok(());
        }
        self.started = true;
        let epoch = self.epoch;
        self.guarded(|segment| {
            segment.with_emitter(epoch, |source, out| match source {
                SourceNode::Node(_, source) => {
                    let format = source.start()?;
                    out.emit_event(StreamEvent::Format(format))
                }
                SourceNode::Queue(_) | SourceNode::Tee(_) => Ok(()),
            })
        })
    }

    /// Pulls once from the source (or pops one item from the inbound queue), pushing the
    /// result through the segment. When a source node ends, its end of stream follows.
    ///
    /// # Errors
    ///
    /// * If any node fails or panics, or the inbound queue was failed
    pub fn step(&mut self) -> Result<Pull> {
        if self.finished {
            return Ok(Pull::End);
        }
        self.start()?;
        if let Some(queue) = self.source.queue() {
            let queue = Arc::clone(queue);
            return self.guarded(|segment| {
                segment.current.set(None);
                let Some((epoch, item)) = queue.pop()? else {
                    segment.finished = true;
                    return Ok(Pull::End);
                };
                segment.epoch = epoch;
                segment.with_emitter(epoch, |_, out| match item {
                    Item::Data(data) => out.emit(data),
                    Item::Event(event) => out.emit_event(event),
                })?;
                Ok(Pull::More)
            });
        }
        let epoch = self.epoch;
        self.guarded(|segment| {
            let pull = segment.with_emitter(epoch, |source, out| match source {
                SourceNode::Node(_, source) => source.pull(out),
                SourceNode::Queue(_) | SourceNode::Tee(_) => Ok(Pull::End),
            })?;
            if pull == Pull::End {
                segment.finished = true;
                segment.with_emitter(epoch, |_, out| out.emit_event(StreamEvent::EndOfStream))?;
            }
            Ok(pull)
        })
    }

    /// Moves the source to the last point at or before `to` from which decoding can start,
    /// and starts a new epoch: a [`StreamEvent::Discontinuity`] makes stateful nodes drop
    /// what they hold. Resumes a segment that had finished. Returns where the source
    /// landed.
    ///
    /// # Errors
    ///
    /// * [`ErrorKind::Unsupported`] if the source cannot seek (nothing has changed then)
    /// * If the seek fails, or a node fails while handling the discontinuity
    pub fn seek(&mut self, to: Timestamp) -> Result<Timestamp> {
        let seekable =
            matches!(&self.source, SourceNode::Node(_, source) if source.capabilities().seekable);
        if !seekable {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                "the source cannot seek",
            ));
        }
        let epoch = self.epoch.next();
        if let SinkNode::Node { node, .. } = &self.sink
            && let Some(downstream) = node.downstream()
        {
            downstream.flush_before(epoch);
        }
        self.seek_in(to, epoch)
    }

    /// [`Segment::seek`] to `epoch`, which the caller has announced out of band.
    pub(crate) fn seek_in(&mut self, to: Timestamp, epoch: Epoch) -> Result<Timestamp> {
        self.start()?;
        let landed = self.guarded(|segment| {
            segment.with_emitter(epoch, |source, out| {
                let SourceNode::Node(_, source) = source else {
                    return Err(PipelineError::new(
                        ErrorKind::Unsupported,
                        "a segment fed by a queue cannot seek",
                    ));
                };
                let at = source.seek(to)?;
                out.emit_event(StreamEvent::Discontinuity {
                    epoch,
                    at: Some(at),
                })?;
                Ok(at)
            })
        })?;
        self.epoch = epoch;
        self.finished = false;
        self.ended.set(false);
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
        })
    }

    /// Every node, converters included, with its negotiated output and counters.
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<NodeId, NodeSnapshot> {
        self.nodes.snapshot()
    }

    /// Runs `f`, turning a node panic into an error naming the node, and recording the
    /// error on the node it is attributed to. A failed segment is finished, and so is what
    /// it is connected to.
    fn guarded<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let result = match catch_unwind(AssertUnwindSafe(|| f(self))) {
            Ok(result) => result,
            Err(payload) => {
                let message = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("non-string panic payload");
                let mut error = internal(format!("node panicked: {message}"));
                error.node = self.current.get();
                Err(error)
            }
        };
        if let Err(error) = &result {
            self.finished = true;
            if !error.is_cancelled()
                && let Some(stats) = error.node.and_then(|node| self.nodes.stats(node))
            {
                stats.set_last_error(error.to_string());
            }
            if let Some(queue) = self.source.queue() {
                queue.fail(error.clone());
            }
            match &self.sink {
                SinkNode::Queue(queue) => queue.fail(error.clone()),
                SinkNode::Node { node, .. } => {
                    if let Some(downstream) = node.downstream() {
                        downstream.fail(error);
                    }
                }
            }
        }
        result
    }
}

impl std::fmt::Debug for Segment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Segment")
            .field("epoch", &self.epoch)
            .field("started", &self.started)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}
