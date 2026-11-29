//! The set of nodes in a pipeline, including ones added while it runs (automatic
//! converters, live edits), shared by its segments and its handle.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU32, Ordering},
};

use moosicbox_audio_pipeline_models::{
    EdgeId, NodeDescriptor, NodeId, NodeSnapshot, PipelineEvent, SegmentId,
};
use switchy_thread::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::{events::EventBus, stats::NodeStatsCell, tap::EdgeShared};

/// One node's registration.
#[derive(Debug, Clone)]
pub struct NodeEntry {
    /// What it is.
    pub descriptor: NodeDescriptor,
    /// Its counters.
    pub stats: Arc<NodeStatsCell>,
    /// The segment running it.
    pub segment: SegmentId,
    /// Whether it is bypassed.
    pub bypassed: bool,
}

/// Every node and edge in a pipeline.
pub struct NodeRegistry {
    nodes: Mutex<BTreeMap<NodeId, NodeEntry>>,
    edges: Mutex<Vec<Arc<EdgeShared>>>,
    next_id: AtomicU32,
    next_edge: AtomicU32,
    bus: Option<Arc<EventBus>>,
}

impl std::fmt::Debug for NodeRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeRegistry")
            .field("nodes", &self.lock().len())
            .finish_non_exhaustive()
    }
}

impl NodeRegistry {
    /// A registry whose newly allocated ids start at `next_id`; changes are published on
    /// `bus`, if given.
    #[must_use]
    #[allow(clippy::missing_const_for_fn)] // the simulator's Mutex::new is not const
    pub fn new(next_id: u32, bus: Option<Arc<EventBus>>) -> Self {
        Self {
            nodes: Mutex::new(BTreeMap::new()),
            edges: Mutex::new(vec![]),
            next_id: AtomicU32::new(next_id),
            next_edge: AtomicU32::new(0),
            bus,
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<NodeId, NodeEntry>> {
        self.nodes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A fresh node id.
    pub fn allocate(&self) -> NodeId {
        NodeId(self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Registers a node present from the start.
    pub fn register(&self, id: NodeId, entry: NodeEntry) {
        self.lock().insert(id, entry);
    }

    /// Registers a node added while running and announces it.
    pub fn insert(&self, id: NodeId, entry: NodeEntry) {
        let descriptor = entry.descriptor.clone();
        self.lock().insert(id, entry);
        if let Some(bus) = &self.bus {
            bus.publish(PipelineEvent::NodeInserted {
                node: id,
                descriptor,
            });
        }
    }

    /// Unregisters a node removed while running and announces it.
    pub fn remove(&self, id: NodeId) {
        let removed = self.lock().remove(&id).is_some();
        if removed && let Some(bus) = &self.bus {
            bus.publish(PipelineEvent::NodeRemoved { node: id });
        }
    }

    /// Marks a node bypassed or not and announces it.
    pub fn set_bypassed(&self, id: NodeId, bypassed: bool) {
        let changed = self.lock().get_mut(&id).is_some_and(|entry| {
            let changed = entry.bypassed != bypassed;
            entry.bypassed = bypassed;
            changed
        });
        if changed && let Some(bus) = &self.bus {
            bus.publish(PipelineEvent::NodeBypassed { node: id, bypassed });
        }
    }

    /// A node's registration.
    #[must_use]
    pub fn get(&self, id: NodeId) -> Option<NodeEntry> {
        self.lock().get(&id).cloned()
    }

    /// Every node's descriptor.
    #[must_use]
    pub fn descriptors(&self) -> BTreeMap<NodeId, NodeDescriptor> {
        self.lock()
            .iter()
            .map(|(id, entry)| (*id, entry.descriptor.clone()))
            .collect()
    }

    /// Every node's descriptor and counters.
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<NodeId, NodeSnapshot> {
        self.lock()
            .iter()
            .map(|(id, entry)| {
                (
                    *id,
                    NodeSnapshot {
                        descriptor: entry.descriptor.clone(),
                        stats: entry.stats.snapshot(),
                        bypassed: entry.bypassed,
                    },
                )
            })
            .collect()
    }

    /// The nodes of `segment`, in id order.
    #[must_use]
    pub fn segment_nodes(&self, segment: SegmentId) -> Vec<NodeId> {
        self.lock()
            .iter()
            .filter(|(_, entry)| entry.segment == segment)
            .map(|(id, _)| *id)
            .collect()
    }

    /// A fresh edge id.
    pub fn allocate_edge(&self) -> EdgeId {
        EdgeId(self.next_edge.fetch_add(1, Ordering::Relaxed))
    }

    /// Registers an edge (its id must come from [`NodeRegistry::allocate_edge`]).
    pub fn add_edge(&self, edge: Arc<EdgeShared>) {
        self.edges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(edge);
    }

    /// Unregisters an edge, closing its taps.
    pub fn remove_edge(&self, id: EdgeId) {
        let mut edges = self.edges.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = edges.iter().position(|edge| edge.id == id) {
            let edge = edges.remove(index);
            drop(edges);
            edge.close_taps();
        }
    }

    /// Every edge, in id order.
    #[must_use]
    pub fn edges(&self) -> Vec<Arc<EdgeShared>> {
        let mut edges = self
            .edges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        edges.sort_by_key(|edge| edge.id);
        edges
    }

    /// The bus changes are announced on.
    #[must_use]
    pub const fn bus(&self) -> Option<&Arc<EventBus>> {
        self.bus.as_ref()
    }
}
