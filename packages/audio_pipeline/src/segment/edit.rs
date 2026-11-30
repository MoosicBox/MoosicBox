//! Live graph editing: inserting, removing, replacing, and bypassing processors while a
//! segment runs.
//!
//! Edits are applied between blocks by the segment that owns the node. Each edit rewires
//! the segment's edges, updates the node registry (so snapshots, descriptions, and taps
//! follow), and renegotiates formats from the edited position downstream (so automatic
//! converters adapt).
//!
//! Edits that change the audio crossfade by default: for a few milliseconds both the old
//! and the new signal path run on every block and their outputs are mixed with a linear
//! ramp, so toggling an effect never clicks. A crossfade needs both paths to produce
//! aligned decoded audio of the same shape (same rate and layout, no latency); when they do
//! not, the edit switches at once.

use std::time::Duration;

use moosicbox_audio_pipeline_models::{EdgeId, Epoch, Format, NodeId, PortKind, SegmentId};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use super::{Edge, Emitter, ProcessorSlot, Segment, SinkNode, SinkSlot};
use crate::{
    buffer::{AudioBlock, BlockPool},
    error::{ErrorKind, PipelineError, Result},
    item::{Data, FormatInfo, Item, StreamEvent},
    node::{Negotiated, Processor, Sink},
    registry::{NodeEntry, NodeRegistry},
    segment::sink_descriptor,
    stats::NodeStatsCell,
    tap::EdgeShared,
};

/// How live edits are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditOptions {
    /// How long the old and new signal paths are crossfaded (zero switches at once).
    pub crossfade: Duration,
}

impl Default for EditOptions {
    fn default() -> Self {
        Self {
            crossfade: Duration::from_millis(5),
        }
    }
}

/// A signal path during a crossfade.
pub enum Path {
    /// The input, unprocessed.
    Dry,
    /// Through the slot's node.
    Node,
    /// Through a node being replaced.
    Other(Box<dyn Processor>),
}

/// What happens when a crossfade completes.
pub enum Finish {
    /// Nothing: the slot's node stays active.
    Keep,
    /// The slot becomes bypassed.
    Bypass,
    /// The slot is removed at the next block boundary.
    Remove,
    /// The replaced node is dropped.
    DropOther,
}

/// A crossfade in progress in one slot.
pub struct Transition {
    from: Path,
    to: Path,
    total: u64,
    done: u64,
    then: Finish,
    runner: NodeRunner,
}

impl Transition {
    fn new(from: Path, to: Path, frames: u64, then: Finish) -> Self {
        Self {
            from,
            to,
            total: frames.max(1),
            done: 0,
            then,
            runner: NodeRunner::new(),
        }
    }
}

/// Completes the slot's transition at once.
pub fn finish_now(transition: &mut Option<Transition>, bypassed: &mut bool, removed: &mut bool) {
    let Some(transition) = transition.take() else {
        return;
    };
    match transition.then {
        Finish::Keep => {}
        Finish::Bypass => *bypassed = true,
        Finish::Remove => *removed = true,
        Finish::DropOther => {
            if let Path::Other(mut old) = transition.from {
                old.on_remove();
            }
        }
    }
}

fn copy_block(block: &AudioBlock, pool: &BlockPool) -> AudioBlock {
    let mut copy = pool.block(*block.spec(), block.frames(), block.pts());
    copy.samples_mut().copy_from_slice(block.samples());
    copy.set_epoch(block.epoch());
    copy.set_track(block.track());
    copy
}

fn aligned(a: &[AudioBlock], b: &[AudioBlock]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| a.frames() == b.frames() && a.spec().same_signal_shape(b.spec()))
}

/// Pushes `data` through the slot's crossfade, emitting the mixed result.
#[allow(clippy::too_many_arguments)]
pub fn through_transition(
    transition: &mut Option<Transition>,
    node: &mut Box<dyn Processor>,
    bypassed: &mut bool,
    removed: &mut bool,
    data: Data,
    pool: &BlockPool,
    epoch: Epoch,
    out: &mut Emitter<'_>,
) -> Result<()> {
    let Data::Pcm(block) = data else {
        finish_now(transition, bypassed, removed);
        return node.process(data, out);
    };
    let Some(active) = transition.as_mut() else {
        return node.process(Data::Pcm(block), out);
    };
    let copy = copy_block(&block, pool);
    let Transition {
        from, to, runner, ..
    } = active;
    let from_out = run_path(from, node, runner, copy, pool, epoch)?;
    let mut to_out = run_path(to, node, runner, block, pool, epoch)?;

    if aligned(&from_out, &to_out) {
        #[allow(clippy::cast_precision_loss)]
        let total = active.total as f32;
        for (from_block, to_block) in from_out.iter().zip(&mut to_out) {
            let frames = to_block.frames();
            let start = active.done;
            for (from_plane, to_plane) in from_block.planes().zip(to_block.planes_mut()) {
                for (index, (from, to)) in from_plane.iter().zip(to_plane.iter_mut()).enumerate() {
                    #[allow(clippy::cast_precision_loss)]
                    let progress = ((start + index as u64 + 1) as f32 / total).min(1.0);
                    *to = from.mul_add(1.0 - progress, *to * progress);
                }
            }
            active.done += frames as u64;
        }
        if active.done >= active.total {
            finish_now(transition, bypassed, removed);
        }
    } else {
        // The paths do not line up (latency, a format change): switch at once.
        finish_now(transition, bypassed, removed);
    }
    for block in to_out {
        out.emit(Data::Pcm(block))?;
    }
    Ok(())
}

fn run_path(
    path: &mut Path,
    node: &mut Box<dyn Processor>,
    runner: &mut NodeRunner,
    block: AudioBlock,
    pool: &BlockPool,
    epoch: Epoch,
) -> Result<Vec<AudioBlock>> {
    match path {
        Path::Dry => Ok(vec![block]),
        Path::Node => runner.process(node.as_mut(), block, pool, epoch),
        Path::Other(other) => runner.process(other.as_mut(), block, pool, epoch),
    }
}

/// Collects what a node emits instead of sending it downstream.
struct Collector(Arc<Mutex<Vec<AudioBlock>>>);

impl Sink for Collector {
    fn descriptor(&self) -> moosicbox_audio_pipeline_models::NodeDescriptor {
        sink_descriptor("collector", PortKind::Pcm)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        if let Item::Data(Data::Pcm(block)) = item {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(block);
        }
        Ok(())
    }
}

/// Runs a node outside the segment's chain, capturing its decoded-audio output.
pub struct NodeRunner {
    edges: Vec<Edge>,
    sink: SinkSlot,
    registry: Arc<NodeRegistry>,
    stats: NodeStatsCell,
    current: std::cell::Cell<Option<NodeId>>,
    eos: std::cell::Cell<bool>,
    collected: Arc<Mutex<Vec<AudioBlock>>>,
}

impl NodeRunner {
    fn new() -> Self {
        let collected = Arc::new(Mutex::new(vec![]));
        let edge = Arc::new(EdgeShared::new(
            EdgeId(u32::MAX),
            NodeId(u32::MAX),
            NodeId(u32::MAX),
            PortKind::Pcm,
            None,
            None,
        ));
        Self {
            edges: vec![Edge::new(edge, vec![], false)],
            sink: SinkSlot {
                id: None,
                node: SinkNode::Node(Box::new(Collector(Arc::clone(&collected)))),
                descriptor: None,
                stats: Arc::default(),
                adapter: None,
            },
            registry: Arc::new(NodeRegistry::new(u32::MAX, None)),
            stats: NodeStatsCell::default(),
            current: std::cell::Cell::new(None),
            eos: std::cell::Cell::new(false),
            collected,
        }
    }

    fn process(
        &mut self,
        node: &mut dyn Processor,
        block: AudioBlock,
        pool: &BlockPool,
        epoch: Epoch,
    ) -> Result<Vec<AudioBlock>> {
        let mut out = Emitter {
            producer: &self.stats,
            edges: &mut self.edges,
            slots: &mut [],
            sink: &mut self.sink,
            pool,
            current: &self.current,
            eos: &self.eos,
            gate: None,
            registry: &self.registry,
            segment: SegmentId(u32::MAX),
            epoch,
            downstream_nanos: 0,
            timed: false,
        };
        node.process(Data::Pcm(block), &mut out)?;
        Ok(std::mem::take(
            &mut *self
                .collected
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        ))
    }
}

/// Where a node sits in a segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Source,
    Slot(usize),
    Sink,
}

fn same_pcm_shape(a: Option<&FormatInfo>, b: Option<&FormatInfo>) -> bool {
    match (a.map(|f| &f.format), b.map(|f| &f.format)) {
        (Some(Format::Pcm(a)), Some(Format::Pcm(b))) => a.same_signal_shape(b),
        _ => false,
    }
}

fn not_found(node: NodeId) -> PipelineError {
    PipelineError::new(
        ErrorKind::Internal,
        format!("node {} is not in this segment", node.0),
    )
}

impl Segment {
    fn place(&self, node: NodeId) -> Option<Place> {
        if self.source.id == Some(node) {
            return Some(Place::Source);
        }
        if self.sink.id == Some(node) {
            return Some(Place::Sink);
        }
        self.slots
            .iter()
            .position(|slot| slot.id == node)
            .map(Place::Slot)
    }

    /// Whether `node` is in this segment (excluding converters it inserted itself).
    #[must_use]
    pub fn contains(&self, node: NodeId) -> bool {
        self.place(node).is_some()
    }

    /// Completes slot `index`'s crossfade at once before another edit of the same node (an
    /// edit within a crossfade of the previous one jumps to the previous edit's end state).
    fn supersede(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        finish_now(&mut slot.transition, &mut slot.bypassed, &mut slot.removed);
    }

    fn crossfade_frames(&self, position: usize, options: EditOptions) -> Option<u64> {
        if options.crossfade.is_zero() {
            return None;
        }
        let Some(Format::Pcm(spec)) = self.edges[position].format.as_ref().map(|f| &f.format)
        else {
            return None;
        };
        let frames = (u128::from(spec.sample_rate) * options.crossfade.as_nanos()) / 1_000_000_000;
        u64::try_from(frames).ok().filter(|frames| *frames > 0)
    }

    /// Re-announces the format entering slot `position`, renegotiating from there down.
    /// Errors are returned without failing the segment, so an edit can roll back.
    fn renegotiate_from(&mut self, position: usize) -> Result<()> {
        let Some(info) = self.edges[position].format.clone() else {
            // Not started yet: negotiation happens when the source starts.
            return Ok(());
        };
        let epoch = self.epoch;
        let Self {
            id,
            slots,
            edges,
            sink,
            pool,
            current,
            eos,
            gate,
            registry,
            ..
        } = self;
        let producer = NodeStatsCell::default();
        let mut out = Emitter {
            producer: &producer,
            edges: &mut edges[position..],
            slots: &mut slots[position..],
            sink,
            pool,
            current,
            eos,
            gate: gate.as_deref(),
            registry,
            segment: *id,
            epoch,
            downstream_nanos: 0,
            timed: false,
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            out.emit_event(StreamEvent::Format(info))
        }))
        .unwrap_or_else(|_| {
            Err(PipelineError::new(
                ErrorKind::Internal,
                "a node panicked while renegotiating after an edit",
            ))
        })
    }

    /// Inserts `node` right after `at` (the source or a processor of this segment).
    ///
    /// # Errors
    ///
    /// * If `at` is not in this segment or is its sink
    /// * If the node does not pass the edge's kind of data through, or rejects the format
    pub fn insert_after(
        &mut self,
        at: NodeId,
        node: Box<dyn Processor>,
        options: EditOptions,
    ) -> Result<NodeId> {
        let position = match self.place(at).ok_or_else(|| not_found(at))? {
            Place::Source => 0,
            Place::Slot(index) => index + 1,
            Place::Sink => {
                return Err(PipelineError::new(
                    ErrorKind::Unsupported,
                    "nothing can follow a sink",
                ));
            }
        };
        self.insert_at(position, node, options)
    }

    /// Inserts `node` right before `at` (a processor or the sink of this segment).
    ///
    /// # Errors
    ///
    /// * If `at` is not in this segment or is its source
    /// * If the node does not pass the edge's kind of data through, or rejects the format
    pub fn insert_before(
        &mut self,
        at: NodeId,
        node: Box<dyn Processor>,
        options: EditOptions,
    ) -> Result<NodeId> {
        let position = match self.place(at).ok_or_else(|| not_found(at))? {
            Place::Source => {
                return Err(PipelineError::new(
                    ErrorKind::Unsupported,
                    "nothing can precede a source",
                ));
            }
            Place::Slot(index) => index,
            Place::Sink => self.slots.len(),
        };
        self.insert_at(position, node, options)
    }

    fn insert_at(
        &mut self,
        position: usize,
        node: Box<dyn Processor>,
        options: EditOptions,
    ) -> Result<NodeId> {
        let kind = self.edges[position].shared.kind;
        let descriptor = node.descriptor();
        if descriptor.input != Some(kind) || descriptor.output != Some(kind) {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!(
                    "{} must take and produce {kind:?} to be inserted here",
                    descriptor.name
                ),
            ));
        }
        let id = self.registry.allocate();
        let slot = ProcessorSlot::new(id, node, descriptor);
        self.registry.insert(
            id,
            NodeEntry {
                descriptor: slot.descriptor.clone(),
                stats: Arc::clone(&slot.stats),
                segment: self.id,
                bypassed: false,
            },
        );

        // Rewire: the edge entering `position` now enters the new node, and a new edge
        // leads from it to where that edge used to go. The queue edge leaving a segment
        // stays the segment's last edge (its other end belongs to the next segment).
        let entering = Arc::clone(&self.edges[position].shared);
        let new_edge_id = self.registry.allocate_edge();
        let bus = self.registry.bus().cloned();
        let outbound_queue = entering.queue.is_some() && self.edges[position].observe;
        let new_edge_index = if outbound_queue {
            let new_edge = Arc::new(EdgeShared::new(
                new_edge_id,
                entering.from(),
                id,
                kind,
                None,
                bus,
            ));
            entering.set_from(id);
            self.registry.add_edge(Arc::clone(&new_edge));
            let mut edge = Edge::new(new_edge, vec![], true);
            edge.format.clone_from(&self.edges[position].format);
            self.edges.insert(position, edge);
            position
        } else {
            let new_edge = Arc::new(EdgeShared::new(
                new_edge_id,
                id,
                entering.to(),
                kind,
                None,
                bus,
            ));
            entering.set_to(id);
            self.registry.add_edge(Arc::clone(&new_edge));
            self.edges
                .insert(position + 1, Edge::new(new_edge, vec![], true));
            position + 1
        };
        self.slots.insert(position, slot);

        if let Err(error) = self.renegotiate_from(position) {
            // Roll back.
            self.slots.remove(position);
            let removed = self.edges.remove(new_edge_index);
            if outbound_queue {
                entering.set_from(removed.shared.from());
            } else {
                entering.set_to(removed.shared.to());
            }
            self.registry.remove_edge(new_edge_id);
            self.registry.remove(id);
            let _ = self.renegotiate_from(position);
            return Err(error);
        }

        let output_index = if outbound_queue {
            position + 1
        } else {
            new_edge_index
        };
        let fades = same_pcm_shape(
            self.edges[position].format.as_ref(),
            self.edges[output_index].format.as_ref(),
        ) && self.slots[position].adapter.is_none();
        if let Some(frames) = self.crossfade_frames(position, options).filter(|_| fades) {
            self.slots[position].transition =
                Some(Transition::new(Path::Dry, Path::Node, frames, Finish::Keep));
        }
        Ok(id)
    }

    /// Removes the processor `node`, crossfading it out first when possible.
    ///
    /// # Errors
    ///
    /// * If `node` is not a processor of this segment, or is the only processor between two
    ///   queues (bypass it instead)
    pub fn remove(&mut self, node: NodeId, options: EditOptions) -> Result<()> {
        let Some(Place::Slot(index)) = self.place(node) else {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!("node {} is not a processor of this segment", node.0),
            ));
        };
        self.supersede(index);
        if self.slots.len() == 1
            && self.edges[0].shared.queue.is_some()
            && self.edges[1].shared.queue.is_some()
        {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                "the only processor between two queues cannot be removed; bypass it",
            ));
        }
        let fades = same_pcm_shape(
            self.edges[index].format.as_ref(),
            self.edges[index + 1].format.as_ref(),
        ) && self.slots[index].adapter.is_none()
            && !self.slots[index].bypassed;
        if let Some(frames) = self.crossfade_frames(index, options).filter(|_| fades) {
            self.slots[index].transition = Some(Transition::new(
                Path::Node,
                Path::Dry,
                frames,
                Finish::Remove,
            ));
            Ok(())
        } else {
            self.slots[index].removed = true;
            self.apply_pending_removals()
        }
    }

    /// Structurally removes slots whose removal (and crossfade) completed.
    ///
    /// # Errors
    ///
    /// * If renegotiating after a removal fails
    pub(crate) fn apply_pending_removals(&mut self) -> Result<()> {
        while let Some(index) = self
            .slots
            .iter()
            .position(|slot| slot.removed && slot.transition.is_none())
        {
            let mut slot = self.slots.remove(index);
            let entering = Arc::clone(&self.edges[index].shared);
            let leaving = Arc::clone(&self.edges[index + 1].shared);
            if leaving.queue.is_some() && self.edges[index + 1].observe {
                // Keep the outbound queue edge; it now leaves the node before.
                leaving.set_from(entering.from());
                entering.transfer_taps_to(&leaving);
                let removed = self.edges.remove(index);
                let mut taps = removed.taps;
                self.edges[index].taps.append(&mut taps);
                self.registry.remove_edge(entering.id);
            } else {
                entering.set_to(leaving.to());
                self.edges.remove(index + 1);
                self.registry.remove_edge(leaving.id);
            }
            slot.node.on_remove();
            if let Some(adapter) = slot.adapter.take() {
                self.registry.remove(adapter.id());
            }
            self.registry.remove(slot.id);
            self.renegotiate_from(index)?;
        }
        Ok(())
    }

    /// Replaces the processor `node` with `with`, crossfading between them when possible.
    /// Returns the new node's id.
    ///
    /// # Errors
    ///
    /// * If `node` is not a processor of this segment
    /// * If `with` has different port kinds, or rejects the format (the old node stays)
    pub fn replace(
        &mut self,
        node: NodeId,
        with: Box<dyn Processor>,
        options: EditOptions,
    ) -> Result<NodeId> {
        let Some(Place::Slot(index)) = self.place(node) else {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!("node {} is not a processor of this segment", node.0),
            ));
        };
        self.supersede(index);
        let descriptor = with.descriptor();
        let old_descriptor = &self.slots[index].descriptor;
        if descriptor.input != old_descriptor.input || descriptor.output != old_descriptor.output {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!(
                    "{} has different ports than {}",
                    descriptor.name, old_descriptor.name
                ),
            ));
        }
        let previous_output = self.edges[index + 1].format.clone();
        let new_id = self.registry.allocate();
        let slot = &mut self.slots[index];
        let old_id = slot.id;
        let old_node = std::mem::replace(&mut slot.node, with);
        let old_descriptor = std::mem::replace(&mut slot.descriptor, descriptor);
        let old_stats = std::mem::take(&mut slot.stats);
        let old_adapter = slot.adapter.take();
        slot.id = new_id;
        self.edges[index].shared.set_to(new_id);
        self.edges[index + 1].shared.set_from(new_id);
        self.registry.insert(
            new_id,
            NodeEntry {
                descriptor: self.slots[index].descriptor.clone(),
                stats: Arc::clone(&self.slots[index].stats),
                segment: self.id,
                bypassed: false,
            },
        );

        if let Err(error) = self.renegotiate_from(index) {
            // Roll back.
            let slot = &mut self.slots[index];
            slot.node = old_node;
            slot.descriptor = old_descriptor;
            slot.stats = old_stats;
            slot.adapter = old_adapter;
            slot.id = old_id;
            self.edges[index].shared.set_to(old_id);
            self.edges[index + 1].shared.set_from(old_id);
            self.registry.remove(new_id);
            let _ = self.renegotiate_from(index);
            return Err(error);
        }

        if let Some(adapter) = old_adapter {
            self.registry.remove(adapter.id());
        }
        self.registry.remove(old_id);
        let fades = same_pcm_shape(
            previous_output.as_ref(),
            self.edges[index + 1].format.as_ref(),
        ) && same_pcm_shape(
            self.edges[index].format.as_ref(),
            self.edges[index + 1].format.as_ref(),
        ) && self.slots[index].adapter.is_none();
        let mut old_node = old_node;
        match self.crossfade_frames(index, options).filter(|_| fades) {
            Some(frames) => {
                self.slots[index].transition = Some(Transition::new(
                    Path::Other(old_node),
                    Path::Node,
                    frames,
                    Finish::DropOther,
                ));
            }
            None => old_node.on_remove(),
        }
        Ok(new_id)
    }

    /// Bypasses (or re-enables) the processor `node`, crossfading when possible.
    ///
    /// # Errors
    ///
    /// * If `node` is not a processor of this segment, or changes the kind of data
    /// * If re-enabling it fails to negotiate (it stays bypassed)
    pub fn bypass(&mut self, node: NodeId, bypassed: bool, options: EditOptions) -> Result<()> {
        let Some(Place::Slot(index)) = self.place(node) else {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!("node {} is not a processor of this segment", node.0),
            ));
        };
        self.supersede(index);
        let descriptor = &self.slots[index].descriptor;
        if descriptor.input != descriptor.output {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!(
                    "{} changes the kind of data; it cannot be bypassed",
                    descriptor.name
                ),
            ));
        }
        if self.slots[index].bypassed == bypassed {
            return Ok(());
        }
        let shaped = same_pcm_shape(
            self.edges[index].format.as_ref(),
            self.edges[index + 1].format.as_ref(),
        ) && self.slots[index].adapter.is_none();
        let frames = self.crossfade_frames(index, options).filter(|_| shaped);
        if bypassed {
            if let Some(frames) = frames {
                self.slots[index].transition = Some(Transition::new(
                    Path::Node,
                    Path::Dry,
                    frames,
                    Finish::Bypass,
                ));
            } else {
                self.slots[index].bypassed = true;
                self.renegotiate_from(index)?;
            }
        } else {
            self.slots[index].bypassed = false;
            if let Err(error) = self.renegotiate_from(index) {
                self.slots[index].bypassed = true;
                let _ = self.renegotiate_from(index);
                return Err(error);
            }
            let reshaped = same_pcm_shape(
                self.edges[index].format.as_ref(),
                self.edges[index + 1].format.as_ref(),
            );
            if let Some(frames) = frames.filter(|_| reshaped) {
                self.slots[index].transition =
                    Some(Transition::new(Path::Dry, Path::Node, frames, Finish::Keep));
            }
        }
        self.registry.set_bypassed(node, bypassed);
        Ok(())
    }
}
