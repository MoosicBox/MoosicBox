//! Segments: a source, processors, and a sink run synchronously on one executor.
//!
//! Inside a segment, data moves by direct calls through an [`Emitter`]: no channels, no
//! locks, no copies. The emitter also runs the inline taps on each edge, keeps each node's
//! counters, negotiates formats as format events pass, and attributes errors to the node
//! that raised them.

use std::{
    cell::Cell,
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
};

use moosicbox_audio_pipeline_models::{
    EdgeDescription, EdgeId, ExecutorKind, NodeDescriptor, NodeId, NodeKind, NodeSnapshot,
    PipelineDescription, PortKind, SegmentDescription, SegmentId,
};

use crate::{
    buffer::BlockPool,
    error::{ErrorKind, PipelineError, Result},
    item::{Data, FormatInfo, Item, StreamEvent},
    node::{Negotiated, Processor, Pull, Sink, Source},
    stats::NodeStatsCell,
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

struct Edge {
    id: EdgeId,
    from: NodeId,
    to: NodeId,
    kind: PortKind,
    format: Option<FormatInfo>,
    taps: Vec<InlineTap>,
}

struct SourceSlot {
    id: NodeId,
    node: Box<dyn Source>,
    descriptor: NodeDescriptor,
    stats: Arc<NodeStatsCell>,
}

struct ProcessorSlot {
    id: NodeId,
    node: Box<dyn Processor>,
    descriptor: NodeDescriptor,
    stats: Arc<NodeStatsCell>,
}

struct SinkSlot {
    id: NodeId,
    node: Box<dyn Sink>,
    descriptor: NodeDescriptor,
    stats: Arc<NodeStatsCell>,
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
    downstream_nanos: u64,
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

    /// The negotiated format of the edge this emitter writes to, once known.
    #[must_use]
    pub const fn format(&self) -> Option<&FormatInfo> {
        self.edges[0].format.as_ref()
    }

    /// Sends `data` downstream, returning once every downstream node has handled it.
    ///
    /// # Errors
    ///
    /// * If `data` is not the kind of data this edge carries
    /// * If a downstream node fails (the error names that node)
    pub fn emit(&mut self, data: Data) -> Result<()> {
        {
            let edge = &mut self.edges[0];
            if data.port_kind() != edge.kind {
                return Err(PipelineError::new(
                    ErrorKind::Internal,
                    format!("emitted {:?} on a {:?} edge", data.port_kind(), edge.kind),
                ));
            }
            for tap in &mut edge.taps {
                tap(TapView::Data(&data));
            }
        }
        self.producer.record_out(&data);

        let start = switchy_time::instant_now();
        let result = if let Some((next, slots)) = self.slots.split_first_mut() {
            next.stats.record_in(&data);
            let previous = self.current.replace(Some(next.id));
            let mut child = Emitter {
                producer: &next.stats,
                edges: &mut self.edges[1..],
                slots,
                sink: &mut *self.sink,
                pool: self.pool,
                current: self.current,
                downstream_nanos: 0,
            };
            let call_start = switchy_time::instant_now();
            let result = next.node.process(data, &mut child);
            let downstream = child.downstream_nanos;
            next.stats
                .record_call(elapsed_nanos(call_start).saturating_sub(downstream));
            self.current.set(previous);
            result.map_err(|e| e.at(next.id))
        } else {
            let sink = &mut *self.sink;
            sink.stats.record_in(&data);
            let previous = self.current.replace(Some(sink.id));
            let call_start = switchy_time::instant_now();
            let result = sink.node.consume(Item::Data(data));
            sink.stats.record_call(elapsed_nanos(call_start));
            self.current.set(previous);
            result.map_err(|e| e.at(sink.id))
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
                if info.format.port_kind() != edge.kind {
                    return Err(PipelineError::new(
                        ErrorKind::Internal,
                        format!(
                            "announced a {:?} format on a {:?} edge",
                            info.format.port_kind(),
                            edge.kind
                        ),
                    ));
                }
                edge.format = Some(info.clone());
            }
            for tap in &mut edge.taps {
                tap(TapView::Event(&event));
            }
        }

        let start = switchy_time::instant_now();
        let result = if let Some((next, slots)) = self.slots.split_first_mut() {
            let previous = self.current.replace(Some(next.id));
            let mut child = Emitter {
                producer: &next.stats,
                edges: &mut self.edges[1..],
                slots,
                sink: &mut *self.sink,
                pool: self.pool,
                current: self.current,
                downstream_nanos: 0,
            };
            let call_start = switchy_time::instant_now();
            let result = match &event {
                StreamEvent::Format(info) => match next.node.negotiate(info) {
                    Ok(Negotiated::Output(output)) => child.emit_event(StreamEvent::Format(output)),
                    Ok(Negotiated::Requires(constraint)) => {
                        Err(unmet(&next.descriptor, info, &constraint))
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
            let sink = &mut *self.sink;
            let previous = self.current.replace(Some(sink.id));
            let call_start = switchy_time::instant_now();
            let result = match &event {
                StreamEvent::Format(info) => match sink.node.negotiate(info) {
                    Ok(Negotiated::Output(_)) => sink.node.consume(Item::Event(event)),
                    Ok(Negotiated::Requires(constraint)) => {
                        Err(unmet(&sink.descriptor, info, &constraint))
                    }
                    Err(error) => Err(error),
                },
                _ => sink.node.consume(Item::Event(event)),
            };
            sink.stats.record_call(elapsed_nanos(call_start));
            self.current.set(previous);
            result.map_err(|e| e.at(sink.id))
        };
        self.downstream_nanos = self.downstream_nanos.saturating_add(elapsed_nanos(start));
        result
    }
}

fn unmet(
    descriptor: &NodeDescriptor,
    input: &FormatInfo,
    constraint: &crate::node::FormatConstraint,
) -> PipelineError {
    PipelineError::new(
        ErrorKind::Negotiation,
        format!(
            "{} requires {constraint:?} but receives {:?}",
            descriptor.name, input.format
        ),
    )
}

/// Builds a [`Segment`]: a source, then processors in order, then a sink.
pub struct Chain {
    source: SourceSlot,
    processors: Vec<ProcessorSlot>,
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
        let descriptor = source.descriptor();
        Self {
            source: SourceSlot {
                id: NodeId(0),
                node: source,
                descriptor,
                stats: Arc::default(),
            },
            processors: vec![],
            taps: BTreeMap::new(),
            pool: BlockPool::default(),
            next_id: 1,
        }
    }

    /// The source's id.
    #[must_use]
    pub const fn source_id(&self) -> NodeId {
        self.source.id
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
        self.processors.push(ProcessorSlot {
            id,
            node: processor,
            descriptor,
            stats: Arc::default(),
        });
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
        let known = node == self.source.id || self.processors.iter().any(|slot| slot.id == node);
        if !known {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                format!("no node {} to tap after", node.0),
            ));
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
        let sink = SinkSlot {
            id: NodeId(self.next_id),
            node: sink,
            descriptor: sink_descriptor,
            stats: Arc::default(),
        };

        let mut upstream: Vec<(NodeId, &NodeDescriptor)> =
            vec![(self.source.id, &self.source.descriptor)];
        upstream.extend(
            self.processors
                .iter()
                .map(|slot| (slot.id, &slot.descriptor)),
        );
        let downstream = self
            .processors
            .iter()
            .map(|slot| (slot.id, &slot.descriptor))
            .chain(std::iter::once((sink.id, &sink.descriptor)));

        let mut edges = vec![];
        for (index, ((from, from_descriptor), (to, to_descriptor))) in
            upstream.into_iter().zip(downstream).enumerate()
        {
            let output = from_descriptor
                .output
                .ok_or_else(|| miswired(format!("{} has no output port", from_descriptor.name)))?;
            let input = to_descriptor
                .input
                .ok_or_else(|| miswired(format!("{} has no input port", to_descriptor.name)))?;
            if output != input {
                return Err(miswired(format!(
                    "{} outputs {output:?} but {} takes {input:?}",
                    from_descriptor.name, to_descriptor.name
                )));
            }
            edges.push(Edge {
                id: EdgeId(u32::try_from(index).unwrap_or(u32::MAX)),
                from,
                to,
                kind: output,
                format: None,
                taps: self.taps.remove(&from).unwrap_or_default(),
            });
        }

        Ok(Segment {
            source: self.source,
            slots: self.processors,
            edges,
            sink,
            pool: self.pool,
            current: Cell::new(None),
            started: false,
            finished: false,
        })
    }
}

fn miswired(message: String) -> PipelineError {
    PipelineError::new(ErrorKind::Internal, message)
}

/// The result of running a segment to the end.
#[derive(Debug, Clone)]
pub struct RunSummary {
    /// Every node's descriptor and final counters.
    pub nodes: BTreeMap<NodeId, NodeSnapshot>,
    /// The segment's shape with its negotiated formats.
    pub description: PipelineDescription,
}

/// A runnable chain: a source, processors, and a sink, executed synchronously by whoever
/// calls [`Segment::step`] (or [`Segment::run_to_end`]).
///
/// A node that panics is caught at the segment boundary and reported as an
/// [`ErrorKind::Internal`] error naming that node.
pub struct Segment {
    source: SourceSlot,
    slots: Vec<ProcessorSlot>,
    edges: Vec<Edge>,
    sink: SinkSlot,
    pool: BlockPool,
    current: Cell<Option<NodeId>>,
    started: bool,
    finished: bool,
}

impl Segment {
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

    /// Starts the source and announces its format downstream (negotiating every node).
    ///
    /// # Errors
    ///
    /// * If the source fails to start, a node rejects the format, or a node panics
    pub fn start(&mut self) -> Result<()> {
        if self.started {
            return Ok(());
        }
        self.started = true;
        self.guarded(|segment| {
            let Self {
                source,
                slots,
                edges,
                sink,
                pool,
                current,
                ..
            } = segment;
            current.set(Some(source.id));
            let format = source.node.start().map_err(|e| e.at(source.id))?;
            let mut out = Emitter {
                producer: &source.stats,
                edges,
                slots,
                sink,
                pool,
                current,
                downstream_nanos: 0,
            };
            out.emit_event(StreamEvent::Format(format))
        })
    }

    /// Pulls once from the source, pushing whatever it produces through the segment.
    /// Delivers the end of stream when the source ends.
    ///
    /// # Errors
    ///
    /// * If any node fails or panics
    pub fn step(&mut self) -> Result<Pull> {
        if self.finished {
            return Ok(Pull::End);
        }
        self.start()?;
        let pull = self.guarded(|segment| {
            let Self {
                source,
                slots,
                edges,
                sink,
                pool,
                current,
                ..
            } = segment;
            current.set(Some(source.id));
            let mut out = Emitter {
                producer: &source.stats,
                edges,
                slots,
                sink,
                pool,
                current,
                downstream_nanos: 0,
            };
            let call_start = switchy_time::instant_now();
            let result = source.node.pull(&mut out);
            let downstream = out.downstream_nanos;
            source
                .stats
                .record_call(elapsed_nanos(call_start).saturating_sub(downstream));
            result.map_err(|e| e.at(source.id))
        })?;
        if pull == Pull::End {
            self.finish()?;
        }
        Ok(pull)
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
        self.guarded(|segment| {
            let Self {
                source,
                slots,
                edges,
                sink,
                pool,
                current,
                ..
            } = segment;
            current.set(Some(source.id));
            let mut out = Emitter {
                producer: &source.stats,
                edges,
                slots,
                sink,
                pool,
                current,
                downstream_nanos: 0,
            };
            out.emit_event(StreamEvent::EndOfStream)
        })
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

    /// Every node's descriptor and current counters.
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<NodeId, NodeSnapshot> {
        let mut nodes = BTreeMap::new();
        let mut add = |id: NodeId, descriptor: &NodeDescriptor, stats: &NodeStatsCell| {
            nodes.insert(
                id,
                NodeSnapshot {
                    descriptor: descriptor.clone(),
                    stats: stats.snapshot(),
                    bypassed: false,
                },
            );
        };
        add(self.source.id, &self.source.descriptor, &self.source.stats);
        for slot in &self.slots {
            add(slot.id, &slot.descriptor, &slot.stats);
        }
        add(self.sink.id, &self.sink.descriptor, &self.sink.stats);
        nodes
    }

    /// The segment's shape: nodes, edges with their negotiated formats, and its executor.
    #[must_use]
    pub fn describe(&self) -> PipelineDescription {
        let mut description = PipelineDescription::default();
        description
            .nodes
            .insert(self.source.id, self.source.descriptor.clone());
        for slot in &self.slots {
            description.nodes.insert(slot.id, slot.descriptor.clone());
        }
        description
            .nodes
            .insert(self.sink.id, self.sink.descriptor.clone());
        description.edges = self
            .edges
            .iter()
            .map(|edge| EdgeDescription {
                id: edge.id,
                from: edge.from,
                to: edge.to,
                kind: edge.kind,
                format: edge.format.as_ref().map(|info| info.format.clone()),
                queue: None,
            })
            .collect();
        let mut node_ids = vec![self.source.id];
        node_ids.extend(self.slots.iter().map(|slot| slot.id));
        node_ids.push(self.sink.id);
        description.segments.push(SegmentDescription {
            id: SegmentId(0),
            executor: ExecutorKind::Inline,
            nodes: node_ids,
        });
        description
    }

    fn stats_of(&self, node: NodeId) -> Option<&NodeStatsCell> {
        if node == self.source.id {
            return Some(&self.source.stats);
        }
        if node == self.sink.id {
            return Some(&self.sink.stats);
        }
        self.slots
            .iter()
            .find(|slot| slot.id == node)
            .map(|slot| &*slot.stats)
    }

    /// Runs `f`, turning a node panic into an error naming the node, and recording the
    /// error on the node it is attributed to.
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
            if let Some(stats) = error.node.and_then(|node| self.stats_of(node)) {
                stats.set_last_error(error.to_string());
            }
        }
        result
    }
}

impl std::fmt::Debug for Segment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Segment")
            .field("source", &self.source.descriptor.name)
            .field(
                "processors",
                &self
                    .slots
                    .iter()
                    .map(|slot| slot.descriptor.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("sink", &self.sink.descriptor.name)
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
